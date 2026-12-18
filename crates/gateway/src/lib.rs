//! `gateway`: not implemented yet. See docs/contracts.md.
//!
//! Public API, relied on by `crates/server`:
//!
//! ```text
//! Gateway::new(store: Arc<dyn EndpointStore>, vault: Arc<dyn KeyVault>, outbound: Arc<dyn Outbound>, upstream: Arc<dyn Upstream>) -> Self;
//! pub fn management_router(Arc<Gateway>) -> axum::Router;
//! pub fn internal_router(Arc<Gateway>) -> axum::Router;
//! ```
