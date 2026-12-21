//! What failures leave behind: abandoned uploads, expired accounts, stored files whose records are
//! gone, and jobs whose queue message was lost.

use sqlx::PgPool;
use uuid::Uuid;
use yn_core::error::{Error, Result};
use yn_core::storage::{BlobStore, Blobs, JobQueue, Queue};

/// Removes one stored file and its record. A file that will not go is returned, not raised, so it
/// does not hold up the others.
async fn remove_file(db: &PgPool, blobs: &Blobs, id: Uuid) -> Result<Option<Error>> {
    if let Err(e) = blobs.delete(&id.to_string()).await {
        yn_core::log::error("file_removal_failed", serde_json::json!({"file_id": id, "detail": e.detail}));
        return Ok(Some(e));
    }
    sqlx::query("DELETE FROM file_cleanup WHERE source_id = $1").bind(id).execute(db).await?;
    Ok(None)
}

/// Sends the message again for each job whose message was lost. Returns how many.
async fn wake_jobs(db: &PgPool, queue: &Queue) -> Result<usize> {
    let waiting: Vec<(Uuid,)> = sqlx::query_as("SELECT waiting_jobs()").fetch_all(db).await?;
    for (job,) in &waiting {
        queue.send(&job.to_string()).await?;
    }
    Ok(waiting.len())
}

pub async fn run(db: &PgPool, blobs: &Blobs, queue: &Queue) -> Result<()> {
    sqlx::query("SELECT sweep()").execute(db).await?;
    let gone: Vec<(Uuid,)> =
        sqlx::query_as("SELECT source_id FROM file_cleanup WHERE queued_at <= now() ORDER BY queued_at LIMIT 500")
            .fetch_all(db)
            .await?;
    // The run still reports a file that would not go, at the end.
    let (mut removed, mut failed) = (0, None);
    for (id,) in gone {
        match remove_file(db, blobs, id).await? {
            None => removed += 1,
            Some(e) => failed = Some(e),
        }
    }
    let woken = wake_jobs(db, queue).await?;
    yn_core::log::info("maintenance", serde_json::json!({"files_removed": removed, "jobs_woken": woken}));
    failed.map_or(Ok(()), Err)
}
