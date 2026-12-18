//! Numbers from docs/DESIGN.md that more than one component must agree on.

use std::time::Duration;

pub const MAX_FILE_BYTES: usize = 100 * 1024 * 1024;
pub const MAX_PAGES: usize = 1000;
pub const BLOB_PART_BYTES: usize = 1024 * 1024;

pub const CHUNK_TARGET_TOKENS: usize = 350;
pub const CHUNK_MAX_TOKENS: usize = 500;

pub const EMBEDDING_DIMENSIONS: usize = 768;
pub const EMBEDDING_MODEL: &str = "nomic-embed-text-v1.5.Q8_0";
pub const EMBED_BATCH: usize = 16;

pub const SEARCH_CANDIDATES: u32 = 30;
pub const RRF_K: f64 = 60.0;
pub const RETRIEVE_KEEP: usize = 8;
/// Starting value, to be tuned by the eval set. Deliberately loose.
pub const GATE_MIN_SIMILARITY: f32 = 0.35;

pub const MIN_QUOTE_CHARS: usize = 15;
pub const MAX_QUESTION_CHARS: usize = 4000;
pub const MIN_CONTEXT_TOKENS: u32 = 4096;
pub const VERIFY_MAX_TOKENS: u32 = 400;

pub const SESSION_TTL: Duration = Duration::from_secs(30 * 24 * 60 * 60);
pub const INVITE_TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);
pub const MIN_PASSWORD_CHARS: usize = 10;
pub const SESSION_COOKIE: &str = "__Host-session";

pub const LEASE_RENEW_EVERY: Duration = Duration::from_secs(30);
pub const MAX_BACKOFF: Duration = Duration::from_secs(300);
pub const MODEL_TIMEOUT: Duration = Duration::from_secs(180);

/// Tokenizer-free estimate that errs high, since every endpoint tokenizes differently.
pub fn estimate_tokens(text: &str) -> usize {
    text.len().div_ceil(3)
}
