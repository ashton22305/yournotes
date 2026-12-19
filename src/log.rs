//! One JSON line per event on standard output. Never document text, questions, answers, tokens or
//! keys: callers pass ids, counts and timings only.

use serde_json::{Map, Value};
use std::sync::OnceLock;

static SERVICE: OnceLock<&str> = OnceLock::new();

tokio::task_local! {
    pub static REQUEST_ID: String;
}

pub fn init(service: &'static str) {
    let _ = SERVICE.set(service);
}

/// The id of the request or job being handled, or empty.
pub fn request_id() -> String {
    REQUEST_ID.try_with(Clone::clone).unwrap_or_default()
}

fn write(level: &str, event: &str, fields: Value) {
    let mut line = Map::new();
    let now = time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default();
    line.insert("time".into(), now.into());
    line.insert("level".into(), level.into());
    line.insert("service".into(), (*SERVICE.get().unwrap_or(&"yournotes")).into());
    line.insert("event".into(), event.into());
    line.insert("request_id".into(), request_id().into());
    if let Value::Object(extra) = fields {
        line.extend(extra);
    }
    println!("{}", Value::Object(line));
}

pub fn info(event: &str, fields: Value) {
    write("info", event, fields);
}

pub fn error(event: &str, fields: Value) {
    write("error", event, fields);
}
