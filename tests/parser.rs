//! The parser reads real PDFs with the PDFium library (PDFIUM_DIR; scripts/dev provides it), and
//! real Word and PowerPoint files, made with LibreOffice (python-pptx for the slides' notes).

mod common;

use common::{parser_process, pdf};
use serde_json::Value;
use std::io::Write;
use yournotes::media;
use yournotes::services::office::OfficeLimits;
use yournotes::services::parser::{Flags, Rules, read, read_pdf};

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
    let parsed = read_pdf(&lecture(), 100, 1_000_000, FLAGS).unwrap();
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
    Rules {
        max_pages: 100,
        max_text_bytes: 1_000_000,
        text_unit_lines: 60,
        flags: FLAGS,
        office,
        max_heading_chars: 200,
        max_tag_bytes: 500_000,
    }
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
