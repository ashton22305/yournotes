//! Runs once and exits, or every MAINTENANCE_EVERY seconds.

use std::time::Duration;
use yournotes::{config, db, services::maintenance, storage, web};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    yournotes::log::init("maintenance");
    let pool = db::pool(&config::env("DATABASE_URL"), config::Limits::load().db_connections_maintenance)?;
    let (blobs, queue) = storage::from_env()?;
    let every: Option<u64> = config::env_opt("MAINTENANCE_EVERY").map(|v| v.parse()).transpose()?;
    let stop = web::Shutdown::listen();
    loop {
        // A run cut short is picked up by the next one.
        let result = tokio::select! {
            r = maintenance::run(&pool, &blobs, &queue) => r,
            () = stop.wait() => return Ok(()),
        };
        let Some(seconds) = every else {
            result?;
            return Ok(());
        };
        if let Err(e) = result {
            yournotes::log::error("maintenance_failed", serde_json::json!({"detail": e.detail}));
        }
        tokio::select! {
            () = tokio::time::sleep(Duration::from_secs(seconds)) => {}
            () = stop.wait() => return Ok(()),
        }
    }
}
