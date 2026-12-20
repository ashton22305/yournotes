use yournotes::services::worker::Worker;
use yournotes::{config, db, llm::Embedder, storage};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    yournotes::log::init("worker");
    let stop = yournotes::web::Shutdown::listen();
    let limits = config::Limits::load();
    let (blobs, queue) = storage::from_env()?;
    let (parse_timeout, renew_every) = Worker::timeouts(&limits);
    let worker = Worker {
        db: db::pool(&config::env("DATABASE_URL"), config::Limits::load().db_connections_worker)?,
        blobs,
        queue,
        embedder: Embedder::from_env(),
        parser_url: config::env("PARSER_URL"),
        http: reqwest::Client::new(),
        document_prefix: limits.embed_document_prefix,
        parse_timeout,
        renew_every,
        embed_batch: limits.embed_batch,
        embed_timeout: std::time::Duration::from_secs(limits.embed_batch_seconds),
        queue_hide_seconds: limits.queue_hide_seconds,
        chunk_target: limits.chunk_target_tokens,
        chunk_max: limits.chunk_max_tokens,
        idle_seconds: limits.worker_idle_seconds,
    };
    worker.run_forever(config::env_or("WORKER_DRAIN", "false") == "true", stop).await;
    Ok(())
}
