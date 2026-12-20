use std::sync::Arc;
use std::time::Duration;
use yournotes::services::api::{Api, router};
use yournotes::{config, db, llm::Embedder, storage, web};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    yournotes::log::init("api");
    let origin = config::env("PUBLIC_ORIGIN");
    let limits = config::Limits::load();
    let (blobs, queue) = storage::from_env()?;
    let body_limit = limits.json_body_bytes();
    let state = Arc::new(Api {
        limits: limits.clone(),
        db: db::pool(&config::env("DATABASE_URL"), config::Limits::load().db_connections_api)?,
        blobs,
        queue,
        embedder: Embedder::from_env(),
        gateway_url: config::env("GATEWAY_URL"),
        http: reqwest::Client::new(),
        max_file_bytes: limits.max_file_bytes(),
        max_question_chars: limits.max_question_chars,
        answer_timeout: Duration::from_secs(limits.answer_seconds),
        embed_timeout: Duration::from_secs(limits.embed_query_seconds),
        query_prefix: limits.embed_query_prefix,
        min_similarity: limits.min_similarity,
    });
    web::serve(&config::env_or("LISTEN", "0.0.0.0:8080"), web::service(router(state), Some(&origin), body_limit))
        .await?;
    Ok(())
}
