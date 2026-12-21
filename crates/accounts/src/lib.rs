//! Signing in and managing accounts: the auth and admin services.

pub mod admin;
pub mod auth;
pub mod oidc;
pub mod store;
#[cfg(test)]
mod testing;
