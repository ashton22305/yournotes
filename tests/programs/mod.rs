//! Each program in `src/bin` run as Compose runs it: as its own process, told everything through the
//! environment, and stopped with SIGTERM. This is what shows that a service is wired to the settings
//! it names; `src/bin` has no other tests.

use super::common::terminate;
use super::common::{
    MIGRATING, config_with, database_url, empty_database, image_stream, parser_process, pdf_of, pool_as,
};
use super::{ORIGIN, Person, STORAGE_ACCOUNT, STORAGE_KEY, base64_32, free_port, id, lecture};
use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::process::{Output, Stdio};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use yournotes::config::Limits;
use yournotes::services::office::OfficeLimits;
use yournotes::services::parser::{Flags, Rules};
use yournotes::services::render::PictureRules;

const API: &str = env!("CARGO_BIN_EXE_api");
const AUTH: &str = env!("CARGO_BIN_EXE_auth");
const ADMIN: &str = env!("CARGO_BIN_EXE_admin");
const GATEWAY: &str = env!("CARGO_BIN_EXE_gateway");
const WORKER: &str = env!("CARGO_BIN_EXE_worker");
const MAINTENANCE: &str = env!("CARGO_BIN_EXE_maintenance");
const MIGRATE: &str = env!("CARGO_BIN_EXE_migrate");
const PARSER: &str = env!("CARGO_BIN_EXE_parser");
const FETCHER: &str = env!("CARGO_BIN_EXE_fetcher");
const FAKE: &str = env!("CARGO_BIN_EXE_fake-provider");

type Env = Vec<(&'static str, String)>;

fn program(path: &str, env: &Env) -> Command {
    let mut command = Command::new(path);
    // Nothing from the developer's shell reaches the program; the profile setting keeps its coverage.
    let kept = ["PATH", "PDFIUM_DIR", "LLVM_PROFILE_FILE"];
    let kept = kept.into_iter().filter_map(|name| Some((name, std::env::var_os(name)?)));
    command.env_clear().envs(kept).envs(env.iter().map(|(name, value)| (name, value))).kill_on_drop(true);
    command
}

/// Runs a program that ends by itself.
async fn run(path: &str, args: &[&str], env: &Env) -> Output {
    let done = program(path, env).args(args).output();
    tokio::time::timeout(Duration::from_secs(60), done).await.expect("the program did not end").unwrap()
}

async fn succeeds(path: &str, args: &[&str], env: &Env) {
    let out = run(path, args, env).await;
    let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "{path} {args:?}: {said}");
}

/// Why a program that should not have run did not.
async fn fails(path: &str, args: &[&str], env: &Env) -> String {
    let out = run(path, args, env).await;
    assert!(!out.status.success(), "{path} {args:?} should have failed");
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// A program that stays up.
fn start(path: &str, env: &Env) -> Child {
    program(path, env).stdout(Stdio::null()).spawn().unwrap()
}

/// A server, once it answers on `port`; nothing if it ended, as it does when the port was taken.
async fn server(path: &str, env: &Env, port: u16) -> Option<Child> {
    let mut child = start(path, env);
    for _ in 0..200 {
        let answers = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_ok();
        // The answer may be another test's server, on a port this program then fails to get.
        tokio::time::sleep(Duration::from_millis(100)).await;
        if child.try_wait().unwrap().is_some() {
            return None;
        }
        if answers {
            return Some(child);
        }
    }
    panic!("{path} did not listen");
}

fn listen(port: u16) -> (&'static str, String) {
    ("LISTEN", format!("127.0.0.1:{port}"))
}

async fn fake() -> (Child, String) {
    for _ in 0..10 {
        let port = free_port();
        let url = format!("http://127.0.0.1:{port}");
        let env = vec![listen(port), ("FAKE_URL", url.clone()), ("FAKE_PUBLIC_URL", url.clone())];
        if let Some(provider) = server(FAKE, &env, port).await {
            return (provider, url);
        }
    }
    panic!("the test provider would not start");
}

fn storage() -> Env {
    let host = std::env::var("TEST_STORAGE_HOST").expect("TEST_STORAGE_HOST");
    vec![
        ("STORAGE_ACCOUNT", STORAGE_ACCOUNT.into()),
        ("STORAGE_KEY", STORAGE_KEY.into()),
        ("BLOB_URL", format!("http://{host}:10000/{STORAGE_ACCOUNT}")),
        ("QUEUE_URL", format!("http://{host}:10001/{STORAGE_ACCOUNT}")),
    ]
}

/// What the programs of one installation are told, as compose.yaml tells them.
struct Install {
    database: String,
    fake: String,
}

impl Install {
    fn database(&self, user: &str) -> (&'static str, String) {
        let password = if user == "postgres" { "test" } else { "pw" };
        ("DATABASE_URL", database_url(&self.database, user, password))
    }

    fn migrate(&self) -> Env {
        let mut env = storage();
        env.push(self.database("postgres"));
        for name in ["AUTH_DB_PASSWORD", "ADMIN_DB_PASSWORD", "API_DB_PASSWORD"] {
            env.push((name, "pw".into()));
        }
        env.extend([("WORKER_DB_PASSWORD", "pw".into()), ("GATEWAY_DB_PASSWORD", "pw".into())]);
        env.push(("GATEWAY_KEYS", format!("1:{}", base64_32())));
        env.push(("TEST_MODEL_URL", format!("{}/v1", self.fake)));
        env.push(("EMBEDDING_MODEL", "another-model".into()));
        env
    }

    /// A service a browser reaches: its database user and port.
    fn web(&self, user: &str, port: u16) -> Env {
        vec![self.database(user), listen(port), ("PUBLIC_ORIGIN", ORIGIN.into())]
    }

    /// A service that talks to the sign-in provider.
    fn identity(&self, user: &str, port: u16) -> Env {
        let mut env = self.web(user, port);
        env.push(("OIDC_AUTHORITY", self.fake.clone()));
        env
    }

    fn auth(&self, port: u16) -> Env {
        let mut env = self.identity("auth", port);
        env.extend([("OIDC_CLIENT_ID", "yournotes".into()), ("OIDC_CLIENT_SECRET", "fake".into())]);
        env
    }

    fn admin(&self, port: u16) -> Env {
        let mut env = self.identity("admin", port);
        env.extend([("GRAPH_CLIENT_ID", "yournotes-admin".into()), ("GRAPH_CLIENT_SECRET", "fake".into())]);
        env.push(("GRAPH_URL", format!("{}/graph", self.fake)));
        env.push(("TENANT_DOMAIN", "example.onmicrosoft.com".into()));
        env
    }

    fn gateway(&self, port: u16, internal: u16) -> Env {
        let mut env = self.web("gateway", port);
        env.push(("GATEWAY_KEYS", format!("1:{}", base64_32())));
        env.push(("INTERNAL_LISTEN", format!("127.0.0.1:{internal}")));
        env
    }

    fn embedding(&self) -> Env {
        let mut env = storage();
        env.push(("EMBEDDING_URL", format!("{}/v1", self.fake)));
        env.push(("EMBEDDING_MODEL", "fake-embedding".into()));
        env
    }

    /// The test provider is on a private address, which the fetcher is told it may reach.
    fn fetcher(&self, port: u16) -> Env {
        vec![listen(port), ("FETCH_PRIVATE", self.fake.replace("http://", ""))]
    }

    fn api(&self, port: u16, gateway: u16, fetcher: u16) -> Env {
        let mut env = self.embedding();
        env.push(("FETCHER_URL", format!("http://127.0.0.1:{fetcher}")));
        env.extend(self.web("api", port));
        env.push(("GATEWAY_URL", format!("http://127.0.0.1:{gateway}")));
        env
    }

    fn worker(&self, parser: u16, gateway: u16) -> Env {
        let mut env = self.embedding();
        env.extend([self.database("worker"), ("PARSER_URL", format!("http://127.0.0.1:{parser}"))]);
        env.push(("GATEWAY_URL", format!("http://127.0.0.1:{gateway}")));
        env
    }

    fn maintenance(&self) -> Env {
        let mut env = storage();
        env.push(self.database("worker"));
        env
    }

    /// The auth, admin, api, gateway and fetcher programs, the ports the first four listen on, and
    /// the gateway's port for other services.
    async fn web_services(&self) -> (Vec<Child>, [u16; 4], u16) {
        for _ in 0..10 {
            let ports = [free_port(), free_port(), free_port(), free_port()];
            let (internal, fetcher) = (free_port(), free_port());
            if let Some(services) = self.web_services_on(ports, internal, fetcher).await {
                return (services, ports, internal);
            }
        }
        panic!("the services would not start");
    }

    async fn web_services_on(&self, ports: [u16; 4], internal: u16, fetcher: u16) -> Option<Vec<Child>> {
        let [auth, admin, api, gateway] = ports;
        Some(vec![
            server(AUTH, &self.auth(auth), auth).await?,
            server(ADMIN, &self.admin(admin), admin).await?,
            server(GATEWAY, &self.gateway(gateway, internal), gateway).await?,
            server(FETCHER, &self.fetcher(fetcher), fetcher).await?,
            server(API, &self.api(api, internal, fetcher), api).await?,
        ])
    }
}

/// A database that `migrate` has prepared, with the test provider running.
async fn installed() -> (Install, Child) {
    let (provider, url) = fake().await;
    let _one = MIGRATING.lock().await;
    let install = Install { database: empty_database().await, fake: url };
    succeeds(MIGRATE, &[], &install.migrate()).await;
    (install, provider)
}

/// An admin and the student they added, both signed in.
async fn people(ports: [u16; 4]) -> (Person, Person) {
    let admin = Person::at(ports);
    assert_eq!(admin.sign_in("admin@example.com").await, 303);
    let email = json!({"email": "student@example.com"});
    admin.ok("POST", "/api/admin/accounts", Some(email), 201).await;
    let student = Person::at(ports);
    assert_eq!(student.sign_in("student@example.com").await, 303);
    (admin, student)
}

async fn until_ready(student: &Person, source: &str) {
    let path = format!("/api/sources/{source}");
    for _ in 0..600 {
        if student.ok("GET", &path, None, 200).await["status"] == "ready" {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the file was never read");
}

async fn count(owner: &PgPool, sql: &'static str) -> i64 {
    let (n,): (i64,) = sqlx::query_as(sql).fetch_one(owner).await.unwrap();
    n
}

async fn stop_all(programs: Vec<Child>) {
    for child in programs {
        assert!(terminate(child).await.success(), "a program did not stop cleanly");
    }
}

#[tokio::test]
async fn a_new_installation_answers_a_question_and_every_program_stops_cleanly() {
    let (install, provider) = installed().await;
    let (mut programs, ports, internal) = install.web_services().await;
    let (parser, parser_port) = parser_process(&[]).await;
    let (_admin, student) = people(ports).await;
    let shared = student.ok("GET", "/api/endpoints", None, 200).await;
    assert_eq!(shared["shared"]["name"], "Test provider", "migrate set the shared model: {shared}");
    let notebook = id(&student.ok("POST", "/api/notebooks", Some(json!({"name": "Biology"})), 201).await);
    let source = id(&student.upload(&notebook, "lecture.pdf", &lecture()).await.json());
    // A link goes from the api to the fetcher program, which brings the page.
    let page = format!("{}/pages/cells", install.fake);
    let body = "<h1>Stomata</h1><p>Guard cells open and close the stomata.</p>";
    assert!(reqwest::Client::new().put(&page).body(body).send().await.unwrap().status().is_success());
    let links = format!("/api/notebooks/{notebook}/links");
    let link = id(&student.ok("POST", &links, Some(json!({"url": page})), 202).await);

    let mut drain = install.worker(parser_port, internal);
    drain.push(("WORKER_DRAIN", "true".into()));
    succeeds(WORKER, &[], &drain).await;
    until_ready(&student, &link).await;
    let path = format!("/api/notebooks/{notebook}/conversations");
    let conversation = id(&student.ok("POST", &path, None, 201).await);
    let (kind, result) = student.ask(&conversation, "Where does aerobic respiration happen?").await;
    assert_eq!((kind.as_str(), &result["messages"][1]["outcome"]), ("result", &json!("answered")), "{result}");

    // `migrate reembed` queues what another embedding model did than the one it is told.
    succeeds(MIGRATE, &["reembed"], &install.migrate()).await;
    let queued = student.ok("GET", &format!("/api/sources/{source}"), None, 200).await;
    assert_eq!(queued["status"], "processing", "{queued}");

    // Without WORKER_DRAIN the worker stays, and reads what arrives later.
    programs.push(start(WORKER, &install.worker(parser_port, internal)));
    let later = id(&student.upload(&notebook, "week2.txt", b"Ribosomes make proteins.").await.json());
    until_ready(&student, &later).await;
    until_ready(&student, &source).await;

    student.ok("DELETE", &format!("/api/sources/{source}"), None, 204).await;
    let owner = pool_as(&install.database, "postgres", "test");
    let waiting = "SELECT count(*) FROM file_cleanup";
    assert_eq!(count(&owner, waiting).await, 1);
    succeeds(MAINTENANCE, &[], &install.maintenance()).await;
    assert_eq!(count(&owner, waiting).await, 0, "one run removes the deleted file");

    programs.extend([parser, provider]);
    stop_all(programs).await;
}

#[tokio::test]
async fn maintenance_repeats_until_told_to_stop() {
    let (install, provider) = installed().await;
    let owner = pool_as(&install.database, "postgres", "test");
    let mut env = install.maintenance();
    env.push(("MAINTENANCE_EVERY", "1".into()));
    let maintenance = start(MAINTENANCE, &env);
    // Two files queued one after the other: the second is only removed by a later run.
    for _ in 0..2 {
        let queue = "INSERT INTO file_cleanup (source_id) VALUES (gen_random_uuid())";
        sqlx::query(queue).execute(&owner).await.unwrap();
        for _ in 0..100 {
            if count(&owner, "SELECT count(*) FROM file_cleanup").await == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(count(&owner, "SELECT count(*) FROM file_cleanup").await, 0);
    }
    stop_all(vec![maintenance, provider]).await;
}

#[tokio::test]
async fn a_failed_run_ends_maintenance_only_when_it_runs_once() {
    let mut env = storage();
    env.push(("DATABASE_URL", database_url("no_such_database", "worker", "pw")));
    env.push(("YN_CONFIG", quick_to_give_up()));
    assert!(fails(MAINTENANCE, &[], &env).await.contains("Error"));
    env.push(("MAINTENANCE_EVERY", "1".into()));
    let mut maintenance = program(MAINTENANCE, &env).stdout(Stdio::piped()).spawn().unwrap();
    let mut log = BufReader::new(maintenance.stdout.take().unwrap()).lines();
    // It says so, and tries again.
    for _ in 0..2 {
        let line = tokio::time::timeout(Duration::from_secs(30), log.next_line()).await.unwrap().unwrap().unwrap();
        assert!(line.contains("maintenance_failed"), "{line}");
    }
    assert!(terminate(maintenance).await.success());
}

/// The shipped configuration, but not waiting long for a database.
fn quick_to_give_up() -> String {
    let file = std::env::temp_dir().join(format!("yn-quick-{}.toml", std::process::id()));
    std::fs::write(&file, config_with(&[("db_acquire_seconds", "1")])).unwrap();
    file.to_string_lossy().into_owned()
}

#[tokio::test]
async fn migrate_grants_a_private_address_and_refuses_what_it_does_not_know() {
    let (install, provider) = installed().await;
    let owner = pool_as(&install.database, "postgres", "test");
    let env = install.migrate();
    succeeds(MIGRATE, &["grant", "shared", "10.0.0.7", "1234"], &env).await;
    let granted = "SELECT count(*) FROM private_grant WHERE account_id IS NULL AND host = '10.0.0.7' AND port = 1234";
    assert_eq!(count(&owner, granted).await, 1);
    assert!(fails(MIGRATE, &["grant", "nobody@example.com", "10.0.0.7", "1"], &env).await.contains("No account"));
    assert!(fails(MIGRATE, &["grant", "shared", "10.0.0.7", "port"], &env).await.contains("ParseIntError"));
    assert!(fails(MIGRATE, &["forget"], &env).await.contains("usage: migrate"));
    stop_all(vec![provider]).await;
}

/// Without the gateway's keys, as outside development, no model is set.
#[tokio::test]
async fn migrate_sets_no_shared_model_without_the_gateways_keys() {
    let _one = MIGRATING.lock().await;
    let install = Install { database: empty_database().await, fake: "http://127.0.0.1:1".into() };
    let mut env = install.migrate();
    env.retain(|(name, _)| *name != "GATEWAY_KEYS");
    succeeds(MIGRATE, &[], &env).await;
    let owner = pool_as(&install.database, "postgres", "test");
    assert_eq!(count(&owner, "SELECT count(*) FROM endpoint").await, 0);
}

#[tokio::test]
async fn a_program_without_a_setting_it_needs_says_which_and_does_not_start() {
    let none = Env::new();
    let needs = [
        (API, "PUBLIC_ORIGIN"),
        (AUTH, "PUBLIC_ORIGIN"),
        (ADMIN, "PUBLIC_ORIGIN"),
        (GATEWAY, "PUBLIC_ORIGIN"),
        (WORKER, "STORAGE_ACCOUNT"),
        (MAINTENANCE, "DATABASE_URL"),
        (MIGRATE, "DATABASE_URL"),
    ];
    for (path, setting) in needs {
        let said = fails(path, &[], &none).await;
        assert!(said.contains(&format!("{setting} is not set")), "{path}: {said}");
    }
    let lost = vec![("YN_CONFIG", "/nonexistent/yournotes.toml".to_owned())];
    for path in [API, PARSER, FETCHER] {
        assert!(fails(path, &[], &lost).await.contains("cannot read /nonexistent/yournotes.toml"), "{path}");
    }
}

fn rules() -> Rules {
    let limits = Limits::defaults().unwrap();
    let flags = Flags { min_chars: 1, unreadable_percent: 50, image_percent: 50.0 };
    let office = OfficeLimits {
        max_entries: limits.office_max_entries,
        max_unpacked_bytes: 1_000_000,
        max_ratio: limits.office_max_ratio,
    };
    let pictures = PictureRules {
        image_percent: 5.0,
        min_shapes: 25,
        side_px: 100,
        jpeg_quality: 80,
        max_per_file: 1,
        max_image_side_px: 100,
        max_total_bytes: 1_000_000,
    };
    Rules {
        max_pages: 2,
        max_text_bytes: 100,
        text_unit_lines: 2,
        flags,
        office,
        max_heading_chars: limits.max_heading_chars,
        max_tag_bytes: limits.max_tag_bytes(),
        pictures,
    }
}

/// The parser reads each file in a child of itself, which is given no environment to speak of, so it
/// is run here as the service runs it.
#[tokio::test]
async fn the_parsers_child_reads_a_file_from_its_input() {
    let rules = serde_json::to_string(&rules()).unwrap();
    let mut command = program(PARSER, &Env::new());
    command.args(["child", "text/plain", &rules]).stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut child = command.spawn().unwrap();
    child.stdin.take().unwrap().write_all(b"one\ntwo\nthree\n").await.unwrap();
    let done = tokio::time::timeout(Duration::from_secs(60), child.wait_with_output()).await;
    let out = done.expect("the child did not end").unwrap();
    assert!(out.status.success());
    let read: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(read["Ok"]["units"].as_array().unwrap().len(), 2, "{read}");
    assert!(fails(PARSER, &["child"], &Env::new()).await.contains("the child needs a type and its rules"));
}

/// Pages are drawn by another such child, which writes a line for each.
#[tokio::test]
async fn the_parsers_child_draws_the_pages_it_is_given() {
    let rules = serde_json::to_string(&rules().pictures).unwrap();
    let mut command = program(PARSER, &Env::new());
    command.args(["draw", &rules, "[1]"]).stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut child = command.spawn().unwrap();
    child.stdin.take().unwrap().write_all(&pdf_of(&[image_stream(400)])).await.unwrap();
    let done = tokio::time::timeout(Duration::from_secs(60), child.wait_with_output()).await;
    let out = done.expect("the child did not end").unwrap();
    assert!(out.status.success());
    let drawn: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!((&drawn["unit"], &drawn["media_type"]), (&json!(1), &json!("image/jpeg")), "{drawn}");
    assert!(fails(PARSER, &["draw"], &Env::new()).await.contains("drawing needs its rules and pages"));
}

async fn post(provider: &str, path: &str, body: Value) -> (u16, String) {
    let reply = reqwest::Client::new().post(format!("{provider}{path}")).json(&body).send().await.unwrap();
    (reply.status().as_u16(), reply.text().await.unwrap())
}

async fn chat(provider: &str, model: &str, last: &str, extra: Value) -> (u16, String) {
    let mut body = json!({"model": model, "messages": [{"role": "user", "content": last}]});
    body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    post(provider, "/v1/chat/completions", body).await
}

/// Reading pictures, and the ways a model named for it fails at anything.
async fn pictures_are_played(url: &str) {
    let plain = json!({});
    let failed = chat(url, "fake-broke", "hi", plain.clone()).await;
    assert!(failed.0 == 200 && failed.1.contains("\"error\""), "{failed:?}");
    assert_eq!(chat(url, "fake-refuses", "hi", plain.clone()).await.0, 400);
    assert_eq!(chat(url, "fake-garbled", "hi", plain.clone()).await.1, "this is not JSON");
    let slow = chat(url, "fake-slow", "hi", plain.clone());
    assert!(tokio::time::timeout(Duration::from_secs(1), slow).await.is_err());

    // A picture says what the test wrote into it; one with nothing written is a page about osmosis.
    for (bytes, said) in [("yn-picture:Words|A figure.:end", "A figure."), ("plain", "Osmosis")] {
        let picture = format!("data:image/png;base64,{}", BASE64.encode(bytes));
        let parts = json!([{"type": "text", "text": json!({"task": "read_picture"}).to_string()},
            {"type": "image_url", "image_url": {"url": picture}}]);
        let body = json!({"model": "fake", "messages": [{"role": "user", "content": parts}]});
        let reading = post(url, "/v1/chat/completions", body).await.1;
        assert!(reading.contains(said), "{reading}");
    }
    let asked = json!({"question": "Which picture?", "passages": [{"id": "E1", "text": "", "picture": "attached"}]});
    let draft = chat(url, "fake", &asked.to_string(), plain).await.1;
    assert!(draft.contains("The picture shows it."), "{draft}");
}

/// The end-to-end tests rely on these, so they are held to here too.
#[tokio::test]
async fn the_test_provider_plays_the_awkward_models() {
    let (provider, url) = fake().await;
    let plain = json!({});
    let one = json!({"max_tokens": 10, "temperature": 0});
    assert_eq!(chat(&url, "fake-reasoning", "hi", one.clone()).await.0, 400);
    assert_eq!(chat(&url, "fake-reasoning", "hi", plain.clone()).await.0, 200);
    let small = json!({"max_completion_tokens": 9000});
    assert_eq!(chat(&url, "fake-small-reasoning", "hi", small).await.0, 400);
    assert_eq!(chat(&url, "fake-locked", "hi", plain.clone()).await.0, 401);
    let thought = chat(&url, "fake-thinker", "hi", one).await.1;
    assert!(thought.contains("\"finish_reason\":\"length\""), "{thought}");
    assert_eq!(chat(&url, "fake", "broken-reply", plain.clone()).await.1, "this is not JSON");
    let unreadable = chat(&url, "fake", "slow-chat unreadable-reply", plain.clone()).await.1;
    assert!(unreadable.contains("\"content\":null"), "{unreadable}");
    let verdicts = chat(&url, "fake", r#"{"claims": [{"id": "c1"}]}"#, plain.clone()).await.1;
    assert!(verdicts.contains("supported"), "{verdicts}");
    let again = chat(&url, "fake", r#"{"failed_claims": []}"#, plain).await.1;
    assert!(again.contains("answerable"), "{again}");
    pictures_are_played(&url).await;
    let form = reqwest::get(format!("{url}/authorize?state=%22x%3C")).await.unwrap().text().await.unwrap();
    assert!(form.contains("value=\"&quot;x&lt;\""), "{form}");
    let slow = post(&url, "/v1/embeddings", json!({"input": ["slow-embed"]}));
    assert!(tokio::time::timeout(Duration::from_secs(1), slow).await.is_err());
    stop_all(vec![provider]).await;
}
