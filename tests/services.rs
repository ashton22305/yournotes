//! The services, run together in this process the way a person uses them: sign in, add a model, add
//! a file, ask a question. The test provider stands in for Entra, a chat model and the embedding API;
//! a stand-in answers for the parser, which needs the PDFium library.
//!
//! Needs TEST_DATABASE_URL and TEST_STORAGE_HOST, the host of Azurite (scripts/dev provides both).

// Only with the test provider, which these tests start.
#![cfg(feature = "testkit")]
#![expect(
    clippy::too_many_lines,
    reason = "a scenario reads top to bottom, as a person would do it; its helpers are short"
)]

mod common;
mod programs;

use axum::Router;
use common::{World, parser_process, pdf, world};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use yournotes::config::Limits;
use yournotes::error::Code;
use yournotes::llm::{Chat, ChatRequest, Embedder};
use yournotes::oidc::{Directory, Provider};
use yournotes::services::{admin, api, auth, gateway, worker};
use yournotes::storage::{Account, Blobs, Queue};
use yournotes::vault::Vault;
use yournotes::web;

/// Azurite's well-known development account.
const STORAGE_ACCOUNT: &str = "devstoreaccount1";
const STORAGE_KEY: &str = "Eby8vdM02xNOcqFlqUwJPLlmEtlCDXJ1OUzFT50uSRZ6IFsuFq2UVErCz4I6tq/K1SZFPTOtr/KBHBeksoGMGw==";
const ORIGIN: &str = "https://app.test";

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// Serves a router on a free port and returns it. The port is bound before anyone else can take it.
async fn serve(router: Router) -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let listener = tokio::net::TcpListener::from_std(listener).unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    port
}

struct Provider2 {
    port: u16,
    child: tokio::process::Child,
}

impl Drop for Provider2 {
    fn drop(&mut self) {
        self.child.start_kill().ok();
    }
}

/// Starts the test provider on `port`. None if it ended at once, as when another test took the port.
async fn start_on(port: u16) -> Option<Provider2> {
    let base = format!("http://127.0.0.1:{port}");
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_fake-provider"))
        .env("LISTEN", format!("127.0.0.1:{port}"))
        .env("FAKE_URL", &base)
        .env("FAKE_PUBLIC_URL", &base)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    for _ in 0..200 {
        if child.try_wait().unwrap().is_some() {
            return None;
        }
        if tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
            return Some(Provider2 { port, child });
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    None
}

/// Starts the test provider on a free port, trying another if the port was taken first.
async fn fake_provider() -> Provider2 {
    for _ in 0..10 {
        if let Some(provider) = start_on(free_port()).await {
            return provider;
        }
    }
    panic!("the test provider would not start");
}

struct Stack {
    w: World,
    limits: Limits,
    _fake: Provider2,
    _parser: tokio::process::Child,
    fake_url: String,
    /// The auth, admin, api and gateway services.
    ports: [u16; 4],
    worker: worker::Worker,
    blobs: Blobs,
    queue: Queue,
}

/// A file store and queue of this test's own, in Azurite.
async fn storage() -> (Blobs, Queue) {
    let host = std::env::var("TEST_STORAGE_HOST").expect("TEST_STORAGE_HOST");
    let account = Account::new(STORAGE_ACCOUNT, STORAGE_KEY).unwrap();
    let container = format!("t{}", uuid::Uuid::new_v4().simple());
    let blobs = Blobs::new(account.clone(), &format!("http://{host}:10000/{STORAGE_ACCOUNT}"), &container);
    let queue = Queue::new(account, &format!("http://{host}:10001/{STORAGE_ACCOUNT}"), &container);
    blobs.create_container().await.unwrap();
    queue.create().await.unwrap();
    (blobs, queue)
}

fn a_worker(w: &World, limits: &Limits, files: (Blobs, Queue), embedder: Embedder, parser: u16) -> worker::Worker {
    worker::Worker {
        db: w.worker.clone(),
        blobs: files.0,
        queue: files.1,
        embedder,
        gateway_url: String::new(),
        parser_url: format!("http://127.0.0.1:{parser}"),
        http: reqwest::Client::new(),
        limits: limits.clone(),
    }
}

/// What each service needs to start, and a way to start it as the binaries do.
struct Parts<'a> {
    w: &'a World,
    limits: &'a Limits,
    fake_url: &'a str,
}

impl Parts<'_> {
    async fn serve(&self, router: Router, origin: Option<&str>, body: usize) -> u16 {
        serve(web::service(router, origin, body, self.limits)).await
    }

    fn provider(&self, client: &str) -> Provider {
        Provider::new(self.fake_url, client, "fake", self.limits.provider_call_seconds).unwrap()
    }

    async fn auth(&self) -> u16 {
        let state = auth::Auth {
            db: self.w.auth.clone(),
            provider: self.provider("yournotes"),
            origin: ORIGIN.into(),
            session_days: self.limits.session_days,
            signin_seconds: self.limits.signin_seconds,
        };
        self.serve(auth::router(Arc::new(state)), Some(ORIGIN), self.limits.json_body_bytes()).await
    }

    async fn admin(&self) -> u16 {
        let directory = Directory {
            provider: self.provider("yournotes-admin"),
            graph: format!("{}/graph", self.fake_url),
            tenant_domain: "example.onmicrosoft.com".into(),
        };
        let state = admin::Admin {
            db: self.w.admin.clone(),
            email_chars: self.limits.email_chars,
            password_chars: self.limits.temporary_password_chars,
            directory,
        };
        self.serve(admin::router(Arc::new(state)), Some(ORIGIN), self.limits.json_body_bytes()).await
    }

    /// The management port a browser reaches, and the internal one only the api and worker call.
    async fn gateway(&self) -> (u16, u16) {
        let keys = format!("1:{}", base64_32());
        let vault = Vault::parse(&keys).unwrap();
        let gate = Arc::new(gateway::Gateway::new(self.w.gateway.clone(), vault, self.limits).unwrap());
        let management = self.serve(gateway::management(gate.clone()), Some(ORIGIN), self.limits.json_body_bytes());
        let internal = self.limits.internal_body_mb * 1024 * 1024;
        (management.await, self.serve(gateway::internal(gate), None, internal).await)
    }

    async fn api(&self, files: &(Blobs, Queue), embedder: &Embedder, gateway_port: u16) -> u16 {
        let state = api::Api {
            limits: self.limits.clone(),
            db: self.w.api.clone(),
            blobs: files.0.clone(),
            queue: files.1.clone(),
            embedder: embedder.clone(),
            gateway_url: format!("http://127.0.0.1:{gateway_port}"),
            http: reqwest::Client::new(),
        };
        self.serve(api::router(Arc::new(state)), Some(ORIGIN), self.limits.json_body_bytes()).await
    }

    /// The ports of the auth, admin, api and gateway services, and the gateway's internal one.
    async fn start(&self, files: &(Blobs, Queue), embedder: &Embedder) -> ([u16; 4], u16) {
        let (gateway, internal) = self.gateway().await;
        ([self.auth().await, self.admin().await, self.api(files, embedder, internal).await, gateway], internal)
    }
}

async fn stack() -> Stack {
    stack_with(Limits::defaults().unwrap()).await
}

async fn stack_with(limits: Limits) -> Stack {
    let w = world().await;
    let fake = fake_provider().await;
    let fake_url = format!("http://127.0.0.1:{}", fake.port);
    let files = storage().await;
    let embedder = Embedder::new(&format!("{fake_url}/v1"), None, "fake-embedding");
    let (ports, internal) = Parts { w: &w, limits: &limits, fake_url: &fake_url }.start(&files, &embedder).await;
    let (parser_child, parser) = parser_process(&[]).await;
    let mut worker = a_worker(&w, &limits, files.clone(), embedder, parser);
    worker.gateway_url = format!("http://127.0.0.1:{internal}");
    Stack { w, limits, _fake: fake, _parser: parser_child, fake_url, ports, worker, blobs: files.0, queue: files.1 }
}

fn base64_32() -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode([7u8; 32])
}

/// A browser: it keeps cookies and sends each call to the service the proxy would send it to.
struct Person {
    http: reqwest::Client,
    cookies: std::sync::Mutex<BTreeMap<String, String>>,
    ports: [u16; 4],
}

struct Reply {
    status: u16,
    headers: reqwest::header::HeaderMap,
    body: Vec<u8>,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

impl Person {
    fn new(s: &Stack) -> Self {
        Self::at(s.ports)
    }

    fn at(ports: [u16; 4]) -> Self {
        let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
        Self { http, cookies: Default::default(), ports }
    }

    fn port(&self, path: &str) -> u16 {
        let [auth, admin, api, gateway] = self.ports;
        if path.starts_with("/api/auth/") {
            auth
        } else if path.starts_with("/api/admin/") {
            admin
        } else if path.starts_with("/api/endpoints") {
            gateway
        } else {
            api
        }
    }

    fn cookie_header(&self) -> Option<String> {
        let jar = self.cookies.lock().unwrap();
        (!jar.is_empty()).then(|| jar.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; "))
    }

    fn remember_cookies(&self, response: &reqwest::Response) {
        for value in response.headers().get_all("set-cookie") {
            let first = value.to_str().unwrap().split(';').next().unwrap();
            let (name, value) = first.split_once('=').unwrap();
            let mut jar = self.cookies.lock().unwrap();
            if value.is_empty() {
                jar.remove(name);
            } else {
                jar.insert(name.into(), value.into());
            }
        }
    }

    /// `body` is the bytes and their content type.
    async fn send(&self, method: &str, path: &str, body: Option<(Vec<u8>, &str)>, origin: Option<&str>) -> Reply {
        let url = format!("http://127.0.0.1:{}{path}", self.port(path));
        let mut request = self.http.request(method.parse().unwrap(), url);
        if method != "GET" {
            request = request.header("origin", origin.unwrap_or(ORIGIN));
        }
        if let Some(cookie) = self.cookie_header() {
            request = request.header("cookie", cookie);
        }
        if let Some((bytes, type_)) = body {
            request = request.header("content-type", type_).body(bytes);
        }
        let response = request.send().await.unwrap();
        self.remember_cookies(&response);
        let (status, headers) = (response.status().as_u16(), response.headers().clone());
        Reply { status, headers, body: response.bytes().await.unwrap().to_vec() }
    }

    async fn call(&self, method: &str, path: &str, body: Option<Value>) -> Reply {
        let body = body.map(|b| (serde_json::to_vec(&b).unwrap(), "application/json"));
        self.send(method, path, body, None).await
    }

    /// A call that must answer `expect`.
    async fn ok(&self, method: &str, path: &str, body: Option<Value>, expect: u16) -> Value {
        let reply = self.call(method, path, body).await;
        assert_eq!(reply.status, expect, "{method} {path}: {}", String::from_utf8_lossy(&reply.body));
        reply.json()
    }

    async fn sign_in(&self, email: &str) -> u16 {
        let login = self.call("GET", "/api/auth/login", None).await;
        assert_eq!(login.status, 303);
        let there = login.headers["location"].to_str().unwrap().to_owned();
        let mut url = url::Url::parse(&there).unwrap();
        url.query_pairs_mut().append_pair("email", email);
        let back = self.http.get(url).send().await.unwrap();
        if back.status().as_u16() != 303 {
            return back.status().as_u16(); // the test provider refuses a disabled account
        }
        let back = url::Url::parse(back.headers()["location"].to_str().unwrap()).unwrap();
        let callback = format!("{}?{}", back.path(), back.query().unwrap());
        self.call("GET", &callback, None).await.status
    }

    /// Whether the test provider itself, not this service, turns the address away.
    async fn refused_by_provider(&self, email: &str) -> bool {
        let login = self.call("GET", "/api/auth/login", None).await;
        let mut url = url::Url::parse(login.headers["location"].to_str().unwrap()).unwrap();
        url.query_pairs_mut().append_pair("email", email);
        self.http.get(url).send().await.unwrap().status().as_u16() == 403
    }

    async fn upload(&self, notebook: &str, name: &str, data: &[u8]) -> Reply {
        let path = format!("/api/notebooks/{notebook}/sources?filename={name}");
        self.send("POST", &path, Some((data.to_vec(), "application/pdf")), None).await
    }

    /// The last event of an answer: its name and what it carried.
    async fn ask(&self, conversation: &str, question: &str) -> (String, Value) {
        let path = format!("/api/conversations/{conversation}/messages");
        let reply = self.call("POST", &path, Some(json!({"question": question}))).await;
        if reply.status != 200 {
            return ("error".into(), reply.json());
        }
        let text = String::from_utf8(reply.body).unwrap();
        let last = text.split("\n\n").filter(|b| b.contains("event:")).last().unwrap();
        let name = last.lines().find_map(|l| l.strip_prefix("event:")).unwrap().trim().to_owned();
        let data = last.lines().find_map(|l| l.strip_prefix("data:")).unwrap().trim();
        (name, serde_json::from_str(data).unwrap())
    }
}

fn lecture() -> Vec<u8> {
    pdf(&[
        &["Cell division", "Mitosis produces two genetically identical daughter cells."],
        &["Respiration", "The mitochondrion is the main site of aerobic respiration."],
    ])
}

/// Runs every waiting job.
async fn process(s: &Stack) {
    let stop = web::Shutdown::listen().unwrap();
    while s.worker.run_one(&stop).await.unwrap() {}
}

fn id(value: &Value) -> String {
    value["id"].as_str().unwrap().to_owned()
}

/// An admin and a student, signed in, with the shared model set.
struct Cast {
    admin: Person,
    student: Person,
    email: String,
    student_id: String,
    model: Value,
}

async fn cast(s: &Stack) -> Cast {
    // The shared model sits on a private address, so an operator has to allow it first.
    let port: u16 = s.fake_url.rsplit(':').next().unwrap().parse().unwrap();
    yournotes::setup::grant(&s.w.owner, "shared", "127.0.0.1", port).await.unwrap();
    let admin = Person::new(s);
    assert_eq!(admin.sign_in("admin@example.com").await, 303);
    let model =
        json!({"name": "Shared", "base_url": format!("{}/v1", s.fake_url), "model": "fake", "context_size": 16000});
    admin.ok("PUT", "/api/endpoints/shared", Some(model.clone()), 200).await;
    let email = "student@example.com".to_owned();
    let added = admin.ok("POST", "/api/admin/accounts", Some(json!({"email": email})), 201).await;
    let student = Person::new(s);
    assert_eq!(student.sign_in(&email).await, 303);
    Cast { admin, student, email, student_id: id(&added), model }
}

#[tokio::test]
async fn the_doors_are_shut_to_strangers_and_to_other_origins() {
    let s = stack().await;
    let c = cast(&s).await;
    let guest = Person::new(&s);
    guest.ok("GET", "/api/notebooks", None, 401).await;
    assert_eq!(guest.call("POST", "/api/notebooks", Some(json!({"name": "x"}))).await.status, 401);
    let me = c.admin.ok("GET", "/api/auth/me", None, 200).await;
    assert!(me["is_admin"].as_bool().unwrap());
    let evil = c.admin.send(
        "POST",
        "/api/notebooks",
        Some((b"{}".to_vec(), "application/json")),
        Some("https://evil.example"),
    );
    assert_eq!(evil.await.status, 403);
    assert!(
        c.admin.send("POST", "/api/notebooks", Some((vec![b'x'; 100_000], "application/json")), None).await.status
            >= 400
    );
    c.student.ok("GET", "/api/admin/accounts", None, 403).await;
    c.student.ok("PUT", "/api/endpoints/shared", Some(c.model.clone()), 403).await;
    let seen = c.student.ok("GET", "/api/endpoints", None, 200).await;
    assert_eq!(seen["shared"], json!({"name": "Shared", "model": "fake"}), "a student does not see where it is");
    let mine = json!({"name": "mine", "base_url": c.model["base_url"], "model": "fake", "context_size": 16000});
    c.student.ok("POST", "/api/endpoints", Some(mine), 403).await;
    assert_eq!(c.student.ok("GET", "/api/settings", None, 200).await["deletion_days"], 30);
    let settings = c.student.ok("GET", "/api/settings", None, 200).await;
    assert_eq!(settings["default_model"]["base_url"], "https://openrouter.ai/api/v1");
    assert_eq!(settings["default_model"]["model"], "z-ai/glm-5.3:free");
    assert_eq!(c.student.call("POST", "/api/auth/logout", None).await.status, 204);
    c.student.ok("GET", "/api/notebooks", None, 401).await;
}

#[tokio::test]
async fn a_file_is_read_and_a_question_answered_from_it() {
    let s = stack().await;
    let c = cast(&s).await;
    let student = &c.student;
    let notebook = id(&student.ok("POST", "/api/notebooks", Some(json!({"name": "Biology"})), 201).await);
    assert_eq!(student.upload(&notebook, "notes.bin", b"plain text").await.status, 422, "not a kind that is read");
    let file = student.upload(&notebook, "lecture.pdf", &lecture()).await;
    assert_eq!(file.status, 202, "{}", String::from_utf8_lossy(&file.body));
    let file = id(&file.json());
    assert_eq!(student.upload(&notebook, "again.pdf", &lecture()).await.status, 409, "the same file twice");
    let bad = id(&student.upload(&notebook, "broken.pdf", b"%PDF-1.4\nnothing else").await.json());
    process(&s).await;
    let done = student.ok("GET", &format!("/api/sources/{file}"), None, 200).await;
    assert_eq!((&done["status"], &done["pages"]), (&json!("ready"), &json!(2)), "{done}");
    assert!(done["progress"]["chunks_embedded"].as_u64().unwrap() > 0);
    assert_eq!(student.ok("GET", &format!("/api/sources/{bad}"), None, 200).await["status"], "failed");
    let original = student.call("GET", &format!("/api/sources/{file}/original"), None).await;
    assert_eq!((original.status, original.body), (200, lecture()));
    let listed = student.ok("GET", &format!("/api/notebooks/{notebook}/sources"), None, 200).await;
    assert_eq!(listed.as_array().unwrap().len(), 2);
    let renamed = json!({"title": "Lecture 1", "label": "week 1"});
    student.ok("PATCH", &format!("/api/sources/{file}"), Some(renamed), 200).await;
    student.ok("PATCH", &format!("/api/notebooks/{notebook}"), Some(json!({"name": "Biology 101"})), 200).await;
    assert_eq!(student.ok("GET", "/api/notebooks", None, 200).await.as_array().unwrap().len(), 1);
    student.ok("GET", &format!("/api/notebooks/{notebook}"), None, 200).await;

    let conversation = id(&student.ok("POST", &format!("/api/notebooks/{notebook}/conversations"), None, 201).await);
    let (kind, result) = student.ask(&conversation, "Where does aerobic respiration happen?").await;
    assert_eq!(kind, "result", "{result}");
    let answer = &result["messages"][1];
    assert_eq!(answer["outcome"], "answered", "{answer}");
    assert_eq!(answer["citations"][0]["location"], json!({"page": 2}));
    assert!(answer["claims"][0]["text"].as_str().unwrap().contains("mitochondrion"));
    let (kind, result) = student.ask(&conversation, "Who won the 1998 football championship?").await;
    assert_eq!((kind.as_str(), &result["messages"][1]["outcome"]), ("result", &json!("not_in_material")));
    // Nothing keeps a question from the model: it read the passages and said they do not answer it.
    assert_eq!(result["messages"][1]["refusal"], "model_declined");
    let history = student.ok("GET", &format!("/api/conversations/{conversation}/messages"), None, 200).await;
    assert_eq!(history.as_array().unwrap().len(), 4);
    student.ok("GET", &format!("/api/conversations/{conversation}"), None, 200).await;
    student.ok("PATCH", &format!("/api/conversations/{conversation}"), Some(json!({"title": "Cells"})), 200).await;
    let all = student.ok("GET", &format!("/api/notebooks/{notebook}/conversations"), None, 200).await;
    assert_eq!(all.as_array().unwrap().len(), 1);
    let (kind, result) = student.ask(&conversation, &"x".repeat(s.limits.max_question_chars + 1)).await;
    assert_eq!((kind.as_str(), &result["code"]), ("error", &json!("invalid")));

    // Deleting a file keeps the citation's name and page.
    student.ok("DELETE", &format!("/api/sources/{file}"), None, 204).await;
    let history = student.ok("GET", &format!("/api/conversations/{conversation}/messages"), None, 200).await;
    let old = &history[1]["citations"][0];
    assert_eq!((&old["file"], &old["title"]), (&Value::Null, &json!("Lecture 1")));
    student.ok("DELETE", &format!("/api/conversations/{conversation}"), None, 204).await;
    yournotes::services::maintenance::run(&s.w.worker, &s.blobs, &s.queue).await.unwrap();
    student.ok("DELETE", &format!("/api/notebooks/{notebook}"), None, 204).await;
}

async fn ask_for_citation(student: &Person, conversation: &str, question: &str) -> Value {
    let (kind, result) = student.ask(conversation, question).await;
    assert_eq!((kind.as_str(), &result["messages"][1]["outcome"]), ("result", &json!("answered")), "{result}");
    result["messages"][1]["citations"][0].clone()
}

#[tokio::test]
async fn a_note_is_cited_edited_and_its_old_version_still_opens() {
    let s = stack().await;
    let c = cast(&s).await;
    let student = &c.student;
    let notebook = id(&student.ok("POST", "/api/notebooks", Some(json!({"name": "Biology"})), 201).await);
    let notes = format!("/api/notebooks/{notebook}/notes");
    let first = "# Cells\n\nThe mitochondrion is the main site of aerobic respiration.\n";
    let note = student.ok("POST", &notes, Some(json!({"title": "Week 1", "body": first})), 201).await;
    assert_eq!((&note["status"], &note["body"]), (&json!("processing"), &json!(first)), "{note}");
    let (path, old) = (format!("/api/notes/{}", id(&note)), note["version"].as_str().unwrap().to_owned());
    process(&s).await;
    assert_eq!(student.ok("GET", &path, None, 200).await["status"], "ready");
    let listed = student.ok("GET", &notes, None, 200).await;
    assert_eq!((&listed[0]["title"], listed[0].get("body")), (&json!("Week 1"), None), "{listed}");

    let conversation = id(&student.ok("POST", &format!("/api/notebooks/{notebook}/conversations"), None, 201).await);
    let cited = ask_for_citation(student, &conversation, "Where does aerobic respiration happen?").await;
    assert_eq!(cited["note"], json!({"id": note["id"], "version": old}), "{cited}");
    assert_eq!((&cited["title"], &cited["file"]), (&json!("Week 1"), &Value::Null));
    assert_eq!(cited["location"], json!({"heading": "Cells", "paragraph": 1}));
    let shown = format!("{path}/versions/{old}");
    assert_eq!(student.ok("GET", &shown, None, 200).await["newer"], false);

    // The same text makes no version; new text does, and only it is searched.
    let same = student.ok("PATCH", &path, Some(json!({"title": "Cells", "body": first})), 200).await;
    assert_eq!((&same["version"], &same["status"]), (&json!(old), &json!("ready")));
    let second = "# Cells\n\nThe chloroplast is where photosynthesis takes place.\n";
    let edited = student.ok("PATCH", &path, Some(json!({"title": "Cells", "body": second})), 200).await;
    assert_ne!(edited["version"], json!(old));
    assert_eq!(edited["status"], "processing");
    process(&s).await;
    let again = ask_for_citation(student, &conversation, "Where does photosynthesis take place?").await;
    assert_eq!(again["note"]["version"], edited["version"]);

    let version = student.ok("GET", &shown, None, 200).await;
    assert_eq!((&version["newer"], &version["title"]), (&json!(true), &json!("Cells")));
    let unit = json!({"location": {"heading": "Cells", "paragraph": 1}, "text": first});
    assert_eq!(version["units"], json!([unit]));
    assert!(version["created"].as_str().unwrap().contains('T'));
    student.ok("GET", &format!("{path}/versions/{}", uuid::Uuid::new_v4()), None, 404).await;

    student.ok("DELETE", &path, None, 204).await;
    student.ok("GET", &path, None, 404).await;
    student.ok("GET", &shown, None, 404).await;
    let history = student.ok("GET", &format!("/api/conversations/{conversation}/messages"), None, 200).await;
    let gone = &history[1]["citations"][0];
    assert_eq!((&gone["note"], &gone["title"]), (&Value::Null, &json!("Week 1")));
}

#[tokio::test]
async fn a_note_has_limits_of_its_own_and_is_its_owners_alone() {
    let s = stack().await;
    let c = cast(&s).await;
    let notebook = id(&c.student.ok("POST", "/api/notebooks", Some(json!({"name": "Biology"})), 201).await);
    let notes = format!("/api/notebooks/{notebook}/notes");
    let written = |body: String| Some(json!({"title": "n", "body": body}));
    // More than other requests may hold.
    let long = "x".repeat(s.limits.max_note_chars);
    assert!(long.len() > s.limits.json_body_bytes());
    let note = c.student.ok("POST", &notes, written(long), 201).await;
    let path = format!("/api/notes/{}", id(&note));
    c.student.ok("PATCH", &path, written("x".repeat(s.limits.max_note_chars + 1)), 422).await;
    c.student.ok("PATCH", &path, written("x\0".into()), 422).await;
    c.student.ok("POST", &notes, written("x".repeat(s.limits.note_body_bytes())), 413).await;
    c.student.ok("PATCH", &path, Some(json!({"title": "n"})), 422).await;
    c.student.ok("POST", &notes, Some(json!({"title": " ", "body": ""})), 422).await;

    let other = Person::new(&s);
    c.admin.ok("POST", "/api/admin/accounts", Some(json!({"email": "other@example.com"})), 201).await;
    assert_eq!(other.sign_in("other@example.com").await, 303);
    let version = format!("{path}/versions/{}", note["version"].as_str().unwrap());
    for (method, path, body) in [
        ("GET", &notes, None),
        ("POST", &notes, written("mine".into())),
        ("GET", &path, None),
        ("PATCH", &path, written("mine".into())),
        ("DELETE", &path, None),
        ("GET", &version, None),
    ] {
        other.ok(method, path, body, 404).await;
    }
}

#[tokio::test]
async fn another_person_reaches_none_of_it() {
    let s = stack().await;
    let c = cast(&s).await;
    let notebook = id(&c.student.ok("POST", "/api/notebooks", Some(json!({"name": "Biology"})), 201).await);
    let file = id(&c.student.upload(&notebook, "lecture.pdf", &lecture()).await.json());
    let conversation = id(&c.student.ok("POST", &format!("/api/notebooks/{notebook}/conversations"), None, 201).await);
    let other = Person::new(&s);
    c.admin.ok("POST", "/api/admin/accounts", Some(json!({"email": "other@example.com"})), 201).await;
    assert_eq!(other.sign_in("other@example.com").await, 303);
    for path in [
        format!("/api/notebooks/{notebook}"),
        format!("/api/notebooks/{notebook}/sources"),
        format!("/api/sources/{file}"),
        format!("/api/sources/{file}/original"),
        format!("/api/conversations/{conversation}/messages"),
        format!("/api/conversations/{conversation}"),
        format!("/api/notebooks/{notebook}/conversations"),
    ] {
        other.ok("GET", &path, None, 404).await;
    }
    for (method, path, body) in [
        ("PATCH", format!("/api/notebooks/{notebook}"), Some(json!({"name": "x"}))),
        ("POST", format!("/api/notebooks/{notebook}/conversations"), None),
        ("PATCH", format!("/api/sources/{file}"), Some(json!({"title": "x"}))),
        ("PATCH", format!("/api/conversations/{conversation}"), Some(json!({"title": "x"}))),
        ("DELETE", format!("/api/conversations/{conversation}"), None),
        ("DELETE", format!("/api/sources/{file}"), None),
        ("DELETE", format!("/api/notebooks/{notebook}"), None),
    ] {
        other.ok(method, &path, body, 404).await;
    }
    assert_eq!(other.upload(&notebook, "x.pdf", &lecture()).await.status, 404);
    let (kind, result) = other.ask(&conversation, "What is mitosis?").await;
    assert_eq!((kind.as_str(), &result["code"]), ("error", &json!("not_found")));
}

#[tokio::test]
async fn a_student_uses_their_own_model_until_it_is_removed_or_the_shared_one_runs_out() {
    let s = stack().await;
    let c = cast(&s).await;
    let student = &c.student;
    let port: u16 = s.fake_url.rsplit(':').next().unwrap().parse().unwrap();
    let notebook = id(&student.ok("POST", "/api/notebooks", Some(json!({"name": "Biology"})), 201).await);
    student.upload(&notebook, "lecture.pdf", &lecture()).await;
    process(&s).await;
    let conversation = id(&student.ok("POST", &format!("/api/notebooks/{notebook}/conversations"), None, 201).await);

    yournotes::setup::grant(&s.w.owner, &c.email, "127.0.0.1", port).await.unwrap();
    let mut mine = c.model.clone();
    mine["name"] = json!("mine");
    mine["key"] = json!("sk-test-key");
    mine["model"] = json!("fake-locked");
    let own = student.ok("POST", "/api/endpoints", Some(mine), 201).await;
    let own_id = id(&own);
    assert!(own["has_key"].as_bool().unwrap() && !own.to_string().contains("sk-test-key"), "a key is never returned");
    let someone = Person::new(&s);
    c.admin.ok("POST", "/api/admin/accounts", Some(json!({"email": "other@example.com"})), 201).await;
    assert_eq!(someone.sign_in("other@example.com").await, 303);
    someone.ok("PATCH", &format!("/api/endpoints/{own_id}"), Some(c.model.clone()), 404).await;
    someone.ok("PUT", "/api/endpoints/choice", Some(json!({"choice": own_id})), 404).await;
    let edit = json!({"name": "renamed", "revision": 1, "base_url": c.model["base_url"], "model": "fake-locked", "context_size": 16000});
    let changed = student.ok("PATCH", &format!("/api/endpoints/{own_id}"), Some(edit), 200).await;
    assert!(changed["revision"] == 2 && changed["has_key"].as_bool().unwrap(), "an edit keeps the key: {changed}");
    let moved = json!({"name": "renamed", "revision": 2, "base_url": format!("{}/v1/x", s.fake_url), "model": "fake", "context_size": 16000});
    student.ok("PATCH", &format!("/api/endpoints/{own_id}"), Some(moved), 422).await;
    student.ok("PUT", "/api/endpoints/choice", Some(json!({"choice": own_id})), 204).await;
    let (kind, result) = student.ask(&conversation, "What is the mitochondrion?").await;
    assert_eq!((kind.as_str(), &result["messages"][1]["outcome"]), ("result", &json!("answered")), "{result}");
    student.ok("DELETE", &format!("/api/endpoints/{own_id}"), None, 204).await;
    let (kind, result) = student.ask(&conversation, "What is the mitochondrion?").await;
    assert!(kind == "error" && result["message"].as_str().unwrap().contains("Choose a model"), "{result}");

    student.ok("PUT", "/api/endpoints/choice", Some(json!({"choice": "shared"})), 204).await;
    let used = s.limits.shared_tokens_per_5h;
    sqlx::query("INSERT INTO shared_usage (account_id, tokens) SELECT id, $1 FROM account WHERE email = $2")
        .bind(used)
        .bind(&c.email)
        .execute(&s.w.owner)
        .await
        .unwrap();
    let (kind, result) = student.ask(&conversation, "What is the mitochondrion?").await;
    assert!(kind == "error" && result["code"] == "rate_limited" && !result["retry_at"].is_null(), "{result}");
}

#[tokio::test]
async fn an_admin_limits_disables_and_deletes_accounts() {
    let s = stack().await;
    let c = cast(&s).await;
    let rows = c.admin.ok("GET", "/api/admin/accounts", None, 200).await;
    assert!(rows.as_array().unwrap().iter().all(|r| r.as_object().unwrap().len() == 5), "{rows}");
    let notebook = id(&c.student.ok("POST", "/api/notebooks", Some(json!({"name": "Biology"})), 201).await);
    let path = format!("/api/admin/accounts/{}", c.student_id);
    c.admin.ok("PATCH", &path, Some(json!({"storage_limit": -1})), 422).await;
    c.admin.ok("PATCH", &path, Some(json!({"storage_limit": 0})), 200).await;
    c.admin.ok("PATCH", &path, Some(json!({"storage_limit": 10})), 200).await;
    let refused = c.student.upload(&notebook, "big.pdf", &lecture()).await;
    assert_eq!(refused.status, 409, "{}", String::from_utf8_lossy(&refused.body));
    c.admin.ok("PATCH", &path, Some(json!({"enabled": false})), 200).await;
    c.student.ok("GET", "/api/notebooks", None, 401).await;
    assert!(c.student.refused_by_provider(&c.email).await, "the directory account is disabled too");
    assert_eq!(c.student.sign_in(&c.email).await, 403, "a disabled account cannot sign in");
    c.admin.ok("PATCH", &path, Some(json!({"enabled": true})), 200).await;
    assert!(!c.student.refused_by_provider(&c.email).await, "and enabled again");
    assert_eq!(c.student.sign_in(&c.email).await, 303);
    c.admin.ok("DELETE", &path, None, 204).await;
    assert_eq!(c.student.sign_in(&c.email).await, 403, "a deleted account cannot sign in");
    let me = id(&c.admin.ok("GET", "/api/auth/me", None, 200).await);
    c.admin.ok("DELETE", &format!("/api/admin/accounts/{me}"), None, 409).await;
    let mine = format!("/api/admin/accounts/{me}");
    c.admin.ok("PATCH", &mine, Some(json!({"enabled": false})), 409).await;
    c.admin.ok("PATCH", &mine, Some(json!({"enabled": true})), 200).await;
    // Every change is on record, once.
    let actions: Vec<(String,)> =
        sqlx::query_as("SELECT action FROM audit ORDER BY at").fetch_all(&s.w.owner).await.unwrap();
    let actions: Vec<&str> = actions.iter().map(|a| a.0.as_str()).collect();
    assert_eq!(
        actions,
        ["add", "storage_limit", "storage_limit", "disable", "enable", "delete", "enable"],
        "{actions:?}"
    );
}

#[tokio::test]
async fn a_queued_message_is_hidden_while_it_is_handled_and_gone_once_deleted() {
    let (_, queue) = storage().await;
    assert!(queue.receive(30).await.unwrap().is_none(), "an empty queue has nothing to give");
    queue.send("hello").await.unwrap();
    let message = queue.receive(30).await.unwrap().expect("the message");
    assert!(queue.receive(30).await.unwrap().is_none(), "hidden from everyone else for now");
    queue.delete(&message).await.unwrap();
    queue.delete(&message).await.unwrap();
}

/// The download's media type and disposition.
async fn downloaded(student: &Person, file: &str) -> (String, String, Vec<u8>) {
    let reply = student.call("GET", &format!("/api/sources/{file}/original"), None).await;
    assert_eq!(reply.status, 200);
    let header = |name: &str| reply.headers[name].to_str().unwrap().to_owned();
    (header("content-type"), header("content-disposition"), reply.body.clone())
}

#[tokio::test]
async fn text_and_office_files_are_read_and_their_text_shown() {
    let s = stack().await;
    let c = cast(&s).await;
    let student = &c.student;
    let notebook = id(&student.ok("POST", "/api/notebooks", Some(json!({"name": "Biology"})), 201).await);
    let markdown = b"# Cells\n\nMitosis makes two cells.\n".as_slice();
    let word = include_bytes!("fixtures/cells.docx").as_slice();
    let mut files = vec![];
    for (name, data) in [("week1.md", markdown), ("cells.docx", word)] {
        let reply = student.upload(&notebook, name, data).await;
        assert_eq!(reply.status, 202, "{}", String::from_utf8_lossy(&reply.body));
        files.push(id(&reply.json()));
    }
    let too_long = vec![b'a'; s.limits.max_text_file_bytes() as usize + 1];
    assert_eq!(student.upload(&notebook, "long.txt", &too_long).await.status, 413);
    process(&s).await;
    let text = student.ok("GET", &format!("/api/sources/{}/text", files[0]), None, 200).await;
    let unit =
        json!({"location": {"heading": "Cells", "paragraph": 1}, "text": std::str::from_utf8(markdown).unwrap()});
    assert_eq!(text, json!({"title": "week1.md", "units": [unit]}));
    let text = student.ok("GET", &format!("/api/sources/{}/text", files[1]), None, 200).await;
    assert_eq!(text["units"].as_array().unwrap().len(), 3, "{text}");
    assert_eq!(text["units"][2]["location"], json!({"heading": "Respiration", "paragraph": 1}));
    let (kind, disposition, body) = downloaded(student, &files[0]).await;
    assert_eq!((kind.as_str(), body.as_slice()), ("text/markdown; charset=utf-8", markdown));
    assert!(disposition.starts_with("attachment;"), "{disposition}");
    let (kind, disposition, _) = downloaded(student, &files[1]).await;
    assert_eq!(kind, yournotes::media::DOCX);
    assert!(disposition.starts_with("attachment;"), "{disposition}");
    let other = Person::new(&s);
    c.admin.ok("POST", "/api/admin/accounts", Some(json!({"email": "other@example.com"})), 201).await;
    assert_eq!(other.sign_in("other@example.com").await, 303);
    other.ok("GET", &format!("/api/sources/{}/text", files[0]), None, 404).await;
}

#[tokio::test]
async fn an_answer_from_a_word_or_powerpoint_file_cites_the_heading_or_slide() {
    let s = stack().await;
    let c = cast(&s).await;
    let student = &c.student;
    let word = include_bytes!("fixtures/cells.docx").as_slice();
    let slides = include_bytes!("fixtures/cells.pptx").as_slice();
    for (name, data, location) in [
        ("cells.docx", word, json!({"heading": "Respiration", "paragraph": 1})),
        ("cells.pptx", slides, json!({"slide": 2})),
    ] {
        let notebook = id(&student.ok("POST", "/api/notebooks", Some(json!({"name": name})), 201).await);
        let file = id(&student.upload(&notebook, name, data).await.json());
        process(&s).await;
        let path = format!("/api/notebooks/{notebook}/conversations");
        let conversation = id(&student.ok("POST", &path, None, 201).await);
        let cited = ask_for_citation(student, &conversation, "Where does aerobic respiration happen?").await;
        assert_eq!((&cited["file"], &cited["location"]), (&json!(file), &location), "{name}");
    }
}

#[tokio::test]
async fn after_the_embedding_model_changes_a_file_is_embedded_again_and_answers() {
    let mut s = stack().await;
    let c = cast(&s).await;
    let notebook = id(&c.student.ok("POST", "/api/notebooks", Some(json!({"name": "Biology"})), 201).await);
    let file = id(&c.student.upload(&notebook, "lecture.pdf", &lecture()).await.json());
    process(&s).await;
    s.worker.embedder.model = "another-model".into();
    assert_eq!(yournotes::setup::reembed(&s.w.owner, "another-model").await.unwrap(), 1);
    let path = format!("/api/sources/{file}");
    assert_eq!(c.student.ok("GET", &path, None, 200).await["status"], "processing");
    process(&s).await;
    assert_eq!(c.student.ok("GET", &path, None, 200).await["status"], "ready");
    let models: Vec<(String,)> =
        sqlx::query_as("SELECT DISTINCT embedding_model FROM chunk").fetch_all(&s.w.owner).await.unwrap();
    assert_eq!(models, [("another-model".to_owned(),)]);
}

/// A claimed job: its lease and id.
async fn claimed(s: &Stack) -> (String, uuid::Uuid) {
    sqlx::query_as("SELECT lease, job_id FROM claim_job()").fetch_one(&s.w.worker).await.unwrap()
}

#[tokio::test]
async fn a_job_calls_the_model_it_was_queued_with_using_only_its_lease() {
    let s = stack().await;
    let c = cast(&s).await;
    let notebook = id(&c.student.ok("POST", "/api/notebooks", Some(json!({"name": "Biology"})), 201).await);
    c.student.upload(&notebook, "lecture.pdf", &lecture()).await;
    let (lease, job) = claimed(&s).await;
    let ask = || ChatRequest::new("Say OK.", "{}".into(), 20, None);
    let model = s.worker.model(&lease);
    let info = model.info().await.unwrap();
    assert_eq!((info.context_size, info.vision), (16000, false));
    assert!(model.chat(ask()).await.unwrap().content.contains("OK"));
    // The call is counted against the student, as their own questions are.
    let spent: (i64,) =
        sqlx::query_as("SELECT sum(tokens)::bigint FROM shared_usage").fetch_one(&s.w.owner).await.unwrap();
    assert_eq!(spent.0, 100);
    sqlx::query("UPDATE shared_usage SET tokens = 2000000").execute(&s.w.owner).await.unwrap();
    assert_eq!(model.chat(ask()).await.err().unwrap().code, Code::RateLimited);

    // The model is the job's own, whatever is chosen afterwards; without it there is none.
    sqlx::query("UPDATE job SET endpoint_id = NULL WHERE id = $1").bind(job).execute(&s.w.owner).await.unwrap();
    assert_eq!(model.chat(ask()).await.err().unwrap().code, Code::Conflict);
    assert_eq!(s.worker.model("not-a-lease").info().await.err().unwrap().code, Code::Unauthenticated);
}

/// The place, among a question's options, of the line of the lecture it is about.
fn right_option(question: &Value) -> usize {
    let options = question["options"].as_array().unwrap();
    options.iter().position(|o| o.as_str().unwrap().ends_with('.')).unwrap()
}

async fn answered(person: &Person, attempt: &str, question: &Value, choice: usize) -> Value {
    let body = json!({"question": question["id"], "choice": choice});
    person.ok("POST", &format!("/api/attempts/{attempt}/answers"), Some(body), 200).await
}

fn asked(files: &[&str], notes: &[&str], count: u32) -> Option<Value> {
    Some(json!({"count": count, "files": files, "notes": notes}))
}

#[tokio::test]
async fn a_quiz_is_made_from_the_chosen_material_and_keeps_every_attempt() {
    let s = stack().await;
    let c = cast(&s).await;
    let student = &c.student;
    let notebook = id(&student.ok("POST", "/api/notebooks", Some(json!({"name": "Biology"})), 201).await);
    let file = id(&student.upload(&notebook, "lecture.pdf", &lecture()).await.json());
    let note = json!({"title": "Plants", "body": "Guard cells open and close the stomata."});
    let note = id(&student.ok("POST", &format!("/api/notebooks/{notebook}/notes"), Some(note), 201).await);
    let quizzes = format!("/api/notebooks/{notebook}/quizzes");
    student.ok("POST", &quizzes, asked(&[&file], &[], 5), 422).await;
    process(&s).await;
    student.ok("POST", &quizzes, asked(&[&file], &[], 0), 422).await;
    student.ok("POST", &quizzes, asked(&[&file], &[], 21), 422).await;
    student.ok("POST", &quizzes, asked(&[], &[], 2), 422).await;
    let made = student.ok("POST", &quizzes, asked(&[&file], &[&note], 5), 202).await;
    assert_eq!(
        (&made["status"], &made["requested"], &made["title"]),
        (&json!("processing"), &json!(5), &json!("lecture.pdf, Plants"))
    );
    let quiz = id(&made);
    let attempts = format!("/api/quizzes/{quiz}/attempts");
    student.ok("POST", &attempts, None, 409).await;
    process(&s).await;

    // The lecture has two sentences and the note one: fewer than asked for, and none made up.
    let detail = student.ok("GET", &format!("/api/quizzes/{quiz}"), None, 200).await;
    assert_eq!((&detail["status"], &detail["questions"]), (&json!("ready"), &json!(3)), "{detail}");
    let first = student.ok("POST", &attempts, None, 201).await;
    let attempt = id(&first);
    let questions = first["questions"].as_array().unwrap();
    assert!(questions.iter().all(|q| q["answer"].is_null() && q["mark"].is_null() && q.get("correct").is_none()));
    assert!(!first.to_string().contains("\"location\""), "no sources before answering: {first}");

    let right = right_option(&questions[0]);
    let got = answered(student, &attempt, &questions[0], right).await;
    assert_eq!((&got["answer"]["choice"], &got["answer"]["correct"]), (&json!(right), &json!(right)));
    let cited = &got["answer"]["citations"][0];
    assert!(cited["file"] == json!(file) || cited["note"]["id"] == json!(note), "{cited}");
    let path = format!("/api/attempts/{attempt}/answers");
    let again = json!({"question": questions[0]["id"], "choice": right});
    student.ok("POST", &path, Some(again), 409).await;
    student.ok("POST", &path, Some(json!({"question": questions[1]["id"], "choice": 4})), 422).await;
    student.ok("POST", &path, Some(json!({"question": questions[1]["id"], "choice": -1})), 422).await;
    student.ok("POST", &path, Some(json!({"question": quiz, "choice": 0})), 404).await;
    let wrong = (right_option(&questions[1]) + 1) % 4;
    answered(student, &attempt, &questions[1], wrong).await;
    let seen = student.ok("GET", &format!("/api/attempts/{attempt}"), None, 200).await;
    assert!(seen["questions"][0]["answer"].is_object() && seen["questions"][2]["answer"].is_null(), "{seen}");

    let second = id(&student.ok("POST", &attempts, None, 201).await);
    let detail = student.ok("GET", &format!("/api/quizzes/{quiz}"), None, 200).await;
    let score = |n: usize| {
        (&detail["attempts"][n]["id"], &detail["attempts"][n]["answered"], &detail["attempts"][n]["correct"])
    };
    assert_eq!(score(0), (&json!(second), &json!(0), &json!(0)));
    assert_eq!(score(1), (&json!(attempt), &json!(2), &json!(1)));

    // Another student reaches none of it.
    let other = Person::new(&s);
    c.admin.ok("POST", "/api/admin/accounts", Some(json!({"email": "other@example.com"})), 201).await;
    assert_eq!(other.sign_in("other@example.com").await, 303);
    for (method, path, body) in [
        ("GET", quizzes.clone(), None),
        ("POST", quizzes.clone(), asked(&[&file], &[], 2)),
        ("GET", format!("/api/quizzes/{quiz}"), None),
        ("DELETE", format!("/api/quizzes/{quiz}"), None),
        ("POST", attempts.clone(), None),
        ("GET", format!("/api/attempts/{attempt}"), None),
        ("POST", path.clone(), Some(json!({"question": questions[2]["id"], "choice": 0}))),
    ] {
        other.ok(method, &path, body, 404).await;
    }

    // The note changes and the file goes: the questions stay, marked.
    let changed = json!({"title": "Plants", "body": "Guard cells swell with water."});
    student.ok("PATCH", &format!("/api/notes/{note}"), Some(changed), 200).await;
    process(&s).await;
    assert_eq!(student.call("DELETE", &format!("/api/sources/{file}"), None).await.status, 204);
    let seen = student.ok("GET", &format!("/api/attempts/{attempt}"), None, 200).await;
    let mut marks: Vec<&str> =
        seen["questions"].as_array().unwrap().iter().filter_map(|q| q["mark"].as_str()).collect();
    marks.sort_unstable();
    assert_eq!(marks, ["changed", "deleted", "deleted"], "{seen}");

    assert_eq!(student.call("DELETE", &format!("/api/quizzes/{quiz}"), None).await.status, 204);
    student.ok("GET", &format!("/api/attempts/{attempt}"), None, 404).await;
    assert_eq!(student.ok("GET", &quizzes, None, 200).await, json!([]));
}

#[tokio::test]
async fn a_quiz_that_cannot_be_made_says_why() {
    let s = stack().await;
    let c = cast(&s).await;
    let student = &c.student;
    let notebook = id(&student.ok("POST", "/api/notebooks", Some(json!({"name": "Biology"})), 201).await);
    let notes = format!("/api/notebooks/{notebook}/notes");
    let quizzes = format!("/api/notebooks/{notebook}/quizzes");
    let mut made = vec![];
    for body in ["# Empty heading only", "", "The nucleus holds the genes of the cell."] {
        let note = id(&student.ok("POST", &notes, Some(json!({"title": "n", "body": body})), 201).await);
        process(&s).await;
        made.push(id(&student.ok("POST", &quizzes, asked(&[], &[&note], 2), 202).await));
        // The model of the last one is gone before its job runs.
        if body.starts_with("The nucleus") {
            let gone = "UPDATE job SET endpoint_id = NULL WHERE quiz_id = $1::uuid";
            sqlx::query(gone).bind(made.last()).execute(&s.w.owner).await.unwrap();
        }
        process(&s).await;
    }
    let why = ["passed checking", "has text to ask about", "deleted"];
    for (quiz, why) in made.iter().zip(why) {
        let seen = student.ok("GET", &format!("/api/quizzes/{quiz}"), None, 200).await;
        assert_eq!(seen["status"], "failed", "{seen}");
        assert!(seen["error"].as_str().unwrap().contains(why), "{seen}");
    }

    // When the shared model's limit has run out, the job waits and the quiz is not failed.
    let note = json!({"title": "n", "body": "Ribosomes build the proteins."});
    let note = id(&student.ok("POST", &notes, Some(note), 201).await);
    process(&s).await;
    let waiting = id(&student.ok("POST", &quizzes, asked(&[], &[&note], 1), 202).await);
    let spent = "INSERT INTO shared_usage (account_id, tokens) SELECT id, 2000000 FROM account";
    sqlx::query(spent).execute(&s.w.owner).await.unwrap();
    process(&s).await;
    let seen = student.ok("GET", &format!("/api/quizzes/{waiting}"), None, 200).await;
    assert_eq!(seen["status"], "processing", "{seen}");
    let state = "SELECT state || ':' || waits || ':' || failures FROM job WHERE quiz_id = $1::uuid";
    let (state,): (String,) = sqlx::query_as(state).bind(&waiting).fetch_one(&s.w.owner).await.unwrap();
    assert_eq!(state, "queued:1:0");
    // Not before the limit frees up, and one quiz at a time.
    let held = "SELECT run_after > now() + interval '4 hours' FROM job WHERE quiz_id = $1::uuid";
    let (held,): (bool,) = sqlx::query_as(held).bind(&waiting).fetch_one(&s.w.owner).await.unwrap();
    assert!(held);
    let refused = student.ok("POST", &quizzes, asked(&[], &[&note], 1), 409).await;
    assert!(refused["message"].as_str().unwrap().contains("other quiz"), "{refused}");

    // Asked for too long ago, it is not made now.
    sqlx::query("UPDATE quiz SET created_at = now() - interval '1 day'").execute(&s.w.owner).await.unwrap();
    sqlx::query("UPDATE job SET run_after = now()").execute(&s.w.owner).await.unwrap();
    process(&s).await;
    let seen = student.ok("GET", &format!("/api/quizzes/{waiting}"), None, 200).await;
    assert!(seen["error"].as_str().unwrap().contains("too long"), "{seen}");
}

#[tokio::test]
async fn a_quiz_whose_calls_time_out_is_counted_and_finished_with_what_it_had() {
    let limits = Limits { job_model_call_seconds: 1, ..Limits::defaults().unwrap() };
    let s = stack_with(limits).await;
    let c = cast(&s).await;
    let student = &c.student;
    let notebook = id(&student.ok("POST", "/api/notebooks", Some(json!({"name": "Biology"})), 201).await);
    let notes = format!("/api/notebooks/{notebook}/notes");
    let quizzes = format!("/api/notebooks/{notebook}/quizzes");
    let mut chosen = vec![];
    for body in ["Ribosomes build the proteins.", "A slow-chat page about the nucleus."] {
        chosen.push(id(&student.ok("POST", &notes, Some(json!({"title": "n", "body": body})), 201).await));
        process(&s).await;
    }
    let job = "SELECT state || ':' || failures FROM job WHERE quiz_id = $1::uuid";
    // Alone it never finishes; after a part that did, it is finished with that part.
    let both: Vec<&str> = chosen.iter().map(String::as_str).collect();
    for (notes, status, questions) in [(vec![both[1]], "failed", 0), (both.clone(), "ready", 1)] {
        let quiz = id(&student.ok("POST", &quizzes, asked(&[], &notes, 2), 202).await);
        process(&s).await;
        let (state,): (String,) = sqlx::query_as(job).bind(&quiz).fetch_one(&s.w.owner).await.unwrap();
        assert_eq!(state, "queued:1", "a timed-out call is counted");
        let again = "UPDATE job SET failures = 4, run_after = now() WHERE quiz_id = $1::uuid";
        sqlx::query(again).bind(&quiz).execute(&s.w.owner).await.unwrap();
        process(&s).await;
        let seen = student.ok("GET", &format!("/api/quizzes/{quiz}"), None, 200).await;
        assert_eq!((&seen["status"], &seen["questions"]), (&json!(status), &json!(questions)), "{seen}");
    }
}

/// A stack with a quiz queued whose draft takes a while: its student, notebook and id.
async fn slow_quiz() -> (Stack, Person, String, String) {
    let s = stack().await;
    let c = cast(&s).await;
    let student = c.student;
    let notebook = id(&student.ok("POST", "/api/notebooks", Some(json!({"name": "Biology"})), 201).await);
    let note = json!({"title": "n", "body": "A slow-chat page about the nucleus."});
    let note = id(&student.ok("POST", &format!("/api/notebooks/{notebook}/notes"), Some(note), 201).await);
    process(&s).await;
    let quizzes = format!("/api/notebooks/{notebook}/quizzes");
    let quiz = id(&student.ok("POST", &quizzes, asked(&[], &[&note], 1), 202).await);
    (s, student, notebook, quiz)
}

#[tokio::test]
async fn a_quiz_being_made_does_not_hold_back_an_upload() {
    let (s, student, notebook, quiz) = slow_quiz().await;
    let uploaded = async {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        let file = id(&student.upload(&notebook, "lecture.pdf", &lecture()).await.json());
        loop {
            let seen = student.ok("GET", &format!("/api/sources/{file}"), None, 200).await;
            if seen["status"] == "ready" {
                return student.ok("GET", &format!("/api/quizzes/{quiz}"), None, 200).await;
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    };
    let working = s.worker.run_forever(false, web::Shutdown::listen().unwrap());
    let seen = tokio::select! {
        () = working => panic!("the worker stopped"),
        seen = uploaded => seen,
    };
    assert_eq!(seen["status"], "processing", "the file was ready first: {seen}");
}

#[tokio::test]
async fn a_draining_worker_leaves_nothing_queued_behind_a_quiz() {
    let (s, student, notebook, _) = slow_quiz().await;
    // Uploaded once the file loop has drained and left; the quiz loop takes its message.
    let uploaded = async {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        id(&student.upload(&notebook, "lecture.pdf", &lecture()).await.json())
    };
    let working = s.worker.run_forever(true, web::Shutdown::listen().unwrap());
    let (file, ()) = tokio::join!(uploaded, working);
    let seen = student.ok("GET", &format!("/api/sources/{file}"), None, 200).await;
    assert_eq!(seen["status"], "ready", "{seen}");
}
