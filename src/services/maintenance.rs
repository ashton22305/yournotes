//! What failures leave behind: abandoned uploads, expired accounts, stored files whose records are
//! gone, and jobs whose queue message was lost.

use crate::error::Result;
use crate::storage::{Blobs, Queue};
use sqlx::PgPool;
use uuid::Uuid;

pub async fn run(db: &PgPool, blobs: &Blobs, queue: &Queue) -> Result<()> {
    sqlx::query("SELECT sweep()").execute(db).await?;
    let gone: Vec<(Uuid,)> = sqlx::query_as("SELECT source_id FROM file_cleanup ORDER BY queued_at LIMIT 500")
        .fetch_all(db)
        .await?;
    // One file that will not go must not hold up the rest; the run still reports it at the end.
    let (mut removed, mut failed) = (0, None);
    for (id,) in &gone {
        if let Err(e) = blobs.delete(&id.to_string()).await {
            crate::log::error("file_removal_failed", serde_json::json!({"file_id": id, "detail": e.detail}));
            failed = Some(e);
            continue;
        }
        sqlx::query("DELETE FROM file_cleanup WHERE source_id = $1").bind(id).execute(db).await?;
        removed += 1;
    }
    let waiting: Vec<(Uuid,)> = sqlx::query_as("SELECT waiting_jobs()").fetch_all(db).await?;
    for (job,) in &waiting {
        queue.send(&job.to_string()).await?;
    }
    crate::log::info("maintenance", serde_json::json!({"files_removed": removed, "jobs_woken": waiting.len()}));
    failed.map_or(Ok(()), Err)
}
