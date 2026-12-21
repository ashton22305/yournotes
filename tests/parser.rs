//! The parser reads real PDFs with the PDFium library (PDFIUM_DIR; scripts/dev provides it), and
//! real Word and PowerPoint files, made with LibreOffice (python-pptx for the slides' notes).

mod common;

use common::{image_stream, parser_process, pdf, pdf_of, text_stream};
use serde_json::Value;
use std::io::Write;
use yournotes::media;
use yournotes::parsing::Picture;
use yournotes::services::office::OfficeLimits;
use yournotes::services::parser::{Flags, Rules, read, read_pdf};
use yournotes::services::render::{PictureRules, draw};

const FLAGS: Flags = Flags { min_chars: 50, unreadable_percent: 5, image_percent: 50.0 };

fn lecture() -> Vec<u8> {
    pdf(&[
        &["Cell division", "Mitosis produces two genetically identical daughter cells, which is how the body grows."],
        &["Respiration", "The mitochondrion is the main site of aerobic respiration in a cell of the body."],
        &["Hi"],
    ])
}

#[test]
fn a_pdf_is_read_page_by_page_and_a_thin_page_is_flagged() {
    let parsed = read_pdf(&lecture(), &rules()).unwrap();
    assert_eq!(parsed.units.len(), 3);
    assert!(parsed.units[0].text.contains("Mitosis produces two"));
    assert!(parsed.units[1].text.contains("mitochondrion"));
    assert!(!parsed.units[0].flagged && parsed.units[2].flagged, "only the page with almost no text is flagged");
}

#[tokio::test]
async fn the_service_answers_with_pages_for_a_good_file_and_invalid_for_a_bad_one() {
    let (_child, port) = parser_process(&[]).await;
    let http = reqwest::Client::new();
    let url = format!("http://127.0.0.1:{port}/parse?type=application/pdf");
    let good = http.post(&url).body(lecture()).send().await.unwrap();
    assert_eq!(good.status(), 200);
    let body: Value = good.json().await.unwrap();
    assert_eq!(body["units"].as_array().unwrap().len(), 3);
    let bad = http.post(&url).body(b"%PDF-1.4\nnothing else".to_vec()).send().await.unwrap();
    assert_eq!(bad.status(), 422);
    assert_eq!(bad.json::<Value>().await.unwrap()["code"], "invalid");
}

#[tokio::test]
async fn a_file_with_more_pages_than_allowed_is_refused_with_a_reason() {
    let (_child, port) = parser_process(&[("max_pages", "2")]).await;
    let reply = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}/parse?type=application/pdf"))
        .body(lecture())
        .send()
        .await
        .unwrap();
    assert_eq!(reply.status(), 422);
    let body: Value = reply.json().await.unwrap();
    assert!(body["message"].as_str().unwrap().contains("pages"), "{body}");
}

fn rules() -> Rules {
    let office = OfficeLimits { max_entries: 100, max_unpacked_bytes: 10_000_000, max_ratio: 100 };
    let pictures = PictureRules {
        image_percent: 5.0,
        min_shapes: 25,
        side_px: 400,
        jpeg_quality: 80,
        max_per_file: 3,
        max_image_side_px: 1000,
        max_total_bytes: 1_000_000,
    };
    Rules {
        max_pages: 100,
        max_text_bytes: 1_000_000,
        text_unit_lines: 60,
        flags: FLAGS,
        office,
        pictures,
        max_heading_chars: 200,
        max_tag_bytes: 500_000,
    }
}

/// The units that have a picture.
fn pictured(pages: &[String]) -> Vec<u32> {
    let parsed = read_pdf(&pdf_of(pages), &rules()).unwrap();
    parsed.pictures.iter().map(|p| p.unit).collect()
}

#[test]
fn a_page_is_pictured_for_little_text_an_image_or_a_drawing() {
    let body = text_stream(&["Mitosis produces two genetically identical daughter cells, which is how we grow."]);
    let shapes = |n: usize| format!("{body} {}", "10 10 5 5 re S ".repeat(n));
    let image = |points| format!("{body} {}", image_stream(points));
    // Full text alone, a small image and a few shapes need no picture; a blank page has nothing.
    let plain = [body.clone(), image(100), shapes(24), String::new()];
    assert_eq!(pictured(&plain), Vec::<u32>::new());
    // A quarter of the width squared is about 5% of the page: 200 points is well over.
    let visual = [text_stream(&["Hi"]), body.clone(), image(200), shapes(25)];
    assert_eq!(pictured(&visual), [1, 3, 4]);
    // Every page that wants one says so, however many a file may have drawn.
    let many = vec![image_stream(300); 5];
    assert_eq!(pictured(&many), [1, 2, 3, 4, 5]);
}

/// The pictures drawn for these pages, within these rules.
fn drawn(pdf: &[u8], pages: &[u32], rules: &PictureRules) -> Vec<Picture> {
    let mut out = vec![];
    draw(pdf, pages, rules, &mut out).unwrap();
    out.split(|&b| b == b'\n').filter(|l| !l.is_empty()).map(|l| serde_json::from_slice(l).unwrap()).collect()
}

#[test]
fn drawing_stops_at_the_most_pictures_or_the_most_bytes_a_file_may_have() {
    let pdf = pdf_of(&vec![image_stream(300); 5]);
    let rules = rules().pictures;
    let all = drawn(&pdf, &[2, 3, 4, 5], &rules);
    assert_eq!(all.iter().map(|p| p.unit).collect::<Vec<_>>(), [2, 3, 4], "three at most");
    let two = (all[0].data.len() + all[1].data.len()) as u64;
    let tight = PictureRules { max_total_bytes: two, ..rules };
    assert_eq!(drawn(&pdf, &[2, 3, 4], &tight).len(), 2);
}

#[test]
fn a_picture_of_a_page_is_a_jpeg_of_the_set_size_and_an_uploaded_image_is_one_page() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let pdf = pdf_of(&[image_stream(300)]);
    let picture = drawn(&pdf, &[1], &rules().pictures).remove(0);
    let jpeg = STANDARD.decode(&picture.data).unwrap();
    assert_eq!(picture.media_type, media::JPEG);
    let size = image::load_from_memory(&jpeg).unwrap();
    assert_eq!(size.height(), 400, "the longest side");
    let upload = read(media::JPEG, &jpeg, &rules()).unwrap();
    assert_eq!(upload.units.len(), 1);
    assert_eq!(serde_json::to_string(&upload.units[0].location).unwrap(), r#"{"page":1}"#);
    assert_eq!(STANDARD.decode(&upload.pictures[0].data).unwrap(), jpeg);
    assert!(read(media::DOCX, DOCX, &rules()).unwrap().pictures.is_empty(), "Office files are text only");
}

fn shown(media_type: &str, file: &[u8]) -> Vec<(String, String)> {
    let parsed = read(media_type, file, &rules()).unwrap();
    parsed.units.into_iter().map(|u| (serde_json::to_string(&u.location).unwrap(), u.text)).collect()
}

const DOCX: &[u8] = include_bytes!("fixtures/cells.docx");
const DOC: &[u8] = include_bytes!("fixtures/cells.doc");
const PPTX: &[u8] = include_bytes!("fixtures/cells.pptx");
const PPT: &[u8] = include_bytes!("fixtures/cells.ppt");
/// cells.docx, encrypted with the password "secret".
const LOCKED: &[u8] = include_bytes!("fixtures/locked.docx");

#[test]
fn a_word_file_is_cut_at_its_headings_without_its_comments() {
    for (kind, file) in [(media::DOCX, DOCX), (media::DOC, DOC)] {
        let units = shown(kind, file);
        let places: Vec<&str> = units.iter().map(|u| u.0.as_str()).collect();
        assert_eq!(
            places,
            [
                r#"{"heading":null,"paragraph":1}"#,
                r#"{"heading":"Cell division","paragraph":1}"#,
                r#"{"heading":"Respiration","paragraph":1}"#,
            ],
            "{kind}"
        );
        assert_eq!(
            units[1].1,
            "# Cell division\n\nMitosis produces two genetically identical daughter cells.\n\n\
             Meiosis produces four different cells."
        );
        assert!(units[2].1.ends_with("Stage | Place\nGlycolysis | Cytoplasm"), "{kind}: {}", units[2].1);
        assert!(units.iter().all(|u| !u.1.contains("private comment")), "{kind}");
    }
}

#[test]
fn a_presentation_is_one_unit_for_each_slide_with_its_notes() {
    for (kind, file) in [(media::PPTX, PPTX), (media::PPT, PPT)] {
        let units = shown(kind, file);
        let places: Vec<&str> = units.iter().map(|u| u.0.as_str()).collect();
        assert_eq!(places, [r#"{"slide":1}"#, r#"{"slide":2}"#], "{kind}");
        assert!(units[0].1.starts_with("Cell division\n\nMitosis"), "{kind}: {}", units[0].1);
        assert!(units[0].1.ends_with("Speaker notes:\nSay that growth needs mitosis."), "{kind}: {}", units[0].1);
        for word in ["Respiration", "mitochondrion", "Glycolysis", "Cytoplasm"] {
            assert!(units[1].1.contains(word), "{kind}: {}", units[1].1);
        }
    }
}

/// A zip of one entry that unpacks to thousands of times its size.
fn bomb() -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    writer.start_file("word/document.xml", zip::write::SimpleFileOptions::default()).unwrap();
    writer.write_all(&vec![b' '; 5_000_000]).unwrap();
    writer.finish().unwrap().into_inner()
}

/// Each file, what it is said to be, and a word of the reason it is refused with.
fn refused() -> [(&'static str, Vec<u8>, &'static str); 5] {
    [
        (media::DOCX, bomb(), "unpacks"),
        (media::DOCX, DOCX[..DOCX.len() / 2].to_vec(), "damaged"),
        // What is left of its directory no longer names a document.
        (media::DOC, DOC[..DOC.len() / 4].to_vec(), "isn't a Word or PowerPoint"),
        (media::DOCX, LOCKED.to_vec(), "password"),
        (media::PPTX, b"%PDF-1.4 renamed".to_vec(), "isn't a Word or PowerPoint"),
    ]
}

#[tokio::test]
async fn the_service_refuses_office_files_it_should_not_read_and_says_why() {
    let (_child, port) = parser_process(&[]).await;
    let http = reqwest::Client::new();
    let post = |kind: &str, file: Vec<u8>| {
        http.post(format!("http://127.0.0.1:{port}/parse")).query(&[("type", kind)]).body(file).send()
    };
    let good = post(media::ZIP, DOCX.to_vec()).await.unwrap();
    assert_eq!(good.status(), 200, "the content says what it is");
    assert_eq!(good.json::<Value>().await.unwrap()["producer"], "office_oxide");
    for (kind, file, reason) in refused() {
        let reply = post(kind, file).await.unwrap();
        assert_eq!(reply.status(), 422, "{reason}");
        let body: Value = reply.json().await.unwrap();
        assert!(body["message"].as_str().unwrap().contains(reason), "{reason}: {body}");
    }
}

/// Drawing has its own time, and running out of it, or crashing, costs only the pictures.
#[tokio::test]
async fn a_file_keeps_its_text_when_its_pictures_cannot_be_drawn() {
    let http = reqwest::Client::new();
    let page = format!("{} {}", text_stream(&["Words that stay."]), image_stream(400));
    for (seconds, drawn) in [("60", true), ("0", false)] {
        let (_child, port) = parser_process(&[("render_seconds", seconds)]).await;
        let url = format!("http://127.0.0.1:{port}/parse?type=application/pdf");
        let reply = http.post(&url).body(pdf_of(std::slice::from_ref(&page))).send().await.unwrap();
        let body: Value = reply.json().await.unwrap();
        assert!(body["units"][0]["text"].as_str().unwrap().contains("Words that stay."), "{body}");
        assert_eq!(body["pictures"][0]["unit"], 1);
        assert_eq!(!body["pictures"][0]["data"].as_str().unwrap().is_empty(), drawn);
    }
}
