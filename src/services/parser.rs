//! File bytes to text by page. No credentials, database or network route out. Each file is read in
//! a child process with memory and time limits, so a bad file cannot take the service down.

use crate::error::{Error, Result};
use crate::parsing::{Page, Parsed};
use axum::extract::{DefaultBodyLimit, State};
use axum::routing::post;
use axum::{Json, Router};
use bytes::Bytes;
use pdfium_render::prelude::*;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

/// When a page is flagged as possibly holding more than its text.
#[derive(Clone, Copy)]
pub struct Flags {
    pub min_chars: usize,
    pub unreadable_percent: usize,
    pub image_percent: f32,
}

pub struct Parser {
    pub timeout: Duration,
    pub memory_mb: u64,
    pub max_pages: u32,
    pub max_text_bytes: u64,
    pub flags: Flags,
    pub max_file_bytes: usize,
    /// One file at a time keeps memory bounded.
    pub slot: tokio::sync::Semaphore,
}

pub fn router(state: Arc<Parser>) -> Router {
    let limit = state.max_file_bytes;
    Router::new().route("/parse", post(parse).layer(DefaultBodyLimit::max(limit))).with_state(state)
}

/// The child crashed, ran out of memory or time, or said nothing on this file: the file's fault,
/// final, in a student's words. (Waiting for the parser's one slot is not.)
fn file_failed(detail: &str) -> Error {
    let mut e = Error::invalid("This file couldn't be processed. Try uploading it again.");
    e.detail = detail.into();
    e
}

async fn parse(State(app): State<Arc<Parser>>, file: Bytes) -> Result<Json<Parsed>> {
    let _slot = app.slot.acquire().await.map_err(Error::internal)?;
    let own = std::env::current_exe().map_err(Error::internal)?;
    // prlimit sets the address-space limit, then runs this program in child mode.
    let mut child = tokio::process::Command::new("prlimit")
        .arg(format!("--as={}", app.memory_mb * 1024 * 1024))
        .arg("--")
        .arg(own)
        .args([
            "child".to_owned(),
            app.max_pages.to_string(),
            app.max_text_bytes.to_string(),
            app.flags.min_chars.to_string(),
            app.flags.unreadable_percent.to_string(),
            app.flags.image_percent.to_string(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env_clear()
        .envs(std::env::var("PDFIUM_DIR").map(|d| ("PDFIUM_DIR", d)))
        .kill_on_drop(true)
        .spawn()
        .map_err(Error::internal)?;
    let mut stdin = child.stdin.take().ok_or_else(|| Error::internal("no stdin"))?;
    let run = async {
        stdin.write_all(&file).await?;
        drop(stdin);
        child.wait_with_output().await
    };
    let output = tokio::time::timeout(app.timeout, run)
        .await
        .map_err(|_| file_failed("parsing took too long"))?
        .map_err(Error::internal)?;
    if !output.status.success() {
        return Err(file_failed(&format!("the parser child ended with {}", output.status)));
    }
    match serde_json::from_slice::<std::result::Result<Parsed, String>>(&output.stdout) {
        Ok(Ok(parsed)) => Ok(Json(parsed)),
        Ok(Err(reason)) => Err(Error::invalid(reason)),
        Err(_) => Err(file_failed("the parser child wrote nothing usable")),
    }
}

/// Runs in the child. `Err` is a reason about the file, in a student's words.
#[expect(
    clippy::expect_used,
    reason = "the child cannot work without the library; its crash is reported as a failed file"
)]
pub fn read_pdf(
    bytes: &[u8],
    max_pages: u32,
    max_text_bytes: u64,
    flags: Flags,
) -> std::result::Result<Parsed, String> {
    let dir = std::env::var("PDFIUM_DIR").unwrap_or_else(|_| "/usr/local/lib".into());
    let bindings = Pdfium::bind_to_library(Pdfium::pdfium_platform_library_name_at_path(&dir))
        .expect("the PDFium library is installed");
    let pdfium = Pdfium::new(bindings);
    let document = pdfium
        .load_pdf_from_byte_slice(bytes, None)
        .map_err(|_| "This PDF couldn't be opened. It may be damaged or password-protected.".to_owned())?;
    let count = document.pages().len();
    if count as u32 > max_pages {
        return Err(format!("This PDF has more than {max_pages} pages."));
    }
    let mut pages = vec![];
    let mut total = 0u64;
    for page in document.pages().iter() {
        let raw = page.text().map(|t| t.all()).unwrap_or_default();
        // NUL cannot be stored, and \r\n is one line break.
        let text = raw.replace('\0', "").replace("\r\n", "\n").replace('\r', "\n");
        total += text.len() as u64;
        if total > max_text_bytes {
            return Err("This PDF holds too much text.".to_owned());
        }
        let area = page.width().value * page.height().value;
        let large_image = page.objects().iter().any(|object| {
            object.as_image_object().is_some()
                && object
                    .bounds()
                    .is_ok_and(|b| b.width().value * b.height().value > area * flags.image_percent / 100.0)
        });
        let chars = text.chars().count();
        let unreadable = text.chars().filter(|&c| c == '\u{fffd}' || ('\u{e000}'..='\u{f8ff}').contains(&c)).count();
        let flagged = chars < flags.min_chars || unreadable * 100 > chars * flags.unreadable_percent || large_image;
        pages.push(Page { text, flagged });
    }
    Ok(Parsed { producer: "pdfium".into(), pages })
}
