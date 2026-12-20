use std::sync::Arc;
use yournotes::config::{Limits, env, env_or};
use yournotes::oidc::{Directory, Provider};
use yournotes::services::admin::{Admin, router};
use yournotes::{db, web};

type Failure = Box<dyn std::error::Error>;

fn directory(limits: &Limits) -> Result<Directory, Failure> {
    let provider = Provider::new(
        &env("OIDC_AUTHORITY")?,
        &env("GRAPH_CLIENT_ID")?,
        &env("GRAPH_CLIENT_SECRET")?,
        limits.provider_call_seconds,
    )?;
    let graph = env_or("GRAPH_URL", "https://graph.microsoft.com/v1.0")?;
    Ok(Directory { provider, graph, tenant_domain: env("TENANT_DOMAIN")? })
}

fn state(limits: &Limits) -> Result<Arc<Admin>, Failure> {
    Ok(Arc::new(Admin {
        db: db::pool(&env("DATABASE_URL")?, limits.db_connections_admin, limits.db_acquire_seconds)?,
        email_chars: limits.email_chars,
        password_chars: limits.temporary_password_chars,
        directory: directory(limits)?,
    }))
}

#[tokio::main]
async fn main() -> Result<(), Failure> {
    yournotes::log::init("admin");
    let limits = Limits::load()?;
    let origin = env("PUBLIC_ORIGIN")?;
    let app = web::service(router(state(&limits)?), Some(&origin), limits.json_body_bytes(), &limits);
    web::serve(&env_or("LISTEN", "0.0.0.0:8080")?, app).await?;
    Ok(())
}
