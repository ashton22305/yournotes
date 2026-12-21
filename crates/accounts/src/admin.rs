//! The admin dashboard: accounts and storage limits. It never sees content.

use crate::oidc::{Directory, UserDirectory};
use crate::store::{Account, AdminStore, AdminTx};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, patch};
use axum::{Json, Router};
use serde::Deserialize;
use sqlx::PgPool;
use std::sync::Arc;
use uuid::Uuid;
use yn_core::error::{Error, Result};
use yn_core::web::{Body, Session};

pub struct Admin<S = PgPool, D = Directory> {
    pub db: S,
    pub email_chars: usize,
    pub password_chars: usize,
    pub directory: D,
}

pub fn router<S, D>(state: Arc<Admin<S, D>>) -> Router
where
    S: AdminStore + 'static,
    D: UserDirectory + 'static,
{
    Router::new()
        .route("/api/admin/accounts", get(list::<S, D>).post(add::<S, D>))
        .route("/api/admin/accounts/{id}", patch(change::<S, D>).delete(remove::<S, D>))
        .with_state(state)
}

/// The admin's own account id, or an error: an admin role and a sign-in from the last hour.
async fn admin<S: AdminStore>(db: &S, token: &str) -> Result<(S::Tx, Uuid)> {
    let mut tx = db.begin(token).await?;
    let (id, recent) = tx.caller().await?;
    let id = id.ok_or_else(Error::unauthenticated)?;
    yn_core::log::set_account(id);
    if !recent {
        return Err(Error::forbidden("Sign out and in again to use the admin dashboard."));
    }
    Ok((tx, id))
}

async fn list<S: AdminStore, D: UserDirectory>(
    State(app): State<Arc<Admin<S, D>>>,
    Session(token): Session,
) -> Result<Json<Vec<Account>>> {
    let (mut tx, _) = admin(&app.db, &token).await?;
    Ok(Json(tx.accounts().await?))
}

async fn audit(tx: &mut impl AdminTx, admin: Uuid, action: &str, target: Uuid) -> Result<()> {
    tx.audit(admin, action, target).await?;
    yn_core::log::info("admin_action", serde_json::json!({"account_id": admin, "action": action, "target_id": target}));
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewAccount {
    email: String,
}

fn temporary_password(chars: usize) -> Result<String> {
    // Upper, lower, digit and symbol, as Entra requires, then 96 random bits.
    Ok(format!("Aa1-{}", yn_core::web::new_token()?.chars().take(chars).collect::<String>()))
}

fn looks_like_email(email: &str, max: usize) -> bool {
    let named = email.split_once('@').is_some_and(|(name, domain)| !name.is_empty() && domain.contains('.'));
    email.len() <= max && named && !email.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn clean_email(email: &str, max: usize) -> Result<String> {
    let email = email.trim().to_lowercase();
    looks_like_email(&email, max).then_some(email).ok_or_else(|| Error::invalid("Enter an email address."))
}

async fn create(directory: &impl UserDirectory, tx: &mut impl AdminTx, email: &str, password: &str) -> Result<Uuid> {
    let oid = directory.create(email, password).await?;
    let saved = tx.add_account(&oid, email).await;
    if saved.is_err() {
        // Do not leave an account nobody knows the password of.
        directory.delete(&oid).await.ok();
    }
    saved
}

async fn add<S: AdminStore, D: UserDirectory>(
    State(app): State<Arc<Admin<S, D>>>,
    Session(token): Session,
    Body(new): Body<NewAccount>,
) -> Result<(StatusCode, Json<serde_json::Value>)> {
    let email = clean_email(&new.email, app.email_chars)?;
    let (mut tx, me) = admin(&app.db, &token).await?;
    let password = temporary_password(app.password_chars)?;
    let id = create(&app.directory, &mut tx, &email, &password).await?;
    audit(&mut tx, me, "add", id).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(serde_json::json!({"id": id, "email": email, "temporary_password": password}))))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    enabled: Option<bool>,
    storage_limit: Option<i64>,
}

/// The account being changed, and the admin changing it.
struct Target {
    admin: Uuid,
    id: Uuid,
    oid: String,
}

async fn target(tx: &mut impl AdminTx, admin: Uuid, id: Uuid) -> Result<Target> {
    let oid = tx.object_id(id).await?.ok_or_else(Error::not_found)?;
    Ok(Target { admin, id, oid })
}

fn not_yourself(me: Uuid, id: Uuid) -> Result<()> {
    if me == id {
        return Err(Error::conflict("You can't disable or delete your own account."));
    }
    Ok(())
}

async fn set_limit(tx: &mut impl AdminTx, who: &Target, limit: i64) -> Result<()> {
    if limit < 0 {
        return Err(Error::invalid("A storage limit can't be negative."));
    }
    tx.set_quota(who.id, limit).await?;
    audit(tx, who.admin, "storage_limit", who.id).await
}

async fn set_enabled(directory: &impl UserDirectory, tx: &mut impl AdminTx, who: &Target, enabled: bool) -> Result<()> {
    if !enabled {
        not_yourself(who.admin, who.id)?;
    }
    directory.set_enabled(&who.oid, enabled).await?;
    tx.set_enabled(who.id, enabled).await?;
    audit(tx, who.admin, if enabled { "enable" } else { "disable" }, who.id).await
}

async fn change<S: AdminStore, D: UserDirectory>(
    State(app): State<Arc<Admin<S, D>>>,
    Session(token): Session,
    Path(id): Path<Uuid>,
    Body(change): Body<Change>,
) -> Result<Json<Account>> {
    let (mut tx, me) = admin(&app.db, &token).await?;
    let who = target(&mut tx, me, id).await?;
    if let Some(limit) = change.storage_limit {
        set_limit(&mut tx, &who, limit).await?;
    }
    if let Some(enabled) = change.enabled {
        set_enabled(&app.directory, &mut tx, &who, enabled).await?;
    }
    let row = tx.account(id).await?;
    tx.commit().await?;
    Ok(Json(row))
}

async fn remove<S: AdminStore, D: UserDirectory>(
    State(app): State<Arc<Admin<S, D>>>,
    Session(token): Session,
    Path(id): Path<Uuid>,
) -> Result<StatusCode> {
    let (mut tx, me) = admin(&app.db, &token).await?;
    not_yourself(me, id)?;
    let who = target(&mut tx, me, id).await?;
    app.directory.delete(&who.oid).await?;
    // Sessions and leases end now; the data is removed 30 days later.
    tx.mark_deleted(id).await?;
    audit(&mut tx, me, "delete", id).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{client, serve};
    use serde_json::{Value, json};
    use std::collections::BTreeMap;
    use std::sync::{Mutex, MutexGuard};
    use yn_core::error::Dependency;

    #[derive(Clone)]
    struct Record {
        oid: String,
        email: String,
        enabled: bool,
        deleted: bool,
        quota: i64,
    }

    impl Record {
        fn shown(&self, id: Uuid) -> Account {
            let status = if self.enabled { "active" } else { "disabled" };
            let (email, storage_limit) = (self.email.clone(), self.quota);
            Account { id, email, status: status.into(), storage_used: 5, storage_limit }
        }
    }

    #[derive(Clone, Default)]
    struct Records {
        accounts: BTreeMap<Uuid, Record>,
        audit: Vec<(Uuid, String, Uuid)>,
    }

    /// What is committed, and what the next transaction is to find.
    #[derive(Clone, Default)]
    struct FakeStore {
        committed: Arc<Mutex<Records>>,
        me: Uuid,
        /// The admin's session is older than an hour.
        stale: bool,
        refuses_insert: bool,
    }

    impl FakeStore {
        fn records(&self) -> MutexGuard<'_, Records> {
            self.committed.lock().unwrap()
        }
    }

    struct FakeTx {
        store: FakeStore,
        records: Records,
        session: bool,
    }

    impl AdminStore for FakeStore {
        type Tx = FakeTx;

        async fn begin(&self, token: &str) -> Result<FakeTx> {
            let records = self.records().clone();
            Ok(FakeTx { store: self.clone(), records, session: token == "admin" })
        }
    }

    impl FakeTx {
        fn live(&mut self, id: Uuid) -> Option<&mut Record> {
            self.records.accounts.get_mut(&id).filter(|a| !a.deleted)
        }
    }

    impl AdminTx for FakeTx {
        async fn caller(&mut self) -> Result<(Option<Uuid>, bool)> {
            Ok((self.session.then_some(self.store.me), !self.store.stale))
        }

        async fn accounts(&mut self) -> Result<Vec<Account>> {
            let live = self.records.accounts.iter().filter(|(_, a)| !a.deleted);
            Ok(live.map(|(id, a)| a.shown(*id)).collect())
        }

        async fn account(&mut self, id: Uuid) -> Result<Account> {
            self.live(id).map(|a| a.shown(id)).ok_or_else(Error::not_found)
        }

        async fn object_id(&mut self, id: Uuid) -> Result<Option<String>> {
            Ok(self.live(id).map(|a| a.oid.clone()))
        }

        async fn add_account(&mut self, oid: &str, email: &str) -> Result<Uuid> {
            if self.store.refuses_insert {
                return Err(Error::unavailable(Dependency::Database));
            }
            let id = Uuid::new_v4();
            self.records.accounts.insert(id, record(oid, email));
            Ok(id)
        }

        async fn set_quota(&mut self, id: Uuid, bytes: i64) -> Result<()> {
            self.live(id).ok_or_else(Error::not_found)?.quota = bytes;
            Ok(())
        }

        async fn set_enabled(&mut self, id: Uuid, enabled: bool) -> Result<()> {
            self.live(id).ok_or_else(Error::not_found)?.enabled = enabled;
            Ok(())
        }

        async fn mark_deleted(&mut self, id: Uuid) -> Result<()> {
            self.live(id).ok_or_else(Error::not_found)?.deleted = true;
            Ok(())
        }

        async fn audit(&mut self, admin: Uuid, action: &str, target: Uuid) -> Result<()> {
            self.records.audit.push((admin, action.into(), target));
            Ok(())
        }

        async fn commit(self) -> Result<()> {
            *self.store.records() = self.records;
            Ok(())
        }
    }

    fn record(oid: &str, email: &str) -> Record {
        Record { oid: oid.into(), email: email.into(), enabled: true, deleted: false, quota: 100 }
    }

    /// Notes each call. `fails` names the one operation that does.
    #[derive(Clone, Default)]
    struct FakeDirectory {
        calls: Arc<Mutex<Vec<String>>>,
        fails: Option<&'static str>,
    }

    impl FakeDirectory {
        fn note(&self, operation: &str, call: String) -> Result<()> {
            self.calls.lock().unwrap().push(call);
            if self.fails == Some(operation) {
                return Err(Error::unavailable(Dependency::SignIn));
            }
            Ok(())
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl UserDirectory for FakeDirectory {
        async fn create(&self, email: &str, password: &str) -> Result<String> {
            self.note("create", format!("create {email} {password}"))?;
            Ok("o-new".into())
        }

        async fn set_enabled(&self, oid: &str, enabled: bool) -> Result<()> {
            self.note("set_enabled", format!("set_enabled {oid} {enabled}"))
        }

        async fn delete(&self, oid: &str) -> Result<()> {
            self.note("delete", format!("delete {oid}"))
        }
    }

    struct Service {
        url: String,
        store: FakeStore,
        directory: FakeDirectory,
        /// An account that is not the admin's.
        ann: Uuid,
    }

    /// An admin and one other account.
    async fn service(mut store: FakeStore, directory: FakeDirectory) -> Service {
        let (me, ann) = (Uuid::new_v4(), Uuid::new_v4());
        store.me = me;
        store.records().accounts.insert(me, record("o-me", "me@example.com"));
        store.records().accounts.insert(ann, record("o-ann", "ann@example.com"));
        let state = Admin { db: store.clone(), email_chars: 30, password_chars: 24, directory: directory.clone() };
        Service { url: serve(router(Arc::new(state))).await, store, directory, ann }
    }

    async fn usual() -> Service {
        service(FakeStore::default(), FakeDirectory::default()).await
    }

    impl Service {
        async fn send(&self, method: &str, path: &str, token: &str, body: Value) -> (u16, Value) {
            let url = format!("{}/api/admin/accounts{path}", self.url);
            let request = client().request(method.parse().unwrap(), url);
            let request = request.header("cookie", format!("__Host-session={token}")).json(&body);
            let response = request.send().await.unwrap();
            let status = response.status().as_u16();
            (status, response.json().await.unwrap_or_default())
        }

        async fn change(&self, id: Uuid, body: Value) -> (u16, Value) {
            self.send("PATCH", &format!("/{id}"), "admin", body).await
        }

        async fn remove(&self, id: Uuid) -> u16 {
            self.send("DELETE", &format!("/{id}"), "admin", Value::Null).await.0
        }

        fn saved(&self, id: Uuid) -> Record {
            self.store.records().accounts[&id].clone()
        }

        fn audit(&self) -> Vec<(Uuid, String, Uuid)> {
            self.store.records().audit.clone()
        }

        fn entry(&self, action: &str, target: Uuid) -> (Uuid, String, Uuid) {
            (self.store.me, action.into(), target)
        }

        /// Nothing was saved and the directory was not asked for anything.
        fn untouched(&self) -> bool {
            let records = self.store.records();
            let same = records.accounts.values().all(|a| a.enabled && !a.deleted && a.quota == 100);
            same && records.accounts.len() == 2 && records.audit.is_empty() && self.directory.calls().is_empty()
        }

        /// Every route, as the holder of `token`.
        async fn everything(&self, token: &str) -> Vec<(u16, Value)> {
            let one = format!("/{}", self.ann);
            vec![
                self.send("GET", "", token, Value::Null).await,
                self.send("POST", "", token, json!({"email": "new@example.com"})).await,
                self.send("PATCH", &one, token, json!({"enabled": false})).await,
                self.send("DELETE", &one, token, Value::Null).await,
            ]
        }
    }

    #[tokio::test]
    async fn without_an_admins_recent_sign_in_nothing_is_shown_or_done() {
        let stale = FakeStore { stale: true, ..Default::default() };
        let old = service(stale, FakeDirectory::default()).await;
        for (status, error) in old.everything("admin").await {
            assert_eq!((status, &error["message"]), (403, &json!("Sign out and in again to use the admin dashboard.")));
        }
        assert!(old.untouched());
        let s = usual().await;
        for token in ["someone", ""] {
            for (status, error) in s.everything(token).await {
                assert_eq!((status, &error["code"]), (401, &json!("unauthenticated")));
            }
        }
        assert!(s.untouched());
    }

    #[tokio::test]
    async fn the_dashboard_lists_the_accounts() {
        let s = usual().await;
        let (status, body) = s.send("GET", "", "admin", Value::Null).await;
        assert_eq!((status, body.as_array().unwrap().len()), (200, 2));
        let ann = json!({"id": s.ann, "email": "ann@example.com", "status": "active",
            "storage_used": 5, "storage_limit": 100});
        assert!(body.as_array().unwrap().contains(&ann), "{body}");
    }

    #[tokio::test]
    async fn adding_an_account_makes_it_at_the_provider_then_saves_and_records_it() {
        let s = usual().await;
        let (status, body) = s.send("POST", "", "admin", json!({"email": " New@Example.com "})).await;
        assert_eq!((status, &body["email"]), (201, &json!("new@example.com")));
        let password = body["temporary_password"].as_str().unwrap();
        assert_eq!(password.len(), 4 + 24);
        assert_eq!(s.directory.calls(), [format!("create new@example.com {password}")]);
        let id: Uuid = body["id"].as_str().unwrap().parse().unwrap();
        assert_eq!((s.saved(id).oid.as_str(), s.saved(id).email.as_str()), ("o-new", "new@example.com"));
        assert_eq!(s.audit(), [s.entry("add", id)]);
    }

    #[tokio::test]
    async fn a_request_that_is_not_an_email_address_is_refused() {
        let s = usual().await;
        for body in [json!({"email": "nobody"}), json!({"email": "a@example.com", "admin": true})] {
            assert_eq!(s.send("POST", "", "admin", body).await.0, 422);
        }
        assert!(s.untouched());
    }

    #[tokio::test]
    async fn an_account_the_provider_will_not_make_is_not_saved() {
        let s = service(FakeStore::default(), FakeDirectory { fails: Some("create"), ..Default::default() }).await;
        assert_eq!(s.send("POST", "", "admin", json!({"email": "new@example.com"})).await.0, 503);
        assert_eq!(s.directory.calls().len(), 1);
        assert_eq!((s.store.records().accounts.len(), s.audit().len()), (2, 0));
    }

    #[tokio::test]
    async fn an_account_that_cannot_be_saved_is_taken_out_of_the_provider_again() {
        let store = FakeStore { refuses_insert: true, ..Default::default() };
        let s = service(store, FakeDirectory::default()).await;
        let (status, error) = s.send("POST", "", "admin", json!({"email": "new@example.com"})).await;
        assert_eq!((status, &error["dependency"]), (503, &json!("database")));
        assert_eq!(s.directory.calls()[1], "delete o-new");
        assert!(s.audit().is_empty());
    }

    #[tokio::test]
    async fn a_storage_limit_is_saved_recorded_and_shown() {
        let s = usual().await;
        for limit in [7, 0] {
            let (status, row) = s.change(s.ann, json!({"storage_limit": limit})).await;
            assert_eq!((status, &row["storage_limit"]), (200, &json!(limit)));
            assert_eq!(s.saved(s.ann).quota, limit);
        }
        assert_eq!(s.audit(), [s.entry("storage_limit", s.ann), s.entry("storage_limit", s.ann)]);
        assert!(s.directory.calls().is_empty());
    }

    #[tokio::test]
    async fn a_negative_storage_limit_is_refused() {
        let s = usual().await;
        let (status, error) = s.change(s.ann, json!({"storage_limit": -1})).await;
        assert_eq!((status, &error["message"]), (422, &json!("A storage limit can't be negative.")));
        assert!(s.untouched());
    }

    #[tokio::test]
    async fn disabling_and_enabling_reach_the_provider_and_the_database() {
        let s = usual().await;
        let (status, row) = s.change(s.ann, json!({"enabled": false})).await;
        assert_eq!((status, &row["status"]), (200, &json!("disabled")));
        assert!(!s.saved(s.ann).enabled);
        assert_eq!(s.change(s.ann, json!({"enabled": true})).await.1["status"], "active");
        assert!(s.saved(s.ann).enabled);
        assert_eq!(s.directory.calls(), ["set_enabled o-ann false", "set_enabled o-ann true"]);
        assert_eq!(s.audit(), [s.entry("disable", s.ann), s.entry("enable", s.ann)]);
    }

    #[tokio::test]
    async fn an_admin_may_not_disable_or_delete_themselves_but_may_enable() {
        let s = usual().await;
        let (status, error) = s.change(s.store.me, json!({"enabled": false})).await;
        assert_eq!((status, &error["message"]), (409, &json!("You can't disable or delete your own account.")));
        assert_eq!(s.remove(s.store.me).await, 409);
        assert!(s.untouched());
        assert_eq!(s.change(s.store.me, json!({"enabled": true})).await.0, 200);
    }

    #[tokio::test]
    async fn a_change_that_fails_half_way_saves_none_of_it() {
        let directory = FakeDirectory { fails: Some("set_enabled"), ..Default::default() };
        let s = service(FakeStore::default(), directory).await;
        assert_eq!(s.change(s.ann, json!({"storage_limit": 7, "enabled": false})).await.0, 503);
        assert_eq!((s.saved(s.ann).quota, s.saved(s.ann).enabled, s.audit().len()), (100, true, 0));
    }

    #[tokio::test]
    async fn deleting_takes_the_account_out_of_the_provider_and_records_it() {
        let s = usual().await;
        assert_eq!(s.remove(s.ann).await, 204);
        assert!(s.saved(s.ann).deleted);
        assert_eq!(s.directory.calls(), ["delete o-ann"]);
        assert_eq!(s.audit(), [s.entry("delete", s.ann)]);
        // Deleted is gone: it cannot be deleted or changed again.
        assert_eq!(s.remove(s.ann).await, 404);
        assert_eq!(s.change(s.ann, json!({"storage_limit": 1})).await.0, 404);
        assert_eq!(s.directory.calls().len(), 1);
    }

    #[tokio::test]
    async fn an_account_the_provider_will_not_delete_is_kept() {
        let s = service(FakeStore::default(), FakeDirectory { fails: Some("delete"), ..Default::default() }).await;
        assert_eq!(s.remove(s.ann).await, 503);
        assert!(!s.saved(s.ann).deleted && s.audit().is_empty());
    }

    #[test]
    fn an_email_address_is_trimmed_lowercased_and_checked() {
        assert_eq!(clean_email("  Ann@Example.COM ", 20).unwrap(), "ann@example.com");
        assert!(clean_email("ann@example.com", 15).is_ok(), "exactly the longest allowed");
        assert!(clean_email("ann@example.com", 14).is_err(), "one character too long");
        for bad in ["ann.example.com", "@example.com", "ann@example", "a nn@example.com", "a\tnn@example.com", ""] {
            assert!(clean_email(bad, 100).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_temporary_password_has_the_required_kinds_of_character_and_is_never_repeated() {
        let one = temporary_password(24).unwrap();
        assert_eq!(one.len(), 4 + 24);
        assert!(one.starts_with("Aa1-"));
        assert!(one.chars().skip(4).all(|c| c.is_ascii_hexdigit()));
        assert_ne!(one, temporary_password(24).unwrap());
    }
}
