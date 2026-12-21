//! A hand-written fake of the fetcher behind `Fetch`. A clone shares its state, so a test keeps
//! one, hands the other to the service and looks afterwards at what was asked.

use crate::fetcher::Fetch;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use yn_core::error::{Dependency, Error, Result};

#[derive(Default)]
struct State {
    asked: Vec<(String, Duration)>,
    answers: VecDeque<Result<reqwest::Response>>,
}

/// A fetcher that answers what the test says it will, in order.
#[derive(Clone, Default)]
pub struct FakeFetcher(Arc<Mutex<State>>);

impl FakeFetcher {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn answer(&self, answer: Result<reqwest::Response>) {
        self.state().answers.push_back(answer);
    }

    /// The address and time limit of every call.
    pub fn asked(&self) -> Vec<(String, Duration)> {
        self.state().asked.clone()
    }
}

impl Fetch for FakeFetcher {
    /// A call the test did not provide for fails as the fetcher being down.
    async fn ask(&self, url: &str, timeout: Duration) -> Result<reqwest::Response> {
        let mut state = self.state();
        state.asked.push((url.to_owned(), timeout));
        state.answers.pop_front().unwrap_or_else(|| Err(Error::unavailable(Dependency::Fetcher)))
    }
}
