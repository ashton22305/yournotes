//! Who gets a model next. Each model takes so many calls at once, and a person's question goes
//! ahead of the worker's jobs: a job never waits in the queue while a question does, never holds
//! the last of several slots, and on a model of the person's own with a single slot it gives up the
//! call it is making.

use std::future::Future;
use std::sync::Arc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};

pub struct Lane {
    slots: Arc<Semaphore>,
    /// What jobs may hold of them.
    jobs: Arc<Semaphore>,
    /// How many questions are waiting.
    asking: watch::Sender<usize>,
    single: bool,
}

/// Counts a waiting question for as long as it lives, also if the caller goes away.
struct Asking<'a>(&'a watch::Sender<usize>);

impl Drop for Asking<'_> {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n -= 1);
    }
}

/// A place in a lane, held for one call.
pub struct Slot {
    _permit: OwnedSemaphorePermit,
    _job: Option<OwnedSemaphorePermit>,
}

impl Lane {
    pub fn new(slots: usize) -> Self {
        let slots = slots.max(1);
        let jobs = Arc::new(Semaphore::new((slots - 1).max(1)));
        Self { slots: Arc::new(Semaphore::new(slots)), jobs, asking: watch::Sender::new(0), single: slots == 1 }
    }

    /// Whether a job's call is to be given up when a question waits.
    pub fn gives_way(&self) -> bool {
        self.single
    }

    pub async fn question(&self) -> Option<Slot> {
        self.asking.send_modify(|n| *n += 1);
        let _waiting = Asking(&self.asking);
        let permit = self.slots.clone().acquire_owned().await.ok()?;
        Some(Slot { _permit: permit, _job: None })
    }

    pub async fn job(&self) -> Option<Slot> {
        let job = self.jobs.clone().acquire_owned().await.ok()?;
        let mut asking = self.asking.subscribe();
        loop {
            asking.wait_for(|n| *n == 0).await.ok()?;
            // Leaving the queue when a question arrives keeps the question ahead.
            tokio::select! {
                biased;
                _ = asking.wait_for(|n| *n > 0) => {}
                permit = self.slots.clone().acquire_owned() => {
                    return Some(Slot { _permit: permit.ok()?, _job: Some(job) });
                }
            }
        }
    }

    /// Runs a job's call until it ends, or a question starts to wait: then None, and the call is
    /// dropped.
    pub async fn unless_asked<T>(&self, call: impl Future<Output = T>) -> Option<T> {
        let mut asking = self.asking.subscribe();
        tokio::select! {
            biased;
            _ = asking.wait_for(|n| *n > 0) => None,
            out = call => Some(out),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    async fn soon<T>(f: impl Future<Output = T>) -> Option<T> {
        tokio::time::timeout(Duration::from_millis(50), f).await.ok()
    }

    #[tokio::test]
    async fn a_waiting_question_goes_ahead_of_a_job_that_waited_longer() {
        let lane = Arc::new(Lane::new(1));
        let held = lane.question().await.unwrap();
        let (order, mut done) = tokio::sync::mpsc::unbounded_channel();
        for (name, asks) in [("job", false), ("question", true)] {
            let (lane, order) = (lane.clone(), order.clone());
            tokio::spawn(async move {
                let slot = if asks { lane.question().await } else { lane.job().await };
                order.send(name).unwrap();
                drop(slot);
            });
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        drop(held);
        assert_eq!((done.recv().await, done.recv().await), (Some("question"), Some("job")));
    }

    #[tokio::test]
    async fn jobs_leave_one_of_several_slots_for_questions() {
        let lane = Lane::new(3);
        assert!(!lane.gives_way());
        let _jobs = (lane.job().await, lane.job().await);
        assert!(soon(lane.job()).await.is_none());
        assert!(soon(lane.question()).await.is_some());
    }

    #[tokio::test]
    async fn a_jobs_call_on_a_single_slot_is_dropped_for_a_question() {
        let lane = Arc::new(Lane::new(1));
        assert!(lane.gives_way());
        let slot = lane.job().await;
        assert_eq!(lane.unless_asked(async { 1 }).await, Some(1));
        let asking = lane.clone();
        let question = tokio::spawn(async move { asking.question().await.is_some() });
        assert_eq!(soon(lane.unless_asked(std::future::pending::<()>())).await, Some(None));
        drop(slot);
        assert!(question.await.unwrap());
        // A question that stops waiting no longer counts.
        let held = lane.question().await;
        assert!(soon(lane.question()).await.is_none());
        drop(held);
        assert!(soon(lane.job()).await.is_some());
    }
}
