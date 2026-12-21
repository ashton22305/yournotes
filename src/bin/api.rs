use std::sync::Arc;
use yn_api::answering::Searcher;
use yn_api::api::{Api, router};
use yn_api::store::PgStore;
use yn_core::config::{Limits, env, env_or};
use yn_core::model_client::GatewayClient;
use yn_core::{db, llm::Embedder, storage, web};
use yn_fetcher::fetcher::FetcherClient;

type Failure = Box<dyn std::error::Error>;

fn state(limits: &Limits) -> Result<Arc<Api>, Failure> {
    let (blobs, queue) = storage::from_env()?;
    let db = db::pool(&env("DATABASE_URL")?, limits.db_connections_api, limits.db_acquire_seconds)?;
    let answers = Searcher { db: db.clone(), blobs: blobs.clone(), embedder: Embedder::from_env()? };
    let http = reqwest::Client::new();
    Ok(Arc::new(Api {
        limits: limits.clone(),
        store: PgStore(db),
        blobs,
        queue,
        gateway: GatewayClient { http: http.clone(), url: env("GATEWAY_URL")? },
        fetcher: FetcherClient { http, url: env("FETCHER_URL")? },
        answers,
    }))
}

#[tokio::main]
async fn main() -> Result<(), Failure> {
    yn_core::log::init("api");
    let limits = Limits::load()?;
    let origin = env("PUBLIC_ORIGIN")?;
    let app = web::service(router(state(&limits)?), Some(&origin), limits.json_body_bytes(), &limits);
    web::serve(&env_or("LISTEN", "0.0.0.0:8080")?, app).await?;
    Ok(())
}
