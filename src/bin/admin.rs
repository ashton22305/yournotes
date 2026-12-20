use std::sync::Arc;
use yournotes::oidc::{Directory, Provider};
use yournotes::services::admin::{Admin, router};
use yournotes::{config, db, web};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    yournotes::log::init("admin");
    let origin = config::env("PUBLIC_ORIGIN");
    let limits = config::Limits::load();
    let state = Arc::new(Admin {
        db: db::pool(&config::env("DATABASE_URL"), config::Limits::load().db_connections_admin)?,
        email_chars: limits.email_chars,
        password_chars: limits.temporary_password_chars,
        directory: Directory {
            provider: Provider::new(
                &config::env("OIDC_AUTHORITY"),
                &config::env("GRAPH_CLIENT_ID"),
                &config::env("GRAPH_CLIENT_SECRET"),
            ),
            graph: config::env_or("GRAPH_URL", "https://graph.microsoft.com/v1.0"),
            tenant_domain: config::env("TENANT_DOMAIN"),
        },
    });
    web::serve(
        &config::env_or("LISTEN", "0.0.0.0:8080"),
        web::service(router(state), Some(&origin), limits.json_body_bytes()),
    )
    .await?;
    Ok(())
}
