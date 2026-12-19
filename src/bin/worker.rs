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
        db: db::pool(&config::env("DATABASE_URL"), 4)?,
        blobs,
        queue,
        embedder: Embedder::from_env(),
        parser_url: config::env("PARSER_URL"),
        http: reqwest::Client::new(),
        document_prefix: limits.embed_document_prefix,
        parse_timeout,
        renew_every,
    };
    worker.run_forever(config::env_or("WORKER_DRAIN", "false") == "true", stop).await;
    Ok(())
}
