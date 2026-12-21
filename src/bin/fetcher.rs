use std::sync::Arc;
use yn_core::config::{Limits, env_opt, env_or};
use yn_core::web;
use yn_fetcher::fetcher::{Fetcher, router};

type Failure = Box<dyn std::error::Error>;

#[tokio::main]
async fn main() -> Result<(), Failure> {
    yn_core::log::init("fetcher");
    let limits = Limits::load()?;
    // Development only: `host:port` of the test provider, which is on a private address.
    let private = env_opt("FETCH_PRIVATE")?.unwrap_or_default();
    let state = Arc::new(Fetcher::new(&limits, &private)?);
    let app = web::service(router(state), None, limits.json_body_bytes(), &limits);
    web::serve(&env_or("LISTEN", "0.0.0.0:8080")?, app).await?;
    Ok(())
}
