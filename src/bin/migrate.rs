//! `migrate` prepares the database and file store. `migrate grant <email|shared> <host> <port>`
//! allows a private model address.

use yournotes::{config, db, setup, storage};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    yournotes::log::init("migrate");
    let pool = db::pool(&config::env("DATABASE_URL"), config::Limits::load().db_connections_migrate)?;
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => {
            let passwords: Vec<_> = setup::ROLES
                .iter()
                .map(|role| (*role, config::env(&format!("{}_DB_PASSWORD", role.to_uppercase()))))
                .collect();
            setup::migrate(&pool, &config::Limits::load(), &passwords).await?;
            let (blobs, queue) = storage::from_env()?;
            blobs.create_container().await?;
            queue.create().await?;
            yournotes::log::info("migrated", serde_json::json!({}));
        }
        ["grant", who, host, port] => setup::grant(&pool, who, host, port.parse()?).await?,
        _ => return Err("usage: migrate [grant <email|shared> <host> <port>]".into()),
    }
    Ok(())
}
