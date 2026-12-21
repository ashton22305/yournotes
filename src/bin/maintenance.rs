//! Runs once and exits, or every MAINTENANCE_EVERY seconds.

use sqlx::PgPool;
use std::time::Duration;
use yn_core::config::{Limits, env, env_opt};
use yn_core::error::Error;
use yn_core::storage::{Blobs, Queue};
use yn_core::{db, storage, web};
use yn_worker::maintenance;

type Failure = Box<dyn std::error::Error>;

/// Waits between runs. False when told to stop.
async fn pause(seconds: u64, stop: &web::Shutdown) -> bool {
    tokio::select! {
        () = tokio::time::sleep(Duration::from_secs(seconds)) => true,
        () = stop.wait() => false,
    }
}

/// One run. None when told to stop during it: a run cut short is picked up by the next one.
async fn run_once(pool: &PgPool, blobs: &Blobs, queue: &Queue, stop: &web::Shutdown) -> Option<Result<(), Error>> {
    tokio::select! {
        r = maintenance::run(pool, blobs, queue) => Some(r),
        () = stop.wait() => None,
    }
}

#[tokio::main]
async fn main() -> Result<(), Failure> {
    yn_core::log::init("maintenance");
    let limits = Limits::load()?;
    let pool = db::pool(&env("DATABASE_URL")?, limits.db_connections_maintenance, limits.db_acquire_seconds)?;
    let (blobs, queue) = storage::from_env()?;
    let every: Option<u64> = env_opt("MAINTENANCE_EVERY")?.map(|v| v.parse()).transpose()?;
    let stop = web::Shutdown::listen()?;
    loop {
        let Some(result) = run_once(&pool, &blobs, &queue, &stop).await else {
            return Ok(());
        };
        let Some(seconds) = every else {
            return Ok(result?);
        };
        if let Err(e) = result {
            yn_core::log::error("maintenance_failed", serde_json::json!({"detail": e.detail}));
        }
        if !pause(seconds, &stop).await {
            return Ok(());
        }
    }
}
