//! File bytes to text by page. No credentials, database or network route out. Each file is read in
//! a child process with memory and time limits, so a bad file cannot take the service down.

use crate::error::{Error, Result};
use crate::location::{Location, Unit};
use crate::parsing::Parsed;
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

fn child_args(app: &Parser) -> [String; 6] {
    [
        "child".to_owned(),
        app.max_pages.to_string(),
        app.max_text_bytes.to_string(),
        app.flags.min_chars.to_string(),
        app.flags.unreadable_percent.to_string(),
        app.flags.image_percent.to_string(),
    ]
}

/// Runs this program in child mode, under an address-space limit set by prlimit.
fn spawn_child(app: &Parser) -> Result<tokio::process::Child> {
    let own = std::env::current_exe().map_err(Error::internal)?;
    tokio::process::Command::new("prlimit")
        .arg(format!("--as={}", app.memory_mb * 1024 * 1024))
        .arg("--")
        .arg(own)
        .args(child_args(app))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env_clear()
        .envs(std::env::var("PDFIUM_DIR").map(|d| ("PDFIUM_DIR", d)))
        .kill_on_drop(true)
        .spawn()
        .map_err(Error::internal)
}

async fn feed(mut child: tokio::process::Child, file: &[u8]) -> Result<std::process::Output> {
    let mut stdin = child.stdin.take().ok_or_else(|| Error::internal("no stdin"))?;
    stdin.write_all(file).await.map_err(Error::internal)?;
    drop(stdin);
    child.wait_with_output().await.map_err(Error::internal)
}

fn answer_of(output: &std::process::Output) -> Result<Parsed> {
    if !output.status.success() {
        return Err(file_failed(&format!("the parser child ended with {}", output.status)));
    }
    match serde_json::from_slice::<std::result::Result<Parsed, String>>(&output.stdout) {
        Ok(Ok(parsed)) => Ok(parsed),
        Ok(Err(reason)) => Err(Error::invalid(reason)),
        Err(_) => Err(file_failed("the parser child wrote nothing usable")),
    }
}

async fn parse(State(app): State<Arc<Parser>>, file: Bytes) -> Result<Json<Parsed>> {
    let _slot = app.slot.acquire().await.map_err(Error::internal)?;
    let child = spawn_child(&app)?;
    let output = tokio::time::timeout(app.timeout, feed(child, &file))
        .await
        .map_err(|_| file_failed("parsing took too long"))??;
    Ok(Json(answer_of(&output)?))
}

const FAILED: &str = "This file couldn't be processed. Try uploading it again.";
const UNREADABLE: &str = "This PDF couldn't be opened. It may be damaged or password-protected.";

/// The PDFium library, which the child cannot work without: its failure is reported as a failed file.
fn bind() -> std::result::Result<Pdfium, String> {
    let dir = std::env::var("PDFIUM_DIR").unwrap_or_else(|_| "/usr/local/lib".into());
    let library = Pdfium::pdfium_platform_library_name_at_path(&dir);
    let bindings = Pdfium::bind_to_library(library).map_err(|_| FAILED.to_owned())?;
    Ok(Pdfium::new(bindings))
}

fn has_large_image(page: &PdfPage, image_percent: f32) -> bool {
    let area = page.width().value * page.height().value;
    let large = |object: &PdfPageObject| {
        let bounds = object.bounds();
        bounds.is_ok_and(|b| b.width().value * b.height().value > area * image_percent / 100.0)
    };
    page.objects().iter().any(|object| object.as_image_object().is_some() && large(&object))
}

fn read_page(number: u32, page: &PdfPage, flags: Flags) -> Unit {
    let raw = page.text().map(|t| t.all()).unwrap_or_default();
    // NUL cannot be stored, and \r\n is one line break.
    let text = raw.replace('\0', "").replace("\r\n", "\n").replace('\r', "\n");
    let chars = text.chars().count();
    let unreadable = text.chars().filter(|&c| c == '\u{fffd}' || ('\u{e000}'..='\u{f8ff}').contains(&c)).count();
    let few = chars < flags.min_chars || unreadable * 100 > chars * flags.unreadable_percent;
    let flagged = few || has_large_image(page, flags.image_percent);
    Unit { location: Location::Page { page: number }, text, flagged }
}

/// Runs in the child. `Err` is a reason about the file, in a student's words.
pub fn read_pdf(
    bytes: &[u8],
    max_pages: u32,
    max_text_bytes: u64,
    flags: Flags,
) -> std::result::Result<Parsed, String> {
    let pdfium = bind()?;
    let document = pdfium.load_pdf_from_byte_slice(bytes, None).map_err(|_| UNREADABLE.to_owned())?;
    if document.pages().len() as u32 > max_pages {
        return Err(format!("This PDF has more than {max_pages} pages."));
    }
    let (mut units, mut total) = (vec![], 0u64);
    for (number, page) in (1..).zip(document.pages().iter()) {
        let page = read_page(number, &page, flags);
        total += page.text.len() as u64;
        if total > max_text_bytes {
            return Err("This PDF holds too much text.".to_owned());
        }
        units.push(page);
    }
    Ok(Parsed { producer: "pdfium".into(), units })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Code;
    use std::os::unix::process::ExitStatusExt;
    use std::process::{ExitStatus, Output};

    fn output(code: i32, stdout: &str) -> Output {
        Output { status: ExitStatus::from_raw(code << 8), stdout: stdout.as_bytes().to_vec(), stderr: Vec::new() }
    }

    fn parser() -> Parser {
        Parser {
            timeout: Duration::from_secs(1),
            memory_mb: 64,
            max_pages: 7,
            max_text_bytes: 900,
            flags: Flags { min_chars: 5, unreadable_percent: 40, image_percent: 12.5 },
            max_file_bytes: 1000,
            slot: tokio::sync::Semaphore::new(1),
        }
    }

    #[test]
    fn the_child_is_told_its_limits_in_order() {
        assert_eq!(child_args(&parser()), ["child", "7", "900", "5", "40", "12.5"]);
    }

    #[test]
    fn a_failed_file_is_the_files_fault_and_keeps_the_detail_for_the_log() {
        let e = file_failed("it crashed");
        assert_eq!(e.code, Code::Invalid);
        assert_eq!(e.detail, "it crashed");
    }

    #[test]
    fn the_childs_answer_is_read_or_blamed_on_the_file() {
        let good = serde_json::to_string(&Ok::<_, String>(Parsed { producer: "p".into(), units: Vec::new() })).unwrap();
        assert_eq!(answer_of(&output(0, &good)).unwrap().producer, "p");
        let reason = serde_json::to_string(&Err::<Parsed, _>("too many pages".to_owned())).unwrap();
        assert_eq!(answer_of(&output(0, &reason)).err().unwrap().code, Code::Invalid);
        assert_eq!(answer_of(&output(0, "garbage")).err().unwrap().detail, "the parser child wrote nothing usable");
        assert!(answer_of(&output(1, &good)).err().unwrap().detail.contains("ended with"));
    }

    #[tokio::test]
    async fn a_file_is_fed_to_the_child_and_its_output_comes_back() {
        let cat = tokio::process::Command::new("cat").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let out = feed(cat, b"some bytes").await.unwrap();
        assert_eq!(out.stdout, b"some bytes");
    }

    #[tokio::test]
    async fn the_child_starts_under_a_memory_limit() {
        let mut child = spawn_child(&parser()).unwrap();
        assert!(child.stdin.take().is_some());
        child.kill().await.unwrap();
    }
}
