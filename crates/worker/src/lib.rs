//! `worker`: not implemented yet. See docs/contracts.md.
//!
//! Public API, relied on by `crates/server`:
//!
//! ```text
//! pub async fn run(queue: Arc<dyn JobQueue>, handler: Arc<dyn JobHandler>, concurrency: usize, shutdown: tokio::sync::watch::Receiver<bool>);
//! ```
