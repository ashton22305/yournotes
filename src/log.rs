//! One JSON line per event on standard output. Never document text, questions, answers, tokens or
//! keys: callers pass ids, counts and timings only.

use serde_json::{Map, Value};
use std::io::Write;
use std::sync::OnceLock;

static SERVICE: OnceLock<&str> = OnceLock::new();

tokio::task_local! {
    pub static REQUEST_ID: String;
    /// The account a request is for, once a service has learnt it from the database.
    pub static ACCOUNT: std::cell::Cell<Option<uuid::Uuid>>;
}

/// Says which account the current request is for, so its log lines carry the id.
pub fn set_account(id: uuid::Uuid) {
    ACCOUNT.try_with(|a| a.set(Some(id))).ok();
}

pub fn account() -> Option<uuid::Uuid> {
    ACCOUNT.try_with(std::cell::Cell::get).ok().flatten()
}

/// `work` with this request's id and account in its log lines, for a task of its own.
pub fn scoped<F: Future>(work: F) -> impl Future<Output = F::Output> {
    let (request_id, account) = (request_id(), account());
    REQUEST_ID.scope(request_id, ACCOUNT.scope(std::cell::Cell::new(account), work))
}

/// Runs `work` in a task of its own, which goes on if the caller is dropped. An account learnt in it
/// is the caller's too.
pub async fn detached<F>(work: F) -> Result<F::Output, tokio::task::JoinError>
where
    F: Future + Send + 'static,
    F::Output: Send,
{
    let task = tokio::spawn(scoped(async { (work.await, account()) }));
    let (output, learnt) = task.await?;
    if let Some(id) = learnt {
        set_account(id);
    }
    Ok(output)
}

pub fn init(service: &'static str) {
    SERVICE.set(service).ok();
}

/// The id of the request or job being handled, or empty.
pub fn request_id() -> String {
    REQUEST_ID.try_with(Clone::clone).unwrap_or_default()
}

fn write(level: &str, event: &str, fields: Value) {
    let mut line = Map::new();
    let now =
        time::OffsetDateTime::now_utc().format(&time::format_description::well_known::Rfc3339).unwrap_or_default();
    line.insert("time".into(), now.into());
    line.insert("level".into(), level.into());
    line.insert("service".into(), (*SERVICE.get().unwrap_or(&"yournotes")).into());
    line.insert("event".into(), event.into());
    line.insert("request_id".into(), request_id().into());
    if let Some(id) = account() {
        line.insert("account_id".into(), id.to_string().into());
    }
    if let Value::Object(extra) = fields {
        line.extend(extra);
    }
    // Standard output is where a service writes its logs.
    writeln!(std::io::stdout().lock(), "{}", Value::Object(line)).ok();
}

pub fn info(event: &str, fields: Value) {
    write("info", event, fields);
}

pub fn error(event: &str, fields: Value) {
    write("error", event, fields);
}

/// What a job is about, under the name of its kind (`file_id`, ...), and the job.
pub fn job(
    event: &str,
    about: impl Into<(&'static str, uuid::Uuid)>,
    job: uuid::Uuid,
    code: Option<crate::error::Code>,
) {
    let (name, id) = about.into();
    info(event, serde_json::json!({name: id, "job_id": job, "error_code": code}));
}

pub fn job_error(about: impl Into<(&'static str, uuid::Uuid)>, detail: &str) {
    let (name, id) = about.into();
    error("job_error", serde_json::json!({name: id, "detail": detail}));
}
