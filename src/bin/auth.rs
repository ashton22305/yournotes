use std::sync::Arc;
use yournotes::services::auth::{Auth, router};
use yournotes::{config, db, oidc::Provider, web};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    yournotes::log::init("auth");
    let origin = config::env("PUBLIC_ORIGIN");
    let state = Arc::new(Auth {
        db: db::pool(&config::env("DATABASE_URL"), 8)?,
        provider: Provider::new(
            &config::env("OIDC_AUTHORITY"),
            &config::env("OIDC_CLIENT_ID"),
            &config::env("OIDC_CLIENT_SECRET"),
        ),
        origin: origin.clone(),
        session_days: config::Limits::load().session_days,
    });
    web::serve(&config::env_or("LISTEN", "0.0.0.0:8080"), web::service(router(state), Some(&origin))).await?;
    Ok(())
}
