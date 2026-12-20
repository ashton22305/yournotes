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
    pub limits: Limits,
}

/// How long the worker waits for the parser: a little longer than the parser runs.
pub fn parse_timeout(limits: &Limits) -> Duration {
    Duration::from_secs(limits.parse_seconds + limits.parser_grace_seconds)
}

pub fn renew_every(limits: &Limits) -> Duration {
    Duration::from_secs(limits.job_renew_seconds)
}

/// The account and notebook a file belongs to, and the file.
struct Owner {
    account: Uuid,
    notebook: Uuid,
    source: Uuid,
}

fn log_job(event: &str, source: Uuid, job: Uuid, code: Option<Code>) {
    crate::log::info(event, serde_json::json!({"file_id": source, "job_id": job, "error_code": code}));
}

const INSERT_SEGMENT: &str = "INSERT INTO segment (account_id, notebook_id, source_id, page, method, producer, body)
    VALUES ($1, $2, $3, $4, $5, $6, $7)";
const INSERT_CHUNK: &str = "INSERT INTO chunk (account_id, notebook_id, source_id, seq, page, body)
    VALUES ($1, $2, $3, $4, $5, $6)";
const NEXT_BATCH: &str = "SELECT id, body FROM chunk WHERE source_id = $1 AND embedding IS NULL ORDER BY seq LIMIT $2";
const COUNT_EMBEDDED: &str = "UPDATE job SET chunks_embedded =
    (SELECT count(*) FROM chunk WHERE source_id = $1 AND embedding IS NOT NULL) WHERE source_id = $1";

impl Worker {
    /// Claims and runs one job. False when there is nothing to do.
    pub async fn run_one(&self, stop: &Shutdown) -> Result<bool> {
        let claimed: Option<(String, Uuid)> =
            sqlx::query_as("SELECT lease, job_id FROM claim_job()").fetch_optional(&self.db).await?;
        let Some((lease, job)) = claimed else {
            return Ok(false);
        };
        let mut tx = db::as_lease(&self.db, &lease).await?;
        let find = "SELECT source_id, request_id FROM job WHERE id = $1";
        let (source, request_id): (Uuid, String) = sqlx::query_as(find).bind(job).fetch_one(&mut *tx).await?;
        drop(tx);
        crate::log::REQUEST_ID.scope(request_id, self.run(&lease, job, source, stop)).await;
        Ok(true)
    }

    async fn run(&self, lease: &str, job: Uuid, source: Uuid, stop: &Shutdown) {
        log_job("job_started", source, job, None);
        let Some(result) = self.supervised(lease, source, stop).await else {
            return log_job("job_released", source, job, None);
        };
        match result {
            Ok(()) => log_job("job_done", source, job, None),
            Err(outcome) => {
                if !outcome.detail.is_empty() {
                    crate::log::error("job_error", serde_json::json!({"file_id": source, "detail": outcome.detail}));
                }
                let code = self.settle(lease, &outcome).await;
                log_job("job_stopped", source, job, Some(code));
            }
        }
    }

    /// Runs the job while its lease is kept. None when told to stop, with the job released.
    async fn supervised(&self, lease: &str, source: Uuid, stop: &Shutdown) -> Option<Result<()>> {
        let result = tokio::select! {
            r = self.ingest(lease, source) => r,
            () = self.keep_lease(lease) => Err(Error::lease_lost()),
            () = stop.wait() => {
                self.call(lease, "SELECT release_job('shutdown')").await.ok();
                return None;
            }
        };
        Some(result)
    }

    async fn keep_lease(&self, lease: &str) {
        loop {
            tokio::time::sleep(renew_every(&self.limits)).await;
            let renewed = self.call(lease, "SELECT renew_lease()").await;
            if renewed.is_err_and(|e| e.code == Code::LeaseLost) {
                return;
            }
        }
    }

    /// Records how a job ended, and the code to log for it.
    async fn settle(&self, lease: &str, outcome: &Error) -> Code {
        let settled = match outcome.code {
            Code::LeaseLost => Ok(()), // Someone else's now; write nothing.
            // About the file: final, in the student's words.
            Code::Invalid => self.fail(lease, &outcome.message).await,
            // An offline dependency never fails the job.
            Code::Unavailable => self.call(lease, "SELECT release_job('waiting')").await,
            _ => self.call(lease, "SELECT release_job('failed')").await,
        };
        settled.err().map_or(outcome.code, |e| e.code)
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
        let find = "SELECT parsed FROM job WHERE source_id = $1";
        let (parsed,): (bool,) = sqlx::query_as(find).bind(source).fetch_one(&mut *tx).await?;
        drop(tx);
        // Parsing is redone only if its result was not saved.
        if !parsed {
            self.parse_and_save(lease, source).await?;
        }
        self.embed_remaining(lease, source).await?;
        self.call(lease, "SELECT ingest_publish()").await
    }

    async fn read_pdf(&self, source: Uuid) -> Result<parsing::Parsed> {
        let stored = self.blobs.get(&source.to_string()).await?;
        let file = stored.bytes().await.map_err(|_| Error::unavailable(crate::error::Dependency::FileStore))?;
        let parsed = parsing::parse(&self.http, &self.parser_url, file.to_vec(), parse_timeout(&self.limits)).await?;
        if parsed.pages.iter().all(|p| p.text.trim().is_empty()) {
            return Err(Error::invalid("No text was found in this PDF. Scans and images aren't supported yet."));
        }
        Ok(parsed)
    }

    async fn parse_and_save(&self, lease: &str, source: Uuid) -> Result<()> {
        let parsed = self.read_pdf(source).await?;
        let mut tx = db::as_lease(&self.db, lease).await?;
        sqlx::query("SELECT hold_lease()").execute(&mut *tx).await?;
        let owner = find_owner(&mut tx, source).await?;
        for clear in ["DELETE FROM segment WHERE source_id = $1", "DELETE FROM chunk WHERE source_id = $1"] {
            sqlx::query(clear).bind(source).execute(&mut *tx).await?;
        }
        let chunks = self.save_pages(&mut tx, &owner, &parsed).await?;
        let pages = parsed.pages.len() as i32;
        sqlx::query("UPDATE source SET pages = $2 WHERE id = $1").bind(source).bind(pages).execute(&mut *tx).await?;
        let done = "UPDATE job SET parsed = true, chunks_total = $2, chunks_embedded = 0 WHERE source_id = $1";
        sqlx::query(done).bind(source).bind(chunks).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Saves each page and its passages. Returns how many passages there are.
    async fn save_pages(&self, tx: &mut db::Tx, owner: &Owner, parsed: &parsing::Parsed) -> Result<i32> {
        let (target, max) = (self.limits.chunk_target_tokens, self.limits.chunk_max_tokens);
        let mut seq = 0i32;
        for (index, page) in parsed.pages.iter().enumerate() {
            let number = index as i32 + 1;
            insert_segment(tx, owner, number, page, &parsed.producer).await?;
            for body in crate::chunking::chunk(&page.text, target, max) {
                insert_chunk(tx, owner, seq, number, body).await?;
                seq += 1;
            }
        }
        Ok(seq)
    }

    /// Only the chunks that have no vector, so a restart resumes where it stopped.
    async fn embed_remaining(&self, lease: &str, source: Uuid) -> Result<()> {
        loop {
            let batch = self.next_batch(lease, source).await?;
            if batch.is_empty() {
                return Ok(());
            }
            let prefix = &self.limits.embed_document_prefix;
            let inputs: Vec<String> = batch.iter().map(|(_, body)| format!("{prefix}{body}")).collect();
            let timeout = Duration::from_secs(self.limits.embed_batch_seconds);
            let vectors = self.embedder.embed(&inputs, timeout).await?;
            self.save_vectors(lease, source, &batch, &vectors).await?;
        }
    }

    async fn next_batch(&self, lease: &str, source: Uuid) -> Result<Vec<(Uuid, String)>> {
        let mut tx = db::as_lease(&self.db, lease).await?;
        let batch = sqlx::query_as(NEXT_BATCH).bind(source).bind(self.limits.embed_batch).fetch_all(&mut *tx).await?;
        Ok(batch)
    }

    async fn save_vectors(
        &self,
        lease: &str,
        source: Uuid,
        batch: &[(Uuid, String)],
        vectors: &[Vec<f32>],
    ) -> Result<()> {
        let mut tx = db::as_lease(&self.db, lease).await?;
        sqlx::query("SELECT hold_lease()").execute(&mut *tx).await?;
        for ((id, _), vector) in batch.iter().zip(vectors) {
            let set = "UPDATE chunk SET embedding = $2::vector, embedding_model = $3 WHERE id = $1";
            sqlx::query(set).bind(id).bind(vector_text(vector)).bind(&self.embedder.model).execute(&mut *tx).await?;
        }
        sqlx::query(COUNT_EMBEDDED).bind(source).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Woken by queue messages, but what to do always comes from the database. With `drain`, runs
    /// until there is nothing left and returns (a job started by the queue, as on Azure).
    pub async fn run_forever(&self, drain: bool, stop: Shutdown) {
        while !stop.requested() {
            let Some(woken) = self.next_message(&stop).await else {
                return;
            };
            self.run_all(&stop).await;
            if woken {
                continue;
            }
            if drain {
                return;
            }
            self.idle(&stop).await;
        }
    }

    /// Takes one message off the queue. None when told to stop; otherwise whether there was one.
    async fn next_message(&self, stop: &Shutdown) -> Option<bool> {
        let received = tokio::select! {
            r = self.queue.receive(self.limits.queue_hide_seconds) => r,
            () = stop.wait() => return None,
        };
        let message = received.unwrap_or_else(|e| {
            crate::log::error("queue_unavailable", serde_json::json!({"detail": e.detail}));
            None
        });
        if let Some(message) = &message {
            self.queue.delete(message).await.ok();
        }
        Some(message.is_some())
    }

    /// Runs jobs until there are none.
    async fn run_all(&self, stop: &Shutdown) {
        while !stop.requested() {
            match self.run_one(stop).await {
                Ok(true) => {}
                Ok(false) => break,
                Err(e) => {
                    crate::log::error("claim_failed", serde_json::json!({"error_code": e.code, "detail": e.detail}));
                    break;
                }
            }
        }
    }

    async fn idle(&self, stop: &Shutdown) {
        tokio::select! {
            () = tokio::time::sleep(Duration::from_secs(self.limits.worker_idle_seconds)) => {}
            () = stop.wait() => {}
        }
    }
}

async fn find_owner(tx: &mut db::Tx, source: Uuid) -> Result<Owner> {
    let find = "SELECT account_id, notebook_id FROM job WHERE source_id = $1";
    let (account, notebook): (Uuid, Uuid) = sqlx::query_as(find).bind(source).fetch_one(&mut **tx).await?;
    Ok(Owner { account, notebook, source })
}

async fn insert_segment(tx: &mut db::Tx, o: &Owner, page: i32, text: &parsing::Page, producer: &str) -> Result<()> {
    let method = if text.flagged { "flagged" } else { "text" };
    let query = sqlx::query(INSERT_SEGMENT).bind(o.account).bind(o.notebook).bind(o.source).bind(page);
    query.bind(method).bind(producer).bind(&text.text).execute(&mut **tx).await?;
    Ok(())
}

async fn insert_chunk(tx: &mut db::Tx, o: &Owner, seq: i32, page: i32, body: &str) -> Result<()> {
    let query = sqlx::query(INSERT_CHUNK).bind(o.account).bind(o.notebook).bind(o.source);
    query.bind(seq).bind(page).bind(body).execute(&mut **tx).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_worker_waits_for_the_parser_a_little_longer_than_the_parser_runs() {
        let limits = Limits::defaults().unwrap();
        let parse = parse_timeout(&limits);
        assert_eq!(parse, Duration::from_secs(limits.parse_seconds + limits.parser_grace_seconds));
        assert!(parse > Duration::from_secs(limits.parse_seconds));
        assert_eq!(renew_every(&limits), Duration::from_secs(limits.job_renew_seconds));
    }
}
