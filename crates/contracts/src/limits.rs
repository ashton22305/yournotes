//! Numbers from docs/DESIGN.md that more than one component must agree on.
//!
//! Python services (parser) mirror the ones marked "parser" by value; the parser's tests check
//! them against `contracts/fixtures/limits.json`.

use std::time::Duration;

// ---- files (parser: MAX_FILE_BYTES, MAX_PAGES, MAX_TEXT_BYTES)

pub const MAX_FILE_BYTES: u64 = 100 * 1024 * 1024;
pub const MAX_PAGES: u32 = 1000;
/// Extracted text per file, the decompressed-size limit. Over it the parser answers `invalid`.
pub const MAX_TEXT_BYTES: u64 = 20 * 1024 * 1024;
pub const BLOB_PART_BYTES: usize = 1024 * 1024;
/// Default per-user storage, counting original files. The admin can change it per user.
pub const DEFAULT_QUOTA_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Uploads in flight per user. More gets `RateLimited`.
pub const UPLOADS_PER_USER: usize = 2;
/// An upload that sends nothing for this long is abandoned.
pub const UPLOAD_IDLE: Duration = Duration::from_secs(60);
/// Unfinished uploads older than this are deleted by the worker's sweep.
pub const UPLOAD_ABANDONED_AFTER: Duration = Duration::from_secs(60 * 60);

// ---- text

pub const MAX_NAME_CHARS: usize = 200;
pub const MAX_LABEL_CHARS: usize = 100;
pub const MAX_QUESTION_CHARS: usize = 2000;
pub const MIN_PASSWORD_CHARS: usize = 10;
/// Argon2 input is bounded so a huge password cannot be used to burn CPU.
pub const MAX_PASSWORD_CHARS: usize = 1024;

// ---- chunks, embeddings, search

pub const CHUNK_TARGET_TOKENS: usize = 350;
pub const CHUNK_MAX_TOKENS: usize = 500;

pub const EMBEDDING_DIMENSIONS: usize = 768;
pub const EMBEDDING_MODEL: &str = "nomic-embed-text-v1.5.Q8_0";
pub const EMBED_BATCH: usize = 16;
/// The embedder runs with this context and micro-batch per slot (llama.cpp `-c` and `-ub`).
/// `clients` truncates each input so prefix + text fits, by `estimate_tokens`.
pub const EMBED_CONTEXT_TOKENS: usize = 2048;

pub const SEARCH_CANDIDATES: u32 = 30;
pub const RRF_K: f64 = 60.0;
pub const RETRIEVE_KEEP: usize = 8;
/// Starting value, to be tuned by the eval set. Deliberately loose.
pub const GATE_MIN_SIMILARITY: f32 = 0.35;

// ---- answering budgets

pub const MIN_QUOTE_CHARS: usize = 15;
pub const MIN_CONTEXT_TOKENS: u32 = 4096;
pub const MAX_CONTEXT_TOKENS: u32 = 2_000_000;
/// System prompts, schemas, passage headers and JSON framing of any one model call.
pub const FRAMING_TOKENS: usize = 600;
pub const REWRITE_MAX_TOKENS: u32 = 200;
pub const DRAFT_MAX_TOKENS: u32 = 1200;
pub const VERIFY_MAX_TOKENS: u32 = 400;

/// Tokens of passage text one question may use, or `None` if the question cannot fit.
///
/// The largest call is the verifier's: framing + question + cited passages + the claims (at most
/// a draft's worth) + its reply. The draft call is smaller (framing + question + rewrite +
/// passages + its reply), so a budget that fits the verifier fits every call.
pub fn evidence_budget(context_tokens: u32, question: &str, rewrite: &str) -> Option<usize> {
    let used = FRAMING_TOKENS
        + estimate_tokens(question)
        + estimate_tokens(rewrite)
        + DRAFT_MAX_TOKENS as usize
        + VERIFY_MAX_TOKENS as usize;
    let left = (context_tokens as usize).checked_sub(used)?;
    (left >= CHUNK_MAX_TOKENS).then_some(left)
}

/// Tokenizer-free estimate that errs high, since every endpoint tokenizes differently: a third
/// of each run of ASCII letters, one per other ASCII symbol or line break, one per UTF-8 byte of
/// anything else. Never less than a third of the bytes.
pub fn estimate_tokens(text: &str) -> usize {
    let (mut tokens, mut run) = (0usize, 0usize);
    for c in text.chars() {
        if c.is_ascii_alphabetic() {
            run += 1;
            continue;
        }
        tokens += run.div_ceil(3);
        run = 0;
        if !c.is_whitespace() {
            tokens += if c.is_ascii() { 1 } else { c.len_utf8() };
        } else if c != ' ' {
            tokens += 1;
        }
    }
    (tokens + run.div_ceil(3)).max(text.len().div_ceil(3))
}

// ---- accounts

pub const SESSION_TTL: Duration = Duration::from_secs(30 * 24 * 60 * 60);
pub const INVITE_TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);
pub const RESET_TTL: Duration = Duration::from_secs(60 * 60);
pub const SESSION_COOKIE: &str = "__Host-session";
/// Failed logins, accept-invite and reset attempts, and wrong current passwords, per minute.
pub const AUTH_FAILURES_PER_ACCOUNT: u32 = 5;
pub const AUTH_FAILURES_PER_IP: u32 = 20;

// ---- jobs

/// A lease lasts `LEASE_TTL`; the worker renews it every `LEASE_RENEW_EVERY`.
pub const LEASE_TTL: Duration = Duration::from_secs(120);
pub const LEASE_RENEW_EVERY: Duration = Duration::from_secs(30);
/// Stopped workers plus failed attempts before the job fails. Waiting for an offline
/// dependency never counts.
pub const MAX_JOB_FAILURES: u32 = 5;
/// Running jobs per user.
pub const JOBS_PER_USER: u32 = 2;
/// Waiting: `min(BACKOFF_BASE * 2^waits, MAX_BACKOFF)`. A failure waits `BACKOFF_BASE`.
pub const BACKOFF_BASE: Duration = Duration::from_secs(5);
pub const MAX_BACKOFF: Duration = Duration::from_secs(300);

pub fn backoff(waits: u32) -> Duration {
    BACKOFF_BASE.saturating_mul(1u32 << waits.min(16)).min(MAX_BACKOFF)
}

// ---- timeouts, which nest: each caller waits longer than everything it calls

/// One upstream model call, enforced by the gateway through `Outbound`.
pub const MODEL_CALL_TIMEOUT: Duration = Duration::from_secs(180);
/// Waiting for a free slot on an endpoint (concurrency 1, chat ahead of jobs). Over it:
/// `Unavailable(ChatModel)`.
pub const MODEL_QUEUE_WAIT: Duration = Duration::from_secs(60);
/// `clients::HttpChatModel`, around the gateway.
pub const MODEL_CLIENT_TIMEOUT: Duration = Duration::from_secs(60 + 180 + 15);
/// One probe call when an endpoint is saved or tested. Saving runs at most three.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
/// The whole answer: rewrite, draft, verify, repair, verify, plus search and save.
pub const ANSWER_DEADLINE: Duration = Duration::from_secs(5 * (60 + 180 + 15) + 60);
/// The parser kills a child after this (parser).
pub const PARSER_CHILD_TIMEOUT: Duration = Duration::from_secs(240);
/// `clients::HttpParser`, longer than the child limit so a slow file is a crash, not a timeout.
pub const PARSER_CLIENT_TIMEOUT: Duration = Duration::from_secs(270);
pub const EMBED_QUERY_TIMEOUT: Duration = Duration::from_secs(15);
pub const EMBED_BATCH_TIMEOUT: Duration = Duration::from_secs(120);
/// SSE comment lines. The proxy's idle timeout must be longer.
pub const SSE_KEEPALIVE: Duration = Duration::from_secs(15);
/// How often job events re-read the job.
pub const JOB_EVENTS_POLL: Duration = Duration::from_secs(2);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimates_err_high() {
        assert!(estimate_tokens(&"x+y=z;".repeat(250)) >= 750);
        assert!(estimate_tokens(&"7".repeat(1000)) >= 1000);
        assert!(estimate_tokens("The quick brown fox") >= 19 / 3);
        assert_eq!(estimate_tokens(""), 0);
    }

    #[test]
    fn budgets_fit_the_minimum_context() {
        let q = "How do cells divide?";
        let budget = evidence_budget(MIN_CONTEXT_TOKENS, q, q).unwrap();
        assert!(budget >= 4 * CHUNK_MAX_TOKENS / 2, "{budget}");
        assert!(evidence_budget(MIN_CONTEXT_TOKENS, &"x".repeat(MAX_QUESTION_CHARS * 4), "").is_none());
    }

    #[test]
    fn timeouts_nest() {
        assert!(MODEL_CLIENT_TIMEOUT > MODEL_QUEUE_WAIT + MODEL_CALL_TIMEOUT);
        assert!(ANSWER_DEADLINE >= MODEL_CLIENT_TIMEOUT * 5);
        assert!(PARSER_CLIENT_TIMEOUT > PARSER_CHILD_TIMEOUT);
        assert!(LEASE_TTL > LEASE_RENEW_EVERY * 3);
        assert_eq!(backoff(0), BACKOFF_BASE);
        assert_eq!(backoff(40), MAX_BACKOFF);
    }
}
