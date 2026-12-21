//! File bytes to text by unit of reading. No credentials, database or network route out. Each file is read in
//! a child process with memory and time limits, so a bad file cannot take the service down.

use crate::error::{Error, Result};
use crate::location::{Location, Unit};
use crate::parsing::{Parsed, Picture};
use crate::services::office::{self, OfficeLimits};
use crate::services::render::{self, PictureRules};
use crate::{media, units};
use axum::extract::{DefaultBodyLimit, Query, State};
use axum::routing::post;
use axum::{Json, Router};
use bytes::Bytes;
use pdfium_render::prelude::*;
use serde::{Deserialize, Serialize};
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// When a page is flagged as possibly holding more than its text.
#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct Flags {
    pub min_chars: usize,
    pub unreadable_percent: usize,
    pub image_percent: f32,
}

/// What the child needs to read a file of any kind.
#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct Rules {
    pub max_pages: u32,
    pub max_text_bytes: u64,
    pub text_unit_lines: usize,
    pub flags: Flags,
    pub office: OfficeLimits,
    pub max_heading_chars: usize,
    pub max_tag_bytes: usize,
    pub pictures: PictureRules,
}

impl Rules {
    fn page_caps(&self) -> crate::html::Caps {
        crate::html::Caps { heading_chars: self.max_heading_chars, tag_bytes: self.max_tag_bytes }
    }
}

pub struct Parser {
    pub timeout: Duration,
    /// For drawing a file's pictures, after its text is read.
    pub draw_timeout: Duration,
    pub memory_mb: u64,
    pub rules: Rules,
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

fn child_args(app: &Parser, media_type: &str) -> Result<Vec<String>> {
    let rules = serde_json::to_string(&app.rules).map_err(Error::internal)?;
    Ok(vec!["child".to_owned(), media_type.to_owned(), rules])
}

fn draw_args(app: &Parser, pages: &[u32]) -> Result<Vec<String>> {
    let rules = serde_json::to_string(&app.rules.pictures).map_err(Error::internal)?;
    let pages = serde_json::to_string(pages).map_err(Error::internal)?;
    Ok(vec!["draw".to_owned(), rules, pages])
}

/// Runs this program in child mode, under an address-space limit set by prlimit.
fn spawn_child(app: &Parser, args: Vec<String>) -> Result<tokio::process::Child> {
    let own = std::env::current_exe().map_err(Error::internal)?;
    tokio::process::Command::new("prlimit")
        .arg(format!("--as={}", app.memory_mb * 1024 * 1024))
        .arg("--")
        .arg(own)
        .args(args)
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

/// What the child wrote in the time it had, however it ended.
async fn written(mut child: tokio::process::Child, file: &[u8], within: Duration, most: u64) -> Vec<u8> {
    let mut out = vec![];
    let run = async {
        let mut stdin = child.stdin.take()?;
        stdin.write_all(file).await.ok()?;
        drop(stdin);
        child.stdout.take()?.take(most).read_to_end(&mut out).await.ok()
    };
    tokio::time::timeout(within, run).await.ok();
    out
}

/// Puts each drawn picture in its place. A line cut short is not one.
fn fill(parsed: &mut Parsed, lines: &[u8]) {
    for line in lines.split(|&b| b == b'\n') {
        let Ok(drawn) = serde_json::from_slice::<Picture>(line) else { continue };
        let place = parsed.pictures.iter_mut().find(|p| p.unit == drawn.unit && p.data.is_empty());
        if let Some(place) = place {
            *place = drawn;
        }
    }
}

/// Draws the pictures a file's text asks for. Nothing here fails the file: a picture that isn't
/// drawn, for want of time or because the drawing crashed, is left without data.
async fn draw_pictures(app: &Parser, file: &[u8], parsed: &mut Parsed) {
    let pages: Vec<u32> = parsed.pictures.iter().filter(|p| p.data.is_empty()).map(|p| p.unit).collect();
    if pages.is_empty() {
        return;
    }
    let Ok(child) = draw_args(app, &pages).and_then(|args| spawn_child(app, args)) else {
        return;
    };
    // The child keeps to the limit itself; the rest is for the JSON around each picture.
    let most = app.rules.pictures.max_total_bytes * 2;
    let lines = written(child, file, app.draw_timeout, most).await;
    fill(parsed, &lines);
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

#[derive(Deserialize)]
struct Kind {
    #[serde(rename = "type")]
    media_type: String,
}

async fn parse(State(app): State<Arc<Parser>>, Query(kind): Query<Kind>, file: Bytes) -> Result<Json<Parsed>> {
    let _slot = app.slot.acquire().await.map_err(Error::internal)?;
    let child = spawn_child(&app, child_args(&app, &kind.media_type)?)?;
    let output = tokio::time::timeout(app.timeout, feed(child, &file))
        .await
        .map_err(|_| file_failed("parsing took too long"))??;
    let mut parsed = answer_of(&output)?;
    draw_pictures(&app, &file, &mut parsed).await;
    Ok(Json(parsed))
}

/// Text and Markdown: UTF-8 cut into units.
fn read_text(media_type: &str, bytes: &[u8], rules: &Rules) -> std::result::Result<Parsed, String> {
    let text = units::decode(bytes).ok_or("This file isn't plain text. Save it as UTF-8 and try again.")?;
    let units = if media_type == media::MARKDOWN {
        units::markdown(&text, rules.max_heading_chars)
    } else {
        units::plain(&text, rules.text_unit_lines)
    };
    Ok(Parsed { producer: "text".into(), units, media_type: None, pictures: vec![] })
}

fn within_text(parsed: Parsed, max_text_bytes: u64) -> std::result::Result<Parsed, String> {
    let total: u64 = parsed.units.iter().map(|u| u.text.len() as u64).sum();
    if total > max_text_bytes {
        return Err("This file holds too much text.".to_owned());
    }
    Ok(parsed)
}

/// Runs in the child. `Err` is a reason about the file, in a student's words.
pub fn read(media_type: &str, bytes: &[u8], rules: &Rules) -> std::result::Result<Parsed, String> {
    let (media_type, charset) = media::split_charset(media_type);
    let parsed = match media_type {
        media::PDF => return read_pdf(bytes, rules),
        media::PNG | media::JPEG => read_image(media_type, bytes, &rules.pictures)?,
        media::TEXT | media::MARKDOWN => read_text(media_type, bytes, rules)?,
        media::HTML => crate::html::read(bytes, charset, rules.page_caps())?,
        office_type if media::is_office(office_type) => {
            office::read(bytes, rules.max_text_bytes, rules.max_heading_chars, rules.office)?
        }
        _ => return Err("This kind of file can't be read.".to_owned()),
    };
    within_text(parsed, rules.max_text_bytes)
}

/// An image has no text of its own: it is one page, which is its picture.
fn read_image(media_type: &str, bytes: &[u8], rules: &PictureRules) -> std::result::Result<Parsed, String> {
    let pictures = vec![render::uploaded(media_type, bytes, rules)?];
    let unit = Unit { location: Location::Page { page: 1 }, text: String::new(), flagged: true };
    Ok(Parsed { producer: "image".into(), units: vec![unit], media_type: None, pictures })
}

const FAILED: &str = "This file couldn't be processed. Try uploading it again.";
const UNREADABLE: &str = "This PDF couldn't be opened. It may be damaged or password-protected.";

/// The PDFium library, which the child cannot work without: its failure is reported as a failed file.
/// It can be bound only once in a process.
fn bind() -> std::result::Result<&'static Pdfium, String> {
    static PDFIUM: OnceLock<Option<Pdfium>> = OnceLock::new();
    let load = || {
        let dir = std::env::var("PDFIUM_DIR").unwrap_or_else(|_| "/usr/local/lib".into());
        let library = Pdfium::pdfium_platform_library_name_at_path(&dir);
        Pdfium::bind_to_library(library).ok().map(Pdfium::new)
    };
    PDFIUM.get_or_init(load).as_ref().ok_or_else(|| FAILED.to_owned())
}

pub(super) fn open(bytes: &[u8]) -> std::result::Result<PdfDocument<'_>, String> {
    bind()?.load_pdf_from_byte_slice(bytes, None).map_err(|_| UNREADABLE.to_owned())
}

pub(super) fn has_large_image(page: &PdfPage, image_percent: f32) -> bool {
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

/// A page is pictured when its text does not say all it holds. A blank page has nothing to say.
fn wants_picture(page: &PdfPage, unit: &Unit, rules: &PictureRules) -> bool {
    !page.objects().is_empty() && (unit.flagged || render::is_visual(page, rules))
}

/// What has been read of a PDF so far.
#[derive(Default)]
struct PagesRead {
    units: Vec<Unit>,
    pictures: Vec<Picture>,
    text_bytes: u64,
}

impl PagesRead {
    fn add(&mut self, number: u32, page: &PdfPage, rules: &Rules) -> std::result::Result<(), String> {
        let unit = read_page(number, page, rules.flags);
        self.text_bytes += unit.text.len() as u64;
        if self.text_bytes > rules.max_text_bytes {
            return Err("This PDF holds too much text.".to_owned());
        }
        if wants_picture(page, &unit, &rules.pictures) {
            self.pictures.push(render::wanted(number));
        }
        self.units.push(unit);
        Ok(())
    }
}

/// Runs in the child. `Err` is a reason about the file, in a student's words.
pub fn read_pdf(bytes: &[u8], rules: &Rules) -> std::result::Result<Parsed, String> {
    let document = open(bytes)?;
    let max_pages = rules.max_pages;
    if document.pages().len() as u32 > max_pages {
        return Err(format!("This PDF has more than {max_pages} pages."));
    }
    let mut read = PagesRead::default();
    for (number, page) in (1..).zip(document.pages().iter()) {
        read.add(number, &page, rules)?;
    }
    Ok(Parsed { producer: "pdfium".into(), units: read.units, media_type: None, pictures: read.pictures })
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

    fn rules() -> Rules {
        Rules {
            max_pages: 7,
            max_text_bytes: 12,
            text_unit_lines: 2,
            flags: Flags { min_chars: 5, unreadable_percent: 40, image_percent: 12.5 },
            office: OfficeLimits { max_entries: 9, max_unpacked_bytes: 900, max_ratio: 50 },
            max_heading_chars: 8,
            max_tag_bytes: 600,
            pictures: PictureRules {
                image_percent: 5.0,
                min_shapes: 25,
                side_px: 100,
                jpeg_quality: 80,
                max_per_file: 2,
                max_image_side_px: 30,
                max_total_bytes: 1000,
            },
        }
    }

    fn parser() -> Parser {
        Parser {
            draw_timeout: Duration::from_secs(1),
            timeout: Duration::from_secs(1),
            memory_mb: 64,
            rules: rules(),
            max_file_bytes: 1000,
            slot: tokio::sync::Semaphore::new(1),
        }
    }

    #[test]
    fn the_child_is_told_the_type_and_the_rules() {
        let args = child_args(&parser(), media::TEXT).unwrap();
        let [mode, kind, json] = args.as_slice() else { panic!("{args:?}") };
        assert_eq!((mode.as_str(), kind.as_str()), ("child", "text/plain"));
        let told: Rules = serde_json::from_str(json).unwrap();
        assert_eq!((told.max_pages, told.office.max_entries), (7, 9));
    }

    #[test]
    fn text_and_markdown_are_cut_into_units_and_held_to_the_text_limit() {
        let lines = read(media::TEXT, b"a\nb\nc\n", &rules()).unwrap();
        assert_eq!((lines.producer.as_str(), lines.units.len()), ("text", 2));
        let sections = read(media::MARKDOWN, b"# A\nb\n# C\n", &rules()).unwrap();
        assert_eq!(sections.units[1].location, Location::Section { heading: Some("C".into()), paragraph: 1 });
        let refused = |kind: &str, bytes: &[u8]| read(kind, bytes, &rules()).err().unwrap();
        assert!(refused(media::TEXT, b"a\0b").contains("isn't plain text"));
        assert!(refused(media::TEXT, b"much too long a text").contains("too much text"));
        assert!(refused("image/gif", b"x").contains("can't be read"));
        assert!(refused(media::ZIP, b"x").contains("isn't a Word"));
        assert!(refused(media::PNG, b"x").contains("image couldn't be opened"));
    }

    #[test]
    fn a_failed_file_is_the_files_fault_and_keeps_the_detail_for_the_log() {
        let e = file_failed("it crashed");
        assert_eq!(e.code, Code::Invalid);
        assert_eq!(e.detail, "it crashed");
    }

    #[test]
    fn the_childs_answer_is_read_or_blamed_on_the_file() {
        let good = serde_json::to_string(&Ok::<_, String>(Parsed {
            producer: "p".into(),
            units: Vec::new(),
            media_type: None,
            pictures: Vec::new(),
        }))
        .unwrap();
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
        let mut child = spawn_child(&parser(), vec!["child".to_owned()]).unwrap();
        assert!(child.stdin.take().is_some());
        child.kill().await.unwrap();
    }

    fn sh(script: &str) -> tokio::process::Child {
        let mut command = tokio::process::Command::new("sh");
        command.args(["-c", script]).stdin(Stdio::piped()).stdout(Stdio::piped()).kill_on_drop(true);
        command.spawn().unwrap()
    }

    #[tokio::test]
    async fn what_was_drawn_before_a_crash_or_the_end_of_the_time_is_kept() {
        let line = r#"{"unit":2,"media_type":"image/jpeg","data":"AAAA"}"#;
        let crash = format!("cat >/dev/null; printf '%s\\n{{\"unit\":3,\"med' '{line}'; exit 139");
        let slow = format!("cat >/dev/null; printf '%s\\n' '{line}'; exec sleep 30");
        for script in [crash, slow] {
            let lines = written(sh(&script), b"file", Duration::from_millis(500), 1000).await;
            let pictures = vec![render::wanted(2), render::wanted(3)];
            let mut parsed = Parsed { producer: "p".into(), units: vec![], media_type: None, pictures };
            fill(&mut parsed, &lines);
            let data: Vec<&str> = parsed.pictures.iter().map(|p| p.data.as_str()).collect();
            assert_eq!(data, ["AAAA", ""], "{script}");
        }
    }
}
