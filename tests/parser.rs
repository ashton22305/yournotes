//! The parser reads real PDFs with the PDFium library (PDFIUM_DIR; scripts/dev provides it).

mod common;

use common::{parser_process, pdf};
use serde_json::Value;
use yournotes::services::parser::{Flags, read_pdf};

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
