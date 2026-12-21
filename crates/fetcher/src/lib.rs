//! The fetcher service: reads links from the internet.

pub mod fetcher;
/// A fake of the fetcher, for tests. Never in a release image.
#[cfg(any(test, feature = "testkit"))]
pub mod testkit;
