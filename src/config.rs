//! Limits come from one file; addresses and secrets come from the environment.

use serde::Deserialize;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    pub max_file_mb: u64,
    pub max_pages: u32,
    pub max_text_mb: u64,
    pub storage_per_user_gb: u64,
    pub uploads_per_user: i32,
    pub jobs_per_user: i32,
    pub max_question_chars: usize,
    pub json_body_kb: usize,
    pub name_chars: usize,
    pub label_chars: usize,
    pub model_name_chars: usize,
    pub model_id_chars: usize,
    pub email_chars: usize,
    pub models_per_user: i64,
    pub min_model_context: i32,
    pub max_model_context: i32,
    pub upload_block_mb: usize,
    pub upload_stall_seconds: u64,
    pub upload_abandon_seconds: i32,
    pub own_model_concurrency: usize,
    pub admin_recent_seconds: i32,
    pub signin_seconds: u64,
    pub deletion_days: i32,
    pub usage_keep_days: i32,
    pub job_renew_seconds: u64,
    pub backoff_base_seconds: i32,
    pub backoff_max_seconds: i32,
    pub claim_candidates: i32,
    pub queue_hide_seconds: u32,
    pub embed_batch: i64,
    pub embed_batch_seconds: u64,
    pub model_probe_seconds: u64,
    pub db_connections_auth: u32,
    pub db_connections_admin: u32,
    pub db_connections_api: u32,
    pub db_connections_gateway: u32,
    pub db_connections_worker: u32,
    pub db_connections_maintenance: u32,
    pub db_connections_migrate: u32,
    pub request_id_min_chars: usize,
    pub request_id_max_chars: usize,
    pub temporary_password_chars: usize,
    pub file_poll_seconds: u64,
    pub worker_idle_seconds: u64,
    pub stream_keepalive_seconds: u64,
    pub db_acquire_seconds: u64,
    pub provider_call_seconds: u64,
    pub model_probe_tokens: u32,
    pub model_reply_max_mb: usize,
    pub reasoning_headroom_tokens: u32,
    pub search_candidates: i64,
    pub search_keep: usize,
    pub rrf_k: f64,
    pub keyword_terms: usize,
    pub chunk_target_tokens: usize,
    pub chunk_max_tokens: usize,
    pub flag_min_chars: usize,
    pub flag_unreadable_percent: usize,
    pub flag_image_percent: f32,
    pub framing_tokens: usize,
    pub min_passage_tokens: usize,
    pub draft_max_tokens: u32,
    pub verify_max_tokens: u32,
    pub max_claims: usize,
    pub max_citations: usize,
    pub max_claim_chars: usize,
    pub history_messages: i64,
    pub history_chars: usize,
    pub title_chars: usize,
    pub quote_short_chars: usize,
    pub quote_word_letters: usize,
    pub quote_max_chars: usize,
    pub quote_min_alphanumeric: usize,
    pub internal_body_mb: usize,
    pub shared_model_concurrency: usize,
    pub shared_tokens_per_5h: i64,
    pub shared_tokens_per_day: i64,
    pub session_days: u32,
    pub answer_seconds: u64,
    pub model_call_seconds: u64,
    pub model_wait_seconds: u64,
    pub embed_query_seconds: u64,
    pub parse_seconds: u64,
    pub parser_grace_seconds: u64,
    pub parse_memory_mb: u64,
    pub job_lease_seconds: i32,
    pub job_max_failures: i32,
    pub min_similarity: f64,
    pub embed_query_prefix: String,
    pub embed_document_prefix: String,
    pub blocked_ranges: Vec<String>,
}

impl Limits {
    /// The built-in defaults are the file in the repository.
    #[expect(clippy::expect_used, reason = "the file ships with the binary, and a test parses it")]
    pub fn defaults() -> Self {
        toml::from_str::<Self>(include_str!("../config/yournotes.toml")).expect("the shipped config parses").checked()
    }

    #[expect(clippy::panic, reason = "a service that cannot read its configuration must not start")]
    pub fn load() -> Self {
        match std::env::var("YN_CONFIG") {
            Ok(path) => {
                let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {path}: {e}"));
                toml::from_str(&text).unwrap_or_else(|e| panic!("bad config {path}: {e}"))
            }
            Err(_) => Self::defaults(),
        }
        .checked()
    }

    /// Refuses combinations that cannot work, at startup, saying which.
    fn checked(self) -> Self {
        let rules = [
            (
                self.job_renew_seconds < self.job_lease_seconds as u64,
                "job_renew_seconds must be less than job_lease_seconds",
            ),
            (self.chunk_target_tokens <= self.chunk_max_tokens, "chunk_target_tokens must not pass chunk_max_tokens"),
            (self.min_model_context <= self.max_model_context, "min_model_context must not pass max_model_context"),
            (
                self.request_id_min_chars <= self.request_id_max_chars,
                "request_id_min_chars must not pass request_id_max_chars",
            ),
            (
                self.backoff_base_seconds <= self.backoff_max_seconds,
                "backoff_base_seconds must not pass backoff_max_seconds",
            ),
            // A new token is 64 hex characters.
            ((1..=64).contains(&self.temporary_password_chars), "temporary_password_chars must be 1 to 64"),
            (self.model_call_seconds <= self.answer_seconds, "model_call_seconds must fit within answer_seconds"),
            (
                self.upload_stall_seconds < self.upload_abandon_seconds as u64,
                "upload_stall_seconds must be less than upload_abandon_seconds",
            ),
        ];
        for (ok, message) in rules {
            assert!(ok, "bad configuration: {message}");
        }
        self
    }

    pub fn json_body_bytes(&self) -> usize {
        self.json_body_kb * 1024
    }

    pub fn upload_block_bytes(&self) -> usize {
        self.upload_block_mb * 1024 * 1024
    }

    pub fn model_reply_max_bytes(&self) -> usize {
        self.model_reply_max_mb * 1024 * 1024
    }

    pub fn max_file_bytes(&self) -> u64 {
        self.max_file_mb * 1024 * 1024
    }
}

/// An environment variable, or the contents of the file named by `<NAME>_FILE`.
#[expect(clippy::panic, reason = "a secret that is named but unreadable is a deployment mistake; stop at startup")]
pub fn env_opt(name: &str) -> Option<String> {
    if let Ok(path) = std::env::var(format!("{name}_FILE")) {
        let value = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {path} for {name}: {e}"));
        return Some(value.trim().to_owned()).filter(|v| !v.is_empty());
    }
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

#[expect(clippy::panic, reason = "a missing setting is a deployment mistake; stop at startup")]
pub fn env(name: &str) -> String {
    env_opt(name).unwrap_or_else(|| panic!("{name} is not set"))
}

pub fn env_or(name: &str, default: &str) -> String {
    env_opt(name).unwrap_or_else(|| default.to_owned())
}
