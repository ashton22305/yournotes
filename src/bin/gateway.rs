use std::sync::Arc;
use yournotes::services::gateway::{Gateway, internal, management};
use yournotes::{config, db, vault::Vault, web};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    yournotes::log::init("gateway");
    let origin = config::env("PUBLIC_ORIGIN");
    let limits = config::Limits::load();
    let body = limits.json_body_bytes();
    let inner_body = limits.internal_body_mb * 1024 * 1024;
    let state = Arc::new(Gateway::new(
        db::pool(&config::env("DATABASE_URL"), config::Limits::load().db_connections_gateway)?,
        Vault::parse(&config::env("GATEWAY_KEYS"))?,
        &limits,
    ));
    let listen = config::env_or("LISTEN", "0.0.0.0:8080");
    let inner = config::env_or("INTERNAL_LISTEN", "0.0.0.0:8081");
    // Two listeners: only the first is reachable through the proxy.
    tokio::try_join!(
        web::serve(&listen, web::service(management(state.clone()), Some(&origin), body)),
        // Only the api and worker call this, and what they send is cut to the model's context.
        web::serve(&inner, web::service(internal(state), None, inner_body)),
    )?;
    Ok(())
}
