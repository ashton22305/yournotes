//! Limits come from one file; addresses and secrets come from the environment.

use serde::Deserialize;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    pub max_file_mb: u64,
    pub max_pages: u32,
    pub max_text_mb: u64,
    pub max_text_file_mb: u64,
    pub text_unit_lines: usize,
    pub office_max_entries: usize,
    pub office_max_unpacked_mb: u64,
    pub office_max_ratio: u64,
    pub max_note_chars: usize,
    pub note_body_kb: usize,
    pub note_version_keep_days: i32,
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
    pub default_model_name: String,
    pub default_model_url: String,
    pub default_model_id: String,
    pub default_model_context: i32,
    pub default_model_reasoning: bool,
    pub max_url_chars: usize,
    pub max_heading_chars: usize,
    pub max_tag_kb: usize,
    pub fetch_seconds: u64,
    pub fetch_max_redirects: usize,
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
    pub picture_image_percent: f32,
    pub picture_min_shapes: usize,
    pub picture_side_px: u32,
    pub picture_jpeg_quality: u8,
    pub max_pictures_per_file: usize,
    pub render_seconds: u64,
    pub picture_total_mb: u64,
    pub pictures_per_claim: usize,
    pub picture_timeouts: i32,
    pub picture_failure_run: usize,
    pub picture_refusals: i32,
    pub picture_store_seconds: i32,
    pub max_image_mb: u64,
    pub max_image_side_px: u32,
    pub picture_read_max_tokens: u32,
    pub picture_call_seconds: u64,
    pub picture_tokens: usize,
    pub answer_pictures: usize,
    pub answer_pictures_mb: usize,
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
    pub quiz_default_questions: i32,
    pub quiz_max_questions: i32,
    pub quiz_options: usize,
    pub quiz_questions_per_call: usize,
    pub quiz_draft_max_tokens: u32,
    pub quiz_duplicate_share: f64,
    pub quiz_passage_tokens: usize,
    pub quiz_deadline_seconds: u64,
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
    pub job_model_call_seconds: u64,
    pub model_wait_seconds: u64,
    pub model_retry_seconds: u64,
    pub embed_query_seconds: u64,
    pub parse_seconds: u64,
    pub parser_grace_seconds: u64,
    pub parse_memory_mb: u64,
    pub job_lease_seconds: i32,
    pub job_max_failures: i32,
    pub embed_query_prefix: String,
    pub embed_document_prefix: String,
    pub blocked_ranges: Vec<String>,
}

/// A setting that is missing or cannot be used. A service that meets one does not start.
#[derive(Debug)]
pub struct ConfigError(String);

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConfigError {}

impl From<ConfigError> for crate::error::Error {
    fn from(e: ConfigError) -> Self {
        Self::internal(e.0)
    }
}

impl ConfigError {
    fn new(message: String) -> Self {
        Self(message)
    }
}

impl Limits {
    /// The built-in defaults are the file in the repository.
    pub fn defaults() -> Result<Self, ConfigError> {
        let shipped: Self = toml::from_str(include_str!("../../../config/yournotes.toml"))
            .map_err(|e| ConfigError::new(format!("the shipped config: {e}")))?;
        shipped.checked()
    }

    pub fn load() -> Result<Self, ConfigError> {
        match std::env::var("YN_CONFIG") {
            Ok(path) => Self::from_file(&path),
            Err(_) => Self::defaults(),
        }
    }

    fn from_file(path: &str) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|e| ConfigError::new(format!("cannot read {path}: {e}")))?;
        let file: Self = toml::from_str(&text).map_err(|e| ConfigError::new(format!("bad config {path}: {e}")))?;
        file.checked()
    }

    /// Refuses combinations that cannot work, at startup, saying which.
    fn checked(self) -> Result<Self, ConfigError> {
        let rules = self.size_rules().into_iter().chain(self.time_rules());
        match rules.into_iter().find(|(ok, _)| !ok) {
            Some((_, message)) => Err(ConfigError::new(format!("bad configuration: {message}"))),
            None => Ok(self),
        }
    }

    fn size_rules(&self) -> [(bool, &'static str); 4] {
        [
            (self.chunk_target_tokens <= self.chunk_max_tokens, "chunk_target_tokens must not pass chunk_max_tokens"),
            (self.min_model_context <= self.max_model_context, "min_model_context must not pass max_model_context"),
            (
                self.request_id_min_chars <= self.request_id_max_chars,
                "request_id_min_chars must not pass request_id_max_chars",
            ),
            // A new token is 64 hex characters.
            ((1..=64).contains(&self.temporary_password_chars), "temporary_password_chars must be 1 to 64"),
        ]
    }

    fn time_rules(&self) -> [(bool, &'static str); 4] {
        [
            (
                self.job_renew_seconds < self.job_lease_seconds as u64,
                "job_renew_seconds must be less than job_lease_seconds",
            ),
            (
                self.backoff_base_seconds <= self.backoff_max_seconds,
                "backoff_base_seconds must not pass backoff_max_seconds",
            ),
            (
                self.model_call_seconds.max(self.picture_call_seconds) <= self.answer_seconds,
                "model_call_seconds and picture_call_seconds must fit within answer_seconds",
            ),
            (
                self.upload_stall_seconds < self.upload_abandon_seconds as u64,
                "upload_stall_seconds must be less than upload_abandon_seconds",
            ),
        ]
    }

    pub fn json_body_bytes(&self) -> usize {
        self.json_body_kb * 1024
    }

    pub fn upload_block_bytes(&self) -> usize {
        self.upload_block_mb * 1024 * 1024
    }

    pub fn note_body_bytes(&self) -> usize {
        self.note_body_kb * 1024
    }

    pub fn max_tag_bytes(&self) -> usize {
        self.max_tag_kb * 1024
    }

    pub fn max_text_file_bytes(&self) -> u64 {
        self.max_text_file_mb * 1024 * 1024
    }

    pub fn model_reply_max_bytes(&self) -> usize {
        self.model_reply_max_mb * 1024 * 1024
    }

    pub fn max_file_bytes(&self) -> u64 {
        self.max_file_mb * 1024 * 1024
    }

    pub fn max_image_bytes(&self) -> u64 {
        self.max_image_mb * 1024 * 1024
    }

    pub fn answer_pictures_bytes(&self) -> usize {
        self.answer_pictures_mb * 1024 * 1024
    }
}

/// An environment variable, or the contents of the file named by `<NAME>_FILE`.
pub fn env_opt(name: &str) -> Result<Option<String>, ConfigError> {
    let Ok(path) = std::env::var(format!("{name}_FILE")) else {
        return Ok(std::env::var(name).ok().filter(|v| !v.is_empty()));
    };
    let value =
        std::fs::read_to_string(&path).map_err(|e| ConfigError::new(format!("cannot read {path} for {name}: {e}")))?;
    Ok(Some(value.trim().to_owned()).filter(|v| !v.is_empty()))
}

pub fn env(name: &str) -> Result<String, ConfigError> {
    env_opt(name)?.ok_or_else(|| ConfigError::new(format!("{name} is not set")))
}

pub fn env_or(name: &str, default: &str) -> Result<String, ConfigError> {
    Ok(env_opt(name)?.unwrap_or_else(|| default.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str, text: &str) -> String {
        let path = std::env::temp_dir().join(format!("yournotes-{}-{name}", std::process::id()));
        std::fs::write(&path, text).unwrap();
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn a_config_error_says_what_is_wrong_and_becomes_an_internal_error() {
        let e = ConfigError::new("X is not set".into());
        assert_eq!(e.to_string(), "X is not set");
        let e = crate::error::Error::from(e);
        assert_eq!(e.code, crate::error::Code::Internal);
        assert_eq!(e.status(), 500);
    }

    #[test]
    fn settings_come_from_the_environment_or_the_default() {
        assert!(env("PATH").unwrap().contains('/'));
        assert!(env_opt("YN_SURELY_NOT_SET").unwrap().is_none());
        assert_eq!(env_or("YN_SURELY_NOT_SET", "fallback").unwrap(), "fallback");
        assert!(env_or("PATH", "fallback").unwrap().contains('/'));
        assert!(env("YN_SURELY_NOT_SET").unwrap_err().to_string().contains("YN_SURELY_NOT_SET is not set"));
    }

    #[test]
    fn a_config_file_is_read_checked_and_named_when_it_is_wrong() {
        let shipped = include_str!("../../../config/yournotes.toml");
        let good = scratch("good.toml", shipped);
        assert!(Limits::from_file(&good).is_ok());
        let broken = scratch("broken.toml", "this is not = = toml");
        assert!(Limits::from_file(&broken).unwrap_err().to_string().contains("bad config"));
        let missing = Limits::from_file("/nonexistent/yournotes.toml").unwrap_err().to_string();
        assert!(missing.contains("cannot read /nonexistent/yournotes.toml"));
        for path in [good, broken] {
            std::fs::remove_file(path).ok();
        }
    }

    #[test]
    fn the_shipped_config_is_the_default() {
        assert!(Limits::defaults().is_ok());
        if std::env::var("YN_CONFIG").is_err() {
            assert!(Limits::load().is_ok());
        }
    }
}
