//! The contracts between every part of yournotes.
//!
//! Components depend on this crate and never on each other; only the binaries wire
//! implementations together. With the `mocks` feature every port `X` has a `MockX`.
//!
//! * [`ids`]: identifiers, so one kind of id cannot be passed as another
//! * [`canon`]: canonical forms (logins, URLs, hosts, names, tokens) with one owner each
//! * [`limits`]: numbers several components must agree on, including budgets and timeouts
//! * [`secret`]: credentials, which redact themselves
//! * [`error`]: the one error type that crosses ports
//! * [`model`]: domain values and public JSON shapes
//! * [`wire`]: JSON spoken between services
//! * [`grounding`]: the only way to make a `VerifiedAnswer`
//! * [`ports`]: the traits each component implements or consumes

pub mod canon;
pub mod error;
pub mod grounding;
pub mod ids;
pub mod limits;
pub mod model;
pub mod ports;
pub mod secret;
pub mod wire;

pub use error::{Dependency, Error, Result};
