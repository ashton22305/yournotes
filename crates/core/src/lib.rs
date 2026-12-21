//! What every service shares: settings, the database, errors, the log, the web layer and the clients of other services.

pub mod caller;
pub mod chunking;
pub mod config;
pub mod db;
pub mod error;
pub mod llm;
pub mod location;
pub mod log;
pub mod media;
pub mod model_client;
pub mod netguard;
pub mod parsing;
pub mod storage;
/// Fakes of the other services, for tests. Never in a release image.
#[cfg(any(test, feature = "testkit"))]
pub mod testkit;
pub mod units;
pub mod vault;
pub mod web;
