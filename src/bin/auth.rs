use std::sync::Arc;
use yournotes::services::auth::{Auth, router};
use yournotes::{config, db, oidc::Provider, web};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    yournotes::log::init("auth");
    let origin = config::env("PUBLIC_ORIGIN");
    let limits = config::Limits::load();
    let state = Arc::new(Auth {
        db: db::pool(&config::env("DATABASE_URL"), config::Limits::load().db_connections_auth)?,
        provider: Provider::new(
            &config::env("OIDC_AUTHORITY"),
            &config::env("OIDC_CLIENT_ID"),
            &config::env("OIDC_CLIENT_SECRET"),
        ),
        origin: origin.clone(),
        session_days: limits.session_days,
        signin_seconds: limits.signin_seconds,
    });
    web::serve(
        &config::env_or("LISTEN", "0.0.0.0:8080"),
        web::service(router(state), Some(&origin), limits.json_body_bytes()),
    )
    .await?;
    Ok(())
}
