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
    pub shared_model_concurrency: usize,
    pub shared_tokens_per_5h: i64,
    pub shared_tokens_per_day: i64,
    pub session_days: u32,
    pub answer_seconds: u64,
    pub model_call_seconds: u64,
    pub model_wait_seconds: u64,
    pub embed_query_seconds: u64,
    pub parse_seconds: u64,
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
    pub fn defaults() -> Self {
        toml::from_str(include_str!("../config/yournotes.toml")).expect("the shipped config parses")
    }

    pub fn load() -> Self {
        match std::env::var("YN_CONFIG") {
            Ok(path) => {
                let text = std::fs::read_to_string(&path)
                    .unwrap_or_else(|e| panic!("cannot read {path}: {e}"));
                toml::from_str(&text).unwrap_or_else(|e| panic!("bad config {path}: {e}"))
            }
            Err(_) => Self::defaults(),
        }
    }

    pub fn max_file_bytes(&self) -> u64 {
        self.max_file_mb * 1024 * 1024
    }
}

/// An environment variable, or the contents of the file named by `<NAME>_FILE`.
pub fn env_opt(name: &str) -> Option<String> {
    if let Ok(path) = std::env::var(format!("{name}_FILE")) {
        let value = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("cannot read {path} for {name}: {e}"));
        return Some(value.trim().to_owned()).filter(|v| !v.is_empty());
    }
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

pub fn env(name: &str) -> String {
    env_opt(name).unwrap_or_else(|| panic!("{name} is not set"))
}

pub fn env_or(name: &str, default: &str) -> String {
    env_opt(name).unwrap_or_else(|| default.to_owned())
}
