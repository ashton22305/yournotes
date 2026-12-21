use std::sync::Arc;
use yn_accounts::auth::{Auth, router};
use yn_accounts::oidc::Provider;
use yn_core::config::{Limits, env, env_or};
use yn_core::{db, web};

type Failure = Box<dyn std::error::Error>;

fn state(limits: &Limits, origin: &str) -> Result<Arc<Auth>, Failure> {
    let provider = Provider::new(
        &env("OIDC_AUTHORITY")?,
        &env("OIDC_CLIENT_ID")?,
        &env("OIDC_CLIENT_SECRET")?,
        limits.provider_call_seconds,
    )?;
    Ok(Arc::new(Auth {
        db: db::pool(&env("DATABASE_URL")?, limits.db_connections_auth, limits.db_acquire_seconds)?,
        provider,
        origin: origin.to_owned(),
        session_days: limits.session_days,
        signin_seconds: limits.signin_seconds,
    }))
}

#[tokio::main]
async fn main() -> Result<(), Failure> {
    yn_core::log::init("auth");
    let limits = Limits::load()?;
    let origin = env("PUBLIC_ORIGIN")?;
    let app = web::service(router(state(&limits, &origin)?), Some(&origin), limits.json_body_bytes(), &limits);
    web::serve(&env_or("LISTEN", "0.0.0.0:8080")?, app).await?;
    Ok(())
}
