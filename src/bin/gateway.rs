use std::sync::Arc;
use yournotes::config::{Limits, env, env_or};
use yournotes::services::gateway::{Gateway, internal, management};
use yournotes::{db, vault::Vault, web};

type Failure = Box<dyn std::error::Error>;

fn state(limits: &Limits) -> Result<Arc<Gateway>, Failure> {
    let pool = db::pool(&env("DATABASE_URL")?, limits.db_connections_gateway, limits.db_acquire_seconds)?;
    Ok(Arc::new(Gateway::new(pool, Vault::parse(&env("GATEWAY_KEYS")?)?, limits)?))
}

#[tokio::main]
async fn main() -> Result<(), Failure> {
    yournotes::log::init("gateway");
    let limits = Limits::load()?;
    let origin = env("PUBLIC_ORIGIN")?;
    let state = state(&limits)?;
    let outer = web::service(management(state.clone()), Some(&origin), limits.json_body_bytes(), &limits);
    // Only the api and worker call this, and what they send is cut to the model's context.
    let inner = web::service(internal(state), None, limits.internal_body_mb * 1024 * 1024, &limits);
    // Two listeners: only the first is reachable through the proxy.
    let (listen, internal_listen) = (env_or("LISTEN", "0.0.0.0:8080")?, env_or("INTERNAL_LISTEN", "0.0.0.0:8081")?);
    tokio::try_join!(web::serve(&listen, outer), web::serve(&internal_listen, inner))?;
    Ok(())
}
