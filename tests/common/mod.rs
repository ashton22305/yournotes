//! Shared by the database and service tests: a fresh database, migrated, with a pool for each role.
#![allow(dead_code, reason = "each test binary uses some of this")]

use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool};
use std::time::Duration;
use uuid::Uuid;
use yournotes::config::Limits;
use yournotes::{db, setup};

/// Long enough for a busy test machine.
const ACQUIRE_SECONDS: u64 = 30;

pub struct World {
    /// The database name, for a service that is given a connection string.
    pub name: String,
    pub owner: PgPool,
    pub auth: PgPool,
    pub admin: PgPool,
    pub api: PgPool,
    pub worker: PgPool,
    pub gateway: PgPool,
}

/// Roles are shared by the whole server, so migrations run one at a time until the guard is dropped:
/// within a test process by a mutex, and between processes (nextest runs one for each test) by a lock
/// in Postgres, which goes with its connection.
pub async fn migrating() -> (tokio::sync::MutexGuard<'static, ()>, PgConnection) {
    static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let one = ONE.lock().await;
    let base = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let mut held = PgConnection::connect(&base).await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(1)").execute(&mut held).await.unwrap();
    (one, held)
}

/// The connection string for one user of one database on the test server.
pub fn database_url(name: &str, user: &str, password: &str) -> String {
    let mut u = url::Url::parse(&std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL")).unwrap();
    u.set_username(user).unwrap();
    u.set_password(Some(password)).unwrap();
    u.set_path(name);
    u.into()
}

/// A new database with nothing in it, and its name.
pub async fn empty_database() -> String {
    let base = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let server = db::pool(&base, 1, ACQUIRE_SECONDS).unwrap();
    let name = format!("t{}", Uuid::new_v4().simple());
    sqlx::query(AssertSqlSafe(format!("CREATE DATABASE {name}"))).execute(&server).await.unwrap();
    name
}

/// A pool for one role on the test's own database.
pub fn pool_as(name: &str, user: &str, password: &str) -> PgPool {
    db::pool(&database_url(name, user, password), 4, ACQUIRE_SECONDS).unwrap()
}

/// Asks a program to stop, as Compose does, and waits for it. A program that is killed instead
/// writes no coverage.
pub async fn terminate(mut child: tokio::process::Child) -> std::process::ExitStatus {
    let pid = child.id().expect("the program is still running");
    let kill = tokio::process::Command::new("sh").arg("-c").arg(format!("kill -TERM {pid}")).status();
    assert!(kill.await.unwrap().success());
    tokio::time::timeout(Duration::from_secs(30), child.wait()).await.expect("the program did not stop").unwrap()
}

/// A fresh database per test.
pub async fn world() -> World {
    let _one = migrating().await;
    let name = empty_database().await;
    let url = |user: &str, password: &str| pool_as(&name, user, password);
    let owner = url("postgres", "test");
    let passwords: Vec<_> = setup::ROLES.iter().map(|r| (*r, "pw".to_owned())).collect();
    setup::migrate(&owner, &Limits::defaults().unwrap(), &passwords).await.unwrap();
    let (auth, admin, api) = (url("auth", "pw"), url("admin", "pw"), url("api", "pw"));
    World { name: name.clone(), owner, auth, admin, api, worker: url("worker", "pw"), gateway: url("gateway", "pw") }
}

/// The page objects of a text PDF, after the catalog, page tree and font: a stream and a page each.
fn page_objects(streams: &[String], objects: &mut Vec<Vec<u8>>) -> Vec<String> {
    let mut kids = vec![];
    for text in streams {
        objects.push(format!("<< /Length {} >>\nstream\n{text}\nendstream", text.len()).into_bytes());
        let content = objects.len();
        let page = "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >>";
        objects.push(format!("{page} /Contents {content} 0 R >>").into_bytes());
        kids.push(format!("{} 0 R", objects.len()));
    }
    kids
}

/// The objects as a file, with the table of where each starts.
fn assemble(objects: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = vec![];
    for (n, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend(format!("{} 0 obj\n", n + 1).as_bytes());
        out.extend(body);
        out.extend(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
    for offset in offsets {
        out.extend(format!("{offset:010} 00000 n \n").as_bytes());
    }
    let trailer = format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1);
    out.extend(trailer.as_bytes());
    out
}

/// What shows lines of text on a page.
pub fn text_stream(lines: &[&str]) -> String {
    let shown: String = lines.iter().map(|l| format!("({l}) Tj T* ")).collect();
    format!("BT /F1 12 Tf 72 720 Td 16 TL {shown}ET")
}

/// What draws an image over a square of the page this many points wide.
pub fn image_stream(points: u32) -> String {
    format!("q {points} 0 0 {points} 100 100 cm BI /W 1 /H 1 /CS /G /BPC 8 ID x EI Q")
}

/// A minimal text PDF, one list of lines per page.
pub fn pdf(pages: &[&[&str]]) -> Vec<u8> {
    let streams: Vec<String> = pages.iter().map(|lines| text_stream(lines)).collect();
    pdf_of(&streams)
}

/// A minimal PDF, one content stream per page.
pub fn pdf_of(streams: &[String]) -> Vec<u8> {
    let font = b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec();
    let mut objects: Vec<Vec<u8>> = vec![b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(), vec![], font];
    let kids = page_objects(streams, &mut objects);
    objects[1] = format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.join(" "), kids.len()).into_bytes();
    assemble(&objects)
}

/// The shipped configuration, with some lines changed.
pub fn config_with(settings: &[(&str, &str)]) -> String {
    let mut config = String::new();
    for line in include_str!("../../config/yournotes.toml").lines() {
        let changed = settings.iter().find(|(key, _)| line.starts_with(&format!("{key} = ")));
        config.push_str(&changed.map_or(line.to_owned(), |(key, value)| format!("{key} = {value}")));
        config.push('\n');
    }
    config
}

/// The parser service, as its own process: it reads each file in a child of itself. `settings` change
/// lines of the shipped configuration, such as `("max_pages", "2")`.
pub async fn parser_process(settings: &[(&str, &str)]) -> (tokio::process::Child, u16) {
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let file = std::env::temp_dir().join(format!("yn-{port}.toml"));
    std::fs::write(&file, config_with(settings)).unwrap();
    let child = tokio::process::Command::new(env!("CARGO_BIN_EXE_parser"))
        .env("LISTEN", format!("127.0.0.1:{port}"))
        .env("YN_CONFIG", &file)
        .envs(std::env::var("PDFIUM_DIR").map(|d| ("PDFIUM_DIR", d)))
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    for _ in 0..100 {
        if tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
            return (child, port);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the parser did not start");
}
