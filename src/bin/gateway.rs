use std::sync::Arc;
use yournotes::services::gateway::{Gateway, internal, management};
use yournotes::{config, db, vault::Vault, web};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    yournotes::log::init("gateway");
    let origin = config::env("PUBLIC_ORIGIN");
    let state = Arc::new(Gateway::new(
        db::pool(&config::env("DATABASE_URL"), 12)?,
        Vault::parse(&config::env("GATEWAY_KEYS"))?,
        &config::Limits::load(),
    ));
    let listen = config::env_or("LISTEN", "0.0.0.0:8080");
    let inner = config::env_or("INTERNAL_LISTEN", "0.0.0.0:8081");
    // Two listeners: only the first is reachable through the proxy.
    tokio::try_join!(
        web::serve(&listen, web::service(management(state.clone()), Some(&origin))),
        web::serve(&inner, web::service(internal(state), None)),
    )?;
    Ok(())
}
