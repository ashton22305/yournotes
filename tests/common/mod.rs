//! Shared by the database and service tests: a fresh database, migrated, with a pool for each role.
#![allow(dead_code, reason = "each test binary uses some of this")]

use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;
use yournotes::config::Limits;
use yournotes::{db, setup};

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

/// A fresh database per test.
pub async fn world() -> World {
    let base = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let server = db::pool(&base, 1).unwrap();
    let name = format!("t{}", Uuid::new_v4().simple());
    // Roles are shared by the whole server, so migrations run one at a time.
    static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _one = LOCK.lock().await;
    sqlx::query(AssertSqlSafe(format!("CREATE DATABASE {name}"))).execute(&server).await.unwrap();
    let url = |user: &str, password: &str| {
        let mut u = url::Url::parse(&base).unwrap();
        u.set_username(user).unwrap();
        u.set_password(Some(password)).unwrap();
        u.set_path(&name);
        db::pool(u.as_str(), 4).unwrap()
    };
    let owner = url("postgres", "test");
    let passwords: Vec<_> = setup::ROLES.iter().map(|r| (*r, "pw".to_owned())).collect();
    setup::migrate(&owner, &Limits::defaults(), &passwords).await.unwrap();
    World {
        name: name.clone(),
        owner,
        auth: url("auth", "pw"),
        admin: url("admin", "pw"),
        api: url("api", "pw"),
        worker: url("worker", "pw"),
        gateway: url("gateway", "pw"),
    }
}
