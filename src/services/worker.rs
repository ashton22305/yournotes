//! Turns uploaded files into searchable text. It reaches only the file named by the job it holds.

use crate::config::Limits;
use crate::db;
use crate::error::{Code, Error, Result};
use crate::llm::{Embedder, vector_text};
use crate::parsing;
use crate::storage::{Blobs, Queue};
use crate::web::Shutdown;
use sqlx::PgPool;
use std::time::Duration;
use uuid::Uuid;

pub struct Worker {
    pub db: PgPool,
    pub blobs: Blobs,
    pub queue: Queue,
    pub embedder: Embedder,
    pub parser_url: String,
    pub http: reqwest::Client,
    pub document_prefix: String,
    pub parse_timeout: Duration,
    pub renew_every: Duration,
    pub embed_batch: i64,
    pub embed_timeout: Duration,
    pub queue_hide_seconds: u32,
    pub chunk_target: usize,
    pub chunk_max: usize,
    pub idle_seconds: u64,
}

impl Worker {
    pub fn timeouts(limits: &Limits) -> (Duration, Duration) {
        (
            Duration::from_secs(limits.parse_seconds + limits.parser_grace_seconds),
            Duration::from_secs(limits.job_renew_seconds),
        )
    }

    /// Claims and runs one job. False when there is nothing to do.
    pub async fn run_one(&self, stop: &Shutdown) -> Result<bool> {
        let claimed: Option<(String, Uuid)> =
            sqlx::query_as("SELECT lease, job_id FROM claim_job()").fetch_optional(&self.db).await?;
        let Some((lease, job)) = claimed else {
            return Ok(false);
        };
        let mut tx = db::as_lease(&self.db, &lease).await?;
        let (source, request_id): (Uuid, String) =
            sqlx::query_as("SELECT source_id, request_id FROM job WHERE id = $1").bind(job).fetch_one(&mut *tx).await?;
        drop(tx);
        crate::log::REQUEST_ID.scope(request_id, self.run(&lease, job, source, stop)).await;
        Ok(true)
    }

    async fn run(&self, lease: &str, job: Uuid, source: Uuid, stop: &Shutdown) {
        let log = |event: &str, code: Option<Code>| {
            crate::log::info(event, serde_json::json!({"file_id": source, "job_id": job, "error_code": code}));
        };
        log("job_started", None);
        let renew = async {
            loop {
                tokio::time::sleep(self.renew_every).await;
                if let Err(e) = self.call(lease, "SELECT renew_lease()").await
                    && e.code == Code::LeaseLost
                {
                    return;
                }
            }
        };
        let result = tokio::select! {
            r = self.ingest(lease, source) => r,
            () = renew => Err(Error::lease_lost()),
            () = stop.wait() => {
                self.call(lease, "SELECT release_job('shutdown')").await.ok();
                log("job_released", None);
                return;
            }
        };
        let outcome = match result {
            Ok(()) => {
                log("job_done", None);
                return;
            }
            Err(e) => e,
        };
        if !outcome.detail.is_empty() {
            crate::log::error("job_error", serde_json::json!({"file_id": source, "detail": outcome.detail}));
        }
        let settled = match outcome.code {
            Code::LeaseLost => Ok(()), // Someone else's now; write nothing.
            // About the file: final, in the student's words.
            Code::Invalid => self.fail(lease, &outcome.message).await,
            // An offline dependency never fails the job.
            Code::Unavailable => self.call(lease, "SELECT release_job('waiting')").await,
            _ => self.call(lease, "SELECT release_job('failed')").await,
        };
        log("job_stopped", Some(settled.err().map_or(outcome.code, |e| e.code)));
    }

    async fn call(&self, lease: &str, sql: &'static str) -> Result<()> {
        let mut tx = db::as_lease(&self.db, lease).await?;
        sqlx::query(sql).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn fail(&self, lease: &str, reason: &str) -> Result<()> {
        let mut tx = db::as_lease(&self.db, lease).await?;
        sqlx::query("SELECT ingest_fail($1)").bind(reason).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn ingest(&self, lease: &str, source: Uuid) -> Result<()> {
        self.call(lease, "SELECT ingest_start()").await?;
        let mut tx = db::as_lease(&self.db, lease).await?;
        let (parsed,): (bool,) =
            sqlx::query_as("SELECT parsed FROM job WHERE source_id = $1").bind(source).fetch_one(&mut *tx).await?;
        drop(tx);
        // Parsing is redone only if its result was not saved.
        if !parsed {
            self.parse_and_save(lease, source).await?;
        }
        self.embed_remaining(lease, source).await?;
        self.call(lease, "SELECT ingest_publish()").await
    }

    async fn parse_and_save(&self, lease: &str, source: Uuid) -> Result<()> {
        let stored = self.blobs.get(&source.to_string()).await?;
        let file = stored.bytes().await.map_err(|_| Error::unavailable(crate::error::Dependency::FileStore))?;
        let parsed = parsing::parse(&self.http, &self.parser_url, file.to_vec(), self.parse_timeout).await?;
        if parsed.pages.iter().all(|p| p.text.trim().is_empty()) {
            return Err(Error::invalid("No text was found in this PDF. Scans and images aren't supported yet."));
        }

        let mut tx = db::as_lease(&self.db, lease).await?;
        sqlx::query("SELECT hold_lease()").execute(&mut *tx).await?;
        let (account, notebook): (Uuid, Uuid) =
            sqlx::query_as("SELECT account_id, notebook_id FROM job WHERE source_id = $1")
                .bind(source)
                .fetch_one(&mut *tx)
                .await?;
        sqlx::query("DELETE FROM segment WHERE source_id = $1").bind(source).execute(&mut *tx).await?;
        sqlx::query("DELETE FROM chunk WHERE source_id = $1").bind(source).execute(&mut *tx).await?;
        let mut seq = 0i32;
        for (index, page) in parsed.pages.iter().enumerate() {
            let number = index as i32 + 1;
            sqlx::query(
                "INSERT INTO segment (account_id, notebook_id, source_id, page, method, producer, body)
                 VALUES ($1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(account)
            .bind(notebook)
            .bind(source)
            .bind(number)
            .bind(if page.flagged { "flagged" } else { "text" })
            .bind(&parsed.producer)
            .bind(&page.text)
            .execute(&mut *tx)
            .await?;
            for body in crate::chunking::chunk(&page.text, self.chunk_target, self.chunk_max) {
                sqlx::query(
                    "INSERT INTO chunk (account_id, notebook_id, source_id, seq, page, body)
                     VALUES ($1, $2, $3, $4, $5, $6)",
                )
                .bind(account)
                .bind(notebook)
                .bind(source)
                .bind(seq)
                .bind(number)
                .bind(body)
                .execute(&mut *tx)
                .await?;
                seq += 1;
            }
        }
        sqlx::query("UPDATE source SET pages = $2 WHERE id = $1")
            .bind(source)
            .bind(parsed.pages.len() as i32)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE job SET parsed = true, chunks_total = $2, chunks_embedded = 0 WHERE source_id = $1")
            .bind(source)
            .bind(seq)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Only the chunks that have no vector, so a restart resumes where it stopped.
    async fn embed_remaining(&self, lease: &str, source: Uuid) -> Result<()> {
        loop {
            let mut tx = db::as_lease(&self.db, lease).await?;
            let batch: Vec<(Uuid, String)> = sqlx::query_as(
                "SELECT id, body FROM chunk WHERE source_id = $1 AND embedding IS NULL ORDER BY seq LIMIT $2",
            )
            .bind(source)
            .bind(self.embed_batch)
            .fetch_all(&mut *tx)
            .await?;
            drop(tx);
            if batch.is_empty() {
                return Ok(());
            }
            let inputs: Vec<String> = batch.iter().map(|(_, body)| format!("{}{body}", self.document_prefix)).collect();
            let vectors = self.embedder.embed(&inputs, self.embed_timeout).await?;
            let mut tx = db::as_lease(&self.db, lease).await?;
            sqlx::query("SELECT hold_lease()").execute(&mut *tx).await?;
            for ((id, _), vector) in batch.iter().zip(&vectors) {
                sqlx::query("UPDATE chunk SET embedding = $2::vector, embedding_model = $3 WHERE id = $1")
                    .bind(id)
                    .bind(vector_text(vector))
                    .bind(&self.embedder.model)
                    .execute(&mut *tx)
                    .await?;
            }
            sqlx::query(
                "UPDATE job SET chunks_embedded =
                 (SELECT count(*) FROM chunk WHERE source_id = $1 AND embedding IS NOT NULL) WHERE source_id = $1",
            )
            .bind(source)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
        }
    }

    /// Woken by queue messages, but what to do always comes from the database. With `drain`, runs
    /// until there is nothing left and returns (a job started by the queue, as on Azure).
    pub async fn run_forever(&self, drain: bool, stop: Shutdown) {
        while !stop.requested() {
            let received = tokio::select! {
                r = self.queue.receive(self.queue_hide_seconds) => r,
                () = stop.wait() => return,
            };
            let message = received.unwrap_or_else(|e| {
                crate::log::error("queue_unavailable", serde_json::json!({"detail": e.detail}));
                None
            });
            if let Some(message) = &message {
                self.queue.delete(message).await.ok();
            }
            while !stop.requested() {
                match self.run_one(&stop).await {
                    Ok(true) => {}
                    Ok(false) => break,
                    Err(e) => {
                        crate::log::error(
                            "claim_failed",
                            serde_json::json!({"error_code": e.code, "detail": e.detail}),
                        );
                        break;
                    }
                }
            }
            if drain && message.is_none() {
                return;
            }
            if message.is_none() {
                tokio::select! {
                    () = tokio::time::sleep(Duration::from_secs(self.idle_seconds)) => {}
                    () = stop.wait() => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_worker_waits_for_the_parser_a_little_longer_than_the_parser_runs() {
        let limits = Limits::defaults();
        let (parse, renew) = Worker::timeouts(&limits);
        assert_eq!(parse, Duration::from_secs(limits.parse_seconds + limits.parser_grace_seconds));
        assert!(parse > Duration::from_secs(limits.parse_seconds));
        assert_eq!(renew, Duration::from_secs(limits.job_renew_seconds));
    }
}
