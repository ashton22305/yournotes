//! `migrate` prepares the database and file store. `migrate grant <email|shared> <host> <port>`
//! allows a private model address. `migrate reembed` embeds again what another embedding model did.

use yournotes::config::{Limits, env};
use yournotes::{db, setup, storage};

type Failure = Box<dyn std::error::Error>;

fn passwords() -> Result<Vec<(&'static str, String)>, Failure> {
    let password = |role: &&'static str| env(&format!("{}_DB_PASSWORD", role.to_uppercase()));
    setup::ROLES.iter().map(|role| Ok((*role, password(role)?))).collect()
}

async fn prepare(pool: &sqlx::PgPool, limits: &Limits) -> Result<(), Failure> {
    setup::migrate(pool, limits, &passwords()?).await?;
    let (blobs, queue) = storage::from_env()?;
    blobs.create_container().await?;
    queue.create().await?;
    yournotes::log::info("migrated", serde_json::json!({}));
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Failure> {
    yournotes::log::init("migrate");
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
