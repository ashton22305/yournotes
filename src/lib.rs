//! yournotes: everything the services share, and each service's routes. Each program in
//! `src/bin` runs one service with only that service's credentials.

pub mod answer;
pub mod chunking;
pub mod config;
pub mod db;
pub mod error;
pub mod grounding;
pub mod html;
pub mod llm;
pub mod location;
pub mod log;
pub mod media;
pub mod netguard;
pub mod oidc;
pub mod parsing;
pub mod quiz;
pub mod quote;
pub mod services;
pub mod setup;
pub mod storage;
pub mod units;
pub mod vault;
pub mod web;
