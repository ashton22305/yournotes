//! `migrate` prepares the database and file store, and in development, where it is given the
//! gateway's keys, sets the shared model. `migrate grant <email|shared> <host> <port>`
//! allows a private model address. `migrate reembed` embeds again what another embedding model did.

use yn_core::config::{Limits, env};
use yn_core::storage::{BlobStore, JobQueue};
use yn_core::vault::Vault;
use yn_core::{db, storage};
use yn_setup::setup;

type Failure = Box<dyn std::error::Error>;

fn passwords() -> Result<Vec<(&'static str, String)>, Failure> {
    let password = |role: &&'static str| env(&format!("{}_DB_PASSWORD", role.to_uppercase()));
    setup::ROLES.iter().map(|role| Ok((*role, password(role)?))).collect()
}

/// Only development gives `migrate` the gateway's keys.
async fn start_shared_model(pool: &sqlx::PgPool, limits: &Limits) -> Result<(), Failure> {
    let set = |name: &str| env(name).ok().filter(|value| !value.is_empty());
    let Some(keys) = set("GATEWAY_KEYS") else {
        return Ok(());
    };
    let start = setup::Start { test_url: set("TEST_MODEL_URL"), key: set("OPENROUTER_API_KEY") };
    Ok(setup::start_shared_model(pool, limits, &Vault::parse(&keys)?, &start).await?)
}

async fn prepare(pool: &sqlx::PgPool, limits: &Limits) -> Result<(), Failure> {
    setup::migrate(pool, limits, &passwords()?).await?;
    let (blobs, queue) = storage::from_env()?;
    blobs.create_container().await?;
    queue.create().await?;
    start_shared_model(pool, limits).await?;
    yn_core::log::info("migrated", serde_json::json!({}));
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Failure> {
    yn_core::log::init("migrate");
    let limits = Limits::load()?;
    let pool = db::pool(&env("DATABASE_URL")?, limits.db_connections_migrate, limits.db_acquire_seconds)?;
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => prepare(&pool, &limits).await?,
        ["grant", who, host, port] => setup::grant(&pool, who, host, port.parse()?).await?,
        ["reembed"] => {
            setup::reembed(&pool, &env("EMBEDDING_MODEL")?).await?;
        }
        _ => return Err("usage: migrate [grant <email|shared> <host> <port> | reembed]".into()),
    }
    Ok(())
}
