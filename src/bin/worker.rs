use yn_core::config::{Limits, env, env_or};
use yn_core::{db, llm::Embedder, model_client::GatewayClient, parsing::ParserClient, storage};
use yn_worker::worker::Worker;

type Failure = Box<dyn std::error::Error>;

fn worker(limits: Limits) -> Result<Worker, Failure> {
    let (blobs, queue) = storage::from_env()?;
    let http = reqwest::Client::new();
    Ok(Worker {
        db: db::pool(&env("DATABASE_URL")?, limits.db_connections_worker, limits.db_acquire_seconds)?,
        blobs,
        queue,
        embedder: Embedder::from_env()?,
        parser: ParserClient { http: http.clone(), url: env("PARSER_URL")? },
        gateway: GatewayClient { http, url: env("GATEWAY_URL")? },
        limits,
    })
}

#[tokio::main]
async fn main() -> Result<(), Failure> {
    yn_core::log::init("worker");
    let stop = yn_core::web::Shutdown::listen()?;
    let worker = worker(Limits::load()?)?;
    worker.run_forever(env_or("WORKER_DRAIN", "false")? == "true", stop).await;
    Ok(())
}
