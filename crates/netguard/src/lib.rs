//! `netguard`: not implemented yet. See docs/contracts.md.
//!
//! Public API, relied on by `crates/server`:
//!
//! ```text
//! pub struct Policy { pub blocked: Vec<ipnet::IpNet>, pub installation: Vec<ipnet::IpNet> }
//! GuardedOutbound::new(policy: Policy) -> Self;
//! ```
