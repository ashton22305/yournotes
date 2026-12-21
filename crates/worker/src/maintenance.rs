//! What failures leave behind: abandoned uploads, expired accounts, stored files whose records are
//! gone, and jobs whose queue message was lost.

use crate::store::Housekeeping;
use uuid::Uuid;
use yn_core::error::{Error, Result};
use yn_core::storage::{BlobStore, JobQueue};

/// Removes one stored file and its record. A file that will not go is returned, not raised, so it
/// does not hold up the others.
async fn remove_file<S: Housekeeping, B: BlobStore>(db: &S, blobs: &B, id: Uuid) -> Result<Option<Error>> {
    if let Err(e) = blobs.delete(&id.to_string()).await {
        yn_core::log::error("file_removal_failed", serde_json::json!({"file_id": id, "detail": e.detail}));
        return Ok(Some(e));
    }
    db.forget_file(id).await?;
    Ok(None)
}

/// Sends the message again for each job whose message was lost. Returns how many.
async fn wake_jobs<S: Housekeeping, Q: JobQueue>(db: &S, queue: &Q) -> Result<usize> {
    let waiting = db.waiting_jobs().await?;
    for job in &waiting {
        queue.send(&job.to_string()).await?;
    }
    Ok(waiting.len())
}

pub async fn run<S: Housekeeping, B: BlobStore, Q: JobQueue>(db: &S, blobs: &B, queue: &Q) -> Result<()> {
    db.sweep().await?;
    // The run still reports a file that would not go, at the end.
    let (mut removed, mut failed) = (0, None);
    for id in db.files_to_remove().await? {
        match remove_file(db, blobs, id).await? {
            None => removed += 1,
            Some(e) => failed = Some(e),
        }
    }
    let woken = wake_jobs(db, queue).await?;
    yn_core::log::info("maintenance", serde_json::json!({"files_removed": removed, "jobs_woken": woken}));
    failed.map_or(Ok(()), Err)
}

#[cfg(test)]
mod flow {
    use super::*;
    use crate::fake::Db;
    use yn_core::testkit::{FakeBlobs, FakeQueue};

    #[tokio::test]
    async fn what_is_left_behind_is_removed_and_lost_messages_are_sent_again() {
        let (db, blobs, queue) = (Db::default(), FakeBlobs::default(), FakeQueue::default());
        let (file, job) = (Uuid::from_u128(1), Uuid::from_u128(2));
        db.rows().gone = vec![file];
        db.rows().waiting = vec![job];
        blobs.hold(&file.to_string(), "x");
        run(&db, &blobs, &queue).await.unwrap();
        assert_eq!(db.log(), ["sweep", "forget 1"]);
        assert!(blobs.names().is_empty());
        assert_eq!(queue.sent(), [job.to_string()]);
    }

    #[tokio::test]
    async fn a_file_that_will_not_go_keeps_its_record_and_is_reported_after_the_rest() {
        let (db, blobs, queue) = (Db::default(), FakeBlobs::default(), FakeQueue::default());
        db.rows().gone = vec![Uuid::from_u128(1)];
        db.rows().waiting = vec![Uuid::from_u128(2)];
        blobs.fail("delete");
        assert!(run(&db, &blobs, &queue).await.is_err());
        assert_eq!((db.log(), queue.sent().len()), (vec!["sweep".to_owned()], 1));
    }
}
