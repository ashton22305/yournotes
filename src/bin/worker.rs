use yournotes::config::{Limits, env, env_or};
use yournotes::services::worker::Worker;
use yournotes::{db, llm::Embedder, storage};

type Failure = Box<dyn std::error::Error>;

fn worker(limits: Limits) -> Result<Worker, Failure> {
    let (blobs, queue) = storage::from_env()?;
    Ok(Worker {
        db: db::pool(&env("DATABASE_URL")?, limits.db_connections_worker, limits.db_acquire_seconds)?,
        blobs,
        queue,
        embedder: Embedder::from_env()?,
        parser_url: env("PARSER_URL")?,
        gateway_url: env("GATEWAY_URL")?,
        http: reqwest::Client::new(),
        limits,
    })
}

#[tokio::main]
async fn main() -> Result<(), Failure> {
    yournotes::log::init("worker");
    let stop = yournotes::web::Shutdown::listen()?;
    let worker = worker(Limits::load()?)?;
    worker.run_forever(env_or("WORKER_DRAIN", "false")? == "true", stop).await;
    Ok(())
}
