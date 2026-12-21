use std::sync::Arc;
use yournotes::config::{Limits, env, env_or};
use yournotes::services::api::{Api, router};
use yournotes::{db, llm::Embedder, storage, web};

type Failure = Box<dyn std::error::Error>;

fn state(limits: &Limits) -> Result<Arc<Api>, Failure> {
    let (blobs, queue) = storage::from_env()?;
    Ok(Arc::new(Api {
        limits: limits.clone(),
        db: db::pool(&env("DATABASE_URL")?, limits.db_connections_api, limits.db_acquire_seconds)?,
        blobs,
        queue,
        embedder: Embedder::from_env()?,
        gateway_url: env("GATEWAY_URL")?,
        fetcher_url: env("FETCHER_URL")?,
        http: reqwest::Client::new(),
    }))
}

#[tokio::main]
async fn main() -> Result<(), Failure> {
    yournotes::log::init("api");
    let limits = Limits::load()?;
    let origin = env("PUBLIC_ORIGIN")?;
    let app = web::service(router(state(&limits)?), Some(&origin), limits.json_body_bytes(), &limits);
    web::serve(&env_or("LISTEN", "0.0.0.0:8080")?, app).await?;
    Ok(())
}
