//! Migrations, role passwords, limits, private-address grants, re-embedding, and the shared model a
//! development install starts with.

use crate::store::{SetupStore, SharedModel};
use uuid::Uuid;
use yn_core::config::Limits;
use yn_core::error::{Error, Result};
use yn_core::vault::{Vault, model_key_binding};

pub const ROLES: [&str; 5] = ["auth", "admin", "api", "worker", "gateway"];

fn quota_bytes(limits: &Limits) -> i64 {
    (limits.storage_per_user_gb * 1024 * 1024 * 1024) as i64
}

pub async fn migrate<S: SetupStore>(db: &S, limits: &Limits, passwords: &[(&str, String)]) -> Result<()> {
    db.run_migrations().await?;
    for (role, password) in passwords {
        db.set_password(role, password).await?;
    }
    db.apply_limits(limits, quota_bytes(limits)).await
}

/// The one live account with this email.
async fn account_with(db: &impl SetupStore, email: &str) -> Result<Uuid> {
    let found = db.accounts_with(email).await?;
    match found[..] {
        [id] => Ok(id),
        [] => Err(Error::invalid("No account has that email.")),
        _ => Err(Error::invalid("More than one account has that email.")),
    }
}

/// Lets one account, or the shared model (`who = "shared"`), use a private address.
pub async fn grant<S: SetupStore>(db: &S, who: &str, host: &str, port: u16) -> Result<()> {
    let account = if who == "shared" { None } else { Some(account_with(db, who).await?) };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    db.insert_grant(account, &host, i32::from(port)).await
}

/// Puts everything embedded by another model than `model` back in the queue, to be embedded again.
/// Run as the owner: the worker may only write vectors under a lease. No queue message is needed:
/// the worker looks for jobs when idle, and maintenance wakes it. Returns how many jobs.
pub async fn reembed<S: SetupStore>(db: &S, model: &str) -> Result<usize> {
    let jobs = db.requeue_stale(model).await?;
    yn_core::log::info("reembed_queued", serde_json::json!({"jobs": jobs}));
    Ok(jobs)
}

/// What a development install is given to start its shared model with.
pub struct Start {
    /// The test provider, when it is running. It is granted to the shared model.
    pub test_url: Option<String>,
    /// An OpenRouter key: the configured default model is then the shared one.
    pub key: Option<String>,
}

struct Seed<'a> {
    name: &'a str,
    base_url: &'a str,
    model: &'a str,
    reasoning: bool,
    key: Option<&'a str>,
}

impl Start {
    fn seed<'a>(&'a self, limits: &'a Limits) -> Option<Seed<'a>> {
        let test = |base_url| Seed { name: "Test provider", base_url, model: "fake", reasoning: false, key: None };
        let real = |key| Seed {
            name: &limits.default_model_name,
            base_url: &limits.default_model_url,
            model: &limits.default_model_id,
            reasoning: limits.default_model_reasoning,
            key: Some(key),
        };
        self.key.as_deref().map(real).or_else(|| self.test_url.as_deref().map(test))
    }

    /// Whether the saved model is one that starting up could have written, so may write over.
    fn wrote(&self, limits: &Limits, base_url: &str, model: &str) -> bool {
        let default = base_url == limits.default_model_url && model == limits.default_model_id;
        default || self.test_url.as_deref() == Some(base_url)
    }
}

async fn save_shared(db: &impl SetupStore, vault: &Vault, id: Uuid, seed: &Seed<'_>, context: i32) -> Result<()> {
    let bound = model_key_binding(None, id, seed.base_url);
    let (key_cipher, key_version) = seed.key.map(|k| vault.encrypt(k, &bound)).transpose()?.unzip();
    let &Seed { name, base_url, model, reasoning, .. } = seed;
    let model = SharedModel { id, name, base_url, model, context_tokens: context, reasoning, key_cipher, key_version };
    db.save_shared_model(model).await?;
    yn_core::log::info("shared_model_set", serde_json::json!({"target_id": id}));
    Ok(())
}

async fn grant_url(db: &impl SetupStore, url: &str) -> Result<()> {
    let (_, url) = yn_core::netguard::normalize(url)?;
    grant(db, "shared", &yn_core::netguard::host_of(&url), url.port_or_known_default().unwrap_or_default()).await
}

/// Sets the shared model if there is none. A key also replaces the test provider's model, or an
/// earlier one of its own. A model an admin chose is left alone.
pub async fn start_shared_model<S: SetupStore>(db: &S, limits: &Limits, vault: &Vault, start: &Start) -> Result<()> {
    if let Some(url) = &start.test_url {
        grant_url(db, url).await?;
    }
    let old = db.shared_model().await?;
    let replace = old.as_ref().is_none_or(|old| start.key.is_some() && start.wrote(limits, &old.base_url, &old.model));
    let Some(seed) = start.seed(limits).filter(|_| replace) else {
        return Ok(());
    };
    let id = old.map_or_else(Uuid::new_v4, |old| old.id);
    save_shared(db, vault, id, &seed, limits.default_model_context).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Saved;
    use std::pin::pin;
    use std::sync::{Mutex, MutexGuard};
    use std::task::{Context, Poll, Waker};
    use yn_core::error::{Code, Dependency};

    /// The fake's futures are ready at once, so no runtime is needed to drive them.
    fn now<T>(future: impl Future<Output = T>) -> T {
        let mut future = pin!(future);
        loop {
            if let Poll::Ready(value) = future.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
                return value;
            }
        }
    }

    #[derive(Clone, Debug, PartialEq)]
    struct Endpoint {
        id: Uuid,
        name: String,
        base_url: String,
        model: String,
        context_tokens: i32,
        reasoning: bool,
        key_cipher: Option<Vec<u8>>,
        key_version: Option<i32>,
    }

    #[derive(Default)]
    struct Records {
        /// What was done, in order.
        done: Vec<String>,
        accounts: Vec<(Uuid, String)>,
        grants: Vec<(Option<Uuid>, String, i32)>,
        shared: Option<Endpoint>,
        saves: usize,
    }

    #[derive(Default)]
    struct FakeStore {
        records: Mutex<Records>,
        /// Migrating fails.
        broken: bool,
    }

    impl FakeStore {
        fn records(&self) -> MutexGuard<'_, Records> {
            self.records.lock().unwrap()
        }

        fn note(&self, what: String) {
            self.records().done.push(what);
        }
    }

    impl SetupStore for FakeStore {
        async fn run_migrations(&self) -> Result<()> {
            if self.broken {
                return Err(Error::unavailable(Dependency::Database));
            }
            self.note("migrations".into());
            Ok(())
        }

        async fn set_password(&self, role: &str, password: &str) -> Result<()> {
            self.note(format!("password {role} {password}"));
            Ok(())
        }

        async fn apply_limits(&self, limits: &Limits, quota_bytes: i64) -> Result<()> {
            self.note(format!("limits {quota_bytes} {}", limits.uploads_per_user));
            Ok(())
        }

        async fn accounts_with(&self, email: &str) -> Result<Vec<Uuid>> {
            let records = self.records();
            let found = records.accounts.iter().filter(|a| a.1.eq_ignore_ascii_case(email));
            Ok(found.map(|a| a.0).collect())
        }

        async fn insert_grant(&self, account: Option<Uuid>, host: &str, port: i32) -> Result<()> {
            self.records().grants.push((account, host.into(), port));
            Ok(())
        }

        async fn shared_model(&self) -> Result<Option<Saved>> {
            let shared = self.records().shared.clone();
            Ok(shared.map(|e| Saved { id: e.id, base_url: e.base_url, model: e.model }))
        }

        async fn save_shared_model(&self, m: SharedModel<'_>) -> Result<()> {
            let mut records = self.records();
            records.saves += 1;
            records.shared = Some(Endpoint {
                id: m.id,
                name: m.name.into(),
                base_url: m.base_url.into(),
                model: m.model.into(),
                context_tokens: m.context_tokens,
                reasoning: m.reasoning,
                key_cipher: m.key_cipher,
                key_version: m.key_version,
            });
            Ok(())
        }

        async fn requeue_stale(&self, model: &str) -> Result<usize> {
            self.note(format!("requeue {model}"));
            Ok(3)
        }
    }

    fn limits() -> Limits {
        let mut limits = Limits::defaults().unwrap();
        limits.storage_per_user_gb = 3;
        limits.default_model_reasoning = true;
        limits
    }

    #[test]
    fn migrating_applies_the_schema_then_the_passwords_then_the_limits() {
        let store = FakeStore::default();
        let passwords = [("auth", "one".to_owned()), ("api", "two".to_owned())];
        now(migrate(&store, &limits(), &passwords)).unwrap();
        let limits_done = format!("limits 3221225472 {}", limits().uploads_per_user);
        assert_eq!(store.records().done, ["migrations", "password auth one", "password api two", &limits_done]);
    }

    #[test]
    fn nothing_else_is_set_when_the_schema_could_not_be_applied() {
        let store = FakeStore { broken: true, ..Default::default() };
        let failed = now(migrate(&store, &limits(), &[("auth", "one".to_owned())]));
        assert_eq!(failed.unwrap_err().code, Code::Unavailable);
        assert!(store.records().done.is_empty());
    }

    #[test]
    fn a_grant_is_for_the_shared_model_or_the_one_account_with_that_email() {
        let store = FakeStore::default();
        let ann = Uuid::new_v4();
        store.records().accounts.push((ann, "ann@example.com".into()));
        now(grant(&store, "shared", "Models.LAN.", 11434)).unwrap();
        now(grant(&store, "Ann@example.com", "10.0.0.2", 80)).unwrap();
        let expected = [(None, "models.lan".to_owned(), 11434), (Some(ann), "10.0.0.2".to_owned(), 80)];
        assert_eq!(store.records().grants, expected);
    }

    #[test]
    fn a_grant_for_no_account_or_for_two_is_refused() {
        let store = FakeStore::default();
        for message in ["No account has that email.", "More than one account has that email."] {
            let refused = now(grant(&store, "ann@example.com", "h", 1)).unwrap_err();
            assert_eq!((refused.code, refused.message.as_str()), (Code::Invalid, message));
            let both = [(Uuid::new_v4(), "ann@example.com".into()), (Uuid::new_v4(), "ann@example.com".into())];
            store.records().accounts.extend(both);
        }
        assert!(store.records().grants.is_empty());
    }

    #[test]
    fn re_embedding_says_how_many_jobs_went_back() {
        let store = FakeStore::default();
        assert_eq!(now(reembed(&store, "new")).unwrap(), 3);
        assert_eq!(store.records().done, ["requeue new"]);
    }

    fn vault() -> Vault {
        Vault::parse("1:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=").unwrap()
    }

    const TEST_URL: &str = "http://fake:8080/v1";

    fn start(test_url: Option<&str>, key: Option<&str>) -> Start {
        Start { test_url: test_url.map(Into::into), key: key.map(Into::into) }
    }

    fn begin(store: &FakeStore, start: &Start) {
        now(start_shared_model(store, &limits(), &vault(), start)).unwrap();
    }

    fn shared(store: &FakeStore) -> Endpoint {
        store.records().shared.clone().unwrap()
    }

    #[test]
    fn without_a_key_or_a_test_provider_there_is_no_shared_model() {
        let store = FakeStore::default();
        begin(&store, &start(None, None));
        assert!(store.records().shared.is_none() && store.records().grants.is_empty());
    }

    #[test]
    fn the_test_provider_is_granted_and_becomes_the_shared_model() {
        let store = FakeStore::default();
        begin(&store, &start(Some(TEST_URL), None));
        assert_eq!(store.records().grants, [(None, "fake".to_owned(), 8080)]);
        let saved = shared(&store);
        assert_eq!((saved.name.as_str(), saved.base_url.as_str()), ("Test provider", TEST_URL));
        assert_eq!((saved.model.as_str(), saved.reasoning), ("fake", false));
        assert_eq!(saved.context_tokens, limits().default_model_context);
        assert_eq!((saved.key_cipher, saved.key_version), (None, None));
    }

    #[test]
    fn a_key_replaces_the_test_model_in_the_same_row_and_is_sealed_for_it() {
        let store = FakeStore::default();
        begin(&store, &start(Some(TEST_URL), None));
        let id = shared(&store).id;
        begin(&store, &start(Some(TEST_URL), Some("sk-one")));
        let (saved, limits) = (shared(&store), limits());
        assert_eq!((saved.id, &saved.name, saved.reasoning), (id, &limits.default_model_name, true));
        assert_eq!((&saved.base_url, &saved.model), (&limits.default_model_url, &limits.default_model_id));
        let bound = model_key_binding(None, id, &saved.base_url);
        let key = vault().decrypt(&saved.key_cipher.unwrap(), saved.key_version.unwrap(), &bound).unwrap();
        assert_eq!(key, "sk-one");
        // A later key replaces the earlier one; starting without a key leaves it.
        begin(&store, &start(None, Some("sk-two")));
        begin(&store, &start(Some(TEST_URL), None));
        assert_eq!((store.records().saves, shared(&store).id), (3, id));
        assert_eq!(shared(&store).base_url, limits.default_model_url);
    }

    #[test]
    fn a_model_an_admin_chose_is_left_alone() {
        let limits = limits();
        let chosen = [
            ("https://models.example/v1", limits.default_model_id.as_str()),
            (limits.default_model_url.as_str(), "another"),
        ];
        for (base_url, model) in chosen {
            let store = FakeStore::default();
            begin(&store, &start(Some(TEST_URL), None));
            let mut admins = shared(&store);
            (admins.base_url, admins.model) = (base_url.into(), model.into());
            store.records().shared = Some(admins.clone());
            begin(&store, &start(Some(TEST_URL), Some("sk")));
            assert_eq!(shared(&store), admins);
        }
    }
}
