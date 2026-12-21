//! Word and PowerPoint, old and new, to units of reading. Runs in the parser's child. The file is
//! untrusted: what it is and how far it unpacks are checked before the reader is given it.

use office_oxide::cfb::CfbReader;
use office_oxide::doc::DocError;
use office_oxide::ir::{Element, Heading, List, Note, Section, Table, TableRow, inline_to_text};
use office_oxide::options::ParseOptions;
use office_oxide::ppt::PptError;
use office_oxide::{Document, DocumentFormat, DocumentIR, OfficeError};
use serde::{Deserialize, Serialize};
use std::io::Cursor;
use yn_core::location::{Location, Unit, number_on};
use yn_core::media::{self, OLE_MAGIC, ZIP_MAGIC};
use yn_core::parsing::Parsed;

/// How far a .docx or .pptx may unpack.
#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct OfficeLimits {
    pub max_entries: usize,
    pub max_unpacked_bytes: u64,
    pub max_ratio: u64,
}

const NOT_OFFICE: &str = "This isn't a Word or PowerPoint file.";
const PROTECTED: &str = "This file is password-protected. Remove the password first.";
const DAMAGED: &str = "This file couldn't be opened. It may be damaged.";
const TOO_BIG: &str = "This file unpacks to more than can be read.";

type Reading<T> = std::result::Result<T, &'static str>;

/// The directory's own account of the sizes, read without unpacking anything.
fn check_size(archive: &mut zip::ZipArchive<Cursor<&[u8]>>, limits: OfficeLimits) -> Reading<()> {
    if archive.len() > limits.max_entries {
        return Err(TOO_BIG);
    }
    let (mut packed, mut unpacked) = (0u64, 0u64);
    for index in 0..archive.len() {
        let entry = archive.by_index_raw(index).map_err(|_| DAMAGED)?;
        if entry.encrypted() {
            return Err(PROTECTED);
        }
        packed = packed.saturating_add(entry.compressed_size());
        unpacked = unpacked.saturating_add(entry.size());
    }
    let fits = unpacked <= limits.max_unpacked_bytes && unpacked <= packed.saturating_mul(limits.max_ratio);
    fits.then_some(()).ok_or(TOO_BIG)
}

fn zip_format(bytes: &[u8], limits: OfficeLimits) -> Reading<DocumentFormat> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|_| DAMAGED)?;
    check_size(&mut archive, limits)?;
    let holds = |name| archive.index_for_name(name).is_some();
    match (holds("[Content_Types].xml"), holds("word/document.xml"), holds("ppt/presentation.xml")) {
        (true, true, _) => Ok(DocumentFormat::Docx),
        (true, false, true) => Ok(DocumentFormat::Pptx),
        _ => Err(NOT_OFFICE),
    }
}

fn ole_format(bytes: &[u8]) -> Reading<DocumentFormat> {
    let file = CfbReader::new(Cursor::new(bytes)).map_err(|_| DAMAGED)?;
    // A password-protected .docx or .pptx is a compound file around the encrypted zip.
    if file.has_stream("EncryptionInfo") && file.has_stream("EncryptedPackage") {
        Err(PROTECTED)
    } else if file.has_stream("WordDocument") {
        Ok(DocumentFormat::Doc)
    } else if file.has_stream("PowerPoint Document") {
        Ok(DocumentFormat::Ppt)
    } else {
        Err(NOT_OFFICE)
    }
}

/// What the file is, by its content.
fn format_of(bytes: &[u8], limits: OfficeLimits) -> Reading<DocumentFormat> {
    if bytes.starts_with(ZIP_MAGIC) {
        zip_format(bytes, limits)
    } else if bytes.starts_with(OLE_MAGIC) {
        ole_format(bytes)
    } else {
        Err(NOT_OFFICE)
    }
}

fn why(error: OfficeError) -> &'static str {
    match error {
        OfficeError::Doc(DocError::Encrypted) | OfficeError::Ppt(PptError::Encrypted) => PROTECTED,
        _ => DAMAGED,
    }
}

/// Text inside charts is not read, so the parts that hold it are dropped before the reader sees
/// the file. It does without a part that is missing.
fn without_charts(bytes: &[u8]) -> Reading<Vec<u8>> {
    let mut from = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|_| DAMAGED)?;
    let mut to = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for index in 0..from.len() {
        let entry = from.by_index_raw(index).map_err(|_| DAMAGED)?;
        if !entry.name().map_err(|_| DAMAGED)?.contains("/charts/") {
            to.raw_copy_file(entry).map_err(|_| DAMAGED)?;
        }
    }
    Ok(to.finish().map_err(|_| DAMAGED)?.into_inner())
}

/// The reader holds itself to the same sizes, as it unpacks.
fn open(bytes: Vec<u8>, format: DocumentFormat, max_text_bytes: u64, limits: OfficeLimits) -> Reading<Document> {
    let mut options = ParseOptions::default();
    options.limits.package_entries = limits.max_entries;
    options.limits.package_bytes = limits.max_unpacked_bytes;
    options.limits.part_bytes = limits.max_unpacked_bytes;
    options.limits.text_chars = usize::try_from(max_text_bytes).unwrap_or(usize::MAX);
    Document::from_reader_with(Cursor::new(bytes), format, &options).map_err(why)
}

/// One block of text, without blank lines inside it: a blank line is what parts two paragraphs.
fn push(blocks: &mut Vec<String>, text: &str) {
    let lines: Vec<&str> = text.split(['\n', '\r', '\u{b}']).map(str::trim_end).filter(|l| !l.is_empty()).collect();
    let block = lines.join("\n").replace('\0', "");
    if !block.trim().is_empty() {
        blocks.push(block);
    }
}

fn row_text(row: &TableRow) -> String {
    let cell = |elements: &[Element]| blocks_of(elements).join(" ").replace('\n', " ");
    row.cells.iter().map(|c| cell(&c.content)).collect::<Vec<_>>().join(" | ")
}

fn table(blocks: &mut Vec<String>, table: &Table) {
    let rows: Vec<String> = table.rows.iter().map(row_text).collect();
    push(blocks, &rows.join("\n"));
}

fn list(blocks: &mut Vec<String>, list_of: &List) {
    for item in &list_of.items {
        item.content.iter().for_each(|e| add(blocks, e));
        item.nested.iter().for_each(|nested| list(blocks, nested));
    }
}

/// Comments come as endnotes marked as such, and are left out.
fn note(blocks: &mut Vec<String>, note: &Note) {
    if !note.marker.as_deref().is_some_and(|m| m.to_ascii_lowercase().starts_with("comment")) {
        note.content.iter().for_each(|e| add(blocks, e));
    }
}

/// The text of one element. Images and drawings have none.
fn add(blocks: &mut Vec<String>, element: &Element) {
    match element {
        Element::Heading(h) => push(blocks, &inline_to_text(&h.content)),
        Element::Paragraph(p) => push(blocks, &inline_to_text(&p.content)),
        Element::CodeBlock(code) => push(blocks, &code.content),
        Element::Table(t) => table(blocks, t),
        Element::List(l) => list(blocks, l),
        Element::TextBox(b) => b.content.iter().for_each(|e| add(blocks, e)),
        Element::Footnote(n) | Element::Endnote(n) => note(blocks, n),
        _ => {}
    }
}

fn blocks_of(elements: &[Element]) -> Vec<String> {
    let mut blocks = vec![];
    elements.iter().for_each(|e| add(&mut blocks, e));
    blocks
}

/// A part of a Word document: a heading, if it has one, and what follows it.
#[derive(Default)]
struct Part {
    heading: Option<String>,
    blocks: Vec<String>,
}

impl Part {
    /// Written as in Markdown, so the heading is not counted as a paragraph.
    fn headed(heading: &Heading) -> Option<Self> {
        let title = inline_to_text(&heading.content).split_whitespace().collect::<Vec<_>>().join(" ");
        (!title.is_empty()).then(|| Self { blocks: vec![format!("# {title}")], heading: Some(title) })
    }

    fn unit(self) -> Option<Unit> {
        let location = Location::Section { heading: self.heading, paragraph: 1 };
        (!self.blocks.is_empty()).then(|| Unit::new(location, self.blocks.join("\n\n")))
    }
}

/// The reader puts every footnote and endnote at the end, wherever it was referred to, so they are
/// not the last heading's.
fn footnotes<'a>(elements: impl Iterator<Item = &'a Element>) -> Option<Unit> {
    let mut blocks = vec![];
    elements.filter(|e| is_note(e)).for_each(|e| add(&mut blocks, e));
    let heading = Some("Footnotes".to_owned());
    let headed = (!blocks.is_empty()).then(|| [vec!["# Footnotes".to_owned()], blocks].concat());
    Part { heading, blocks: headed.unwrap_or_default() }.unit()
}

fn is_note(element: &Element) -> bool {
    matches!(element, Element::Footnote(_) | Element::Endnote(_))
}

/// Each heading starts a unit.
fn word(document: &DocumentIR, max_heading_chars: usize) -> Vec<Unit> {
    let (mut units, mut part) = (vec![], Part::default());
    let elements = || document.sections.iter().flat_map(|s| &s.elements);
    for element in elements().filter(|e| !is_note(e)) {
        let next = match element {
            Element::Heading(h) => Part::headed(h),
            _ => None,
        };
        match next {
            Some(next) => units.extend(std::mem::replace(&mut part, next).unit()),
            None => add(&mut part.blocks, element),
        }
    }
    units.extend(part.unit());
    units.extend(footnotes(elements()));
    number_on(&mut units, max_heading_chars);
    units
}

fn slide(number: u32, section: &Section) -> Unit {
    let shown = section.elements.iter().filter(|e| !is_note(e));
    let mut blocks = vec![];
    shown.for_each(|e| add(&mut blocks, e));
    let notes = blocks_of(section.speaker_notes.as_deref().unwrap_or_default());
    if !notes.is_empty() {
        blocks.push(format!("Speaker notes:\n{}", notes.join("\n")));
    }
    Unit::new(Location::Slide { slide: number }, blocks.join("\n\n"))
}

/// One unit for each slide. The reader adds the masters' own text after the last one, which is not
/// a slide's and is left out.
fn presentation(document: &Document) -> Vec<Unit> {
    let count = document.as_pptx().map(|d| d.slides.len()).or_else(|| document.as_ppt().map(|d| d.slides.len()));
    let sections = document.to_ir().sections;
    (1..).zip(sections.iter().take(count.unwrap_or_default())).map(|(n, s)| slide(n, s)).collect()
}

fn media_type(format: DocumentFormat) -> &'static str {
    match format {
        DocumentFormat::Docx => media::DOCX,
        DocumentFormat::Pptx => media::PPTX,
        DocumentFormat::Ppt => media::PPT,
        _ => media::DOC,
    }
}

/// Runs in the child. `Err` is a reason about the file, in a student's words.
pub fn read(
    bytes: &[u8],
    max_text_bytes: u64,
    max_heading_chars: usize,
    limits: OfficeLimits,
) -> std::result::Result<Parsed, String> {
    let format = format_of(bytes, limits)?;
    let zipped = matches!(format, DocumentFormat::Docx | DocumentFormat::Pptx);
    let bytes = if zipped { without_charts(bytes)? } else { bytes.to_vec() };
    let document = open(bytes, format, max_text_bytes, limits)?;
    let units = match format {
        DocumentFormat::Pptx | DocumentFormat::Ppt => presentation(&document),
        _ => word(&document.to_ir(), max_heading_chars),
    };
    Ok(Parsed { producer: "office_oxide".into(), units, media_type: Some(media_type(format).into()), pictures: vec![] })
}

#[cfg(test)]
mod tests {
    use super::*;
    use office_oxide::ir::{InlineContent, ListItem, Paragraph, TableCell, TextSpan};
    use std::io::Write;

    const LIMITS: OfficeLimits = OfficeLimits { max_entries: 4, max_unpacked_bytes: 100_000, max_ratio: 20 };

    fn zipped(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, content) in entries {
            writer.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            writer.write_all(content).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    fn refusal(bytes: &[u8]) -> String {
        read(bytes, 1000, 200, LIMITS).err().unwrap()
    }

    #[test]
    fn a_file_is_told_by_what_it_holds() {
        let docx = zipped(&[("[Content_Types].xml", b"x"), ("word/document.xml", b"x")]);
        let pptx = zipped(&[("[Content_Types].xml", b"x"), ("ppt/presentation.xml", b"x")]);
        assert!(matches!(format_of(&docx, LIMITS), Ok(DocumentFormat::Docx)));
        assert!(matches!(format_of(&pptx, LIMITS), Ok(DocumentFormat::Pptx)));
        assert_eq!(refusal(&zipped(&[("[Content_Types].xml", b"x"), ("xl/workbook.xml", b"x")])), NOT_OFFICE);
        assert_eq!(refusal(&zipped(&[("a.txt", b"x")])), NOT_OFFICE);
        assert_eq!(refusal(b"just some text"), NOT_OFFICE);
    }

    #[test]
    fn a_zip_that_unpacks_too_far_is_refused_before_it_is_opened() {
        let zeros = vec![0u8; 50_000];
        assert_eq!(refusal(&zipped(&[("bomb", &zeros)])), TOO_BIG, "by ratio");
        let noise: Vec<u8> = (0..60_000u32).flat_map(|n| n.wrapping_mul(2_654_435_761).to_le_bytes()).collect();
        assert_eq!(refusal(&zipped(&[("big", &noise)])), TOO_BIG, "by size");
        let many: Vec<(&str, &[u8])> = ["a", "b", "c", "d", "e"].map(|n| (n, b"x".as_slice())).to_vec();
        assert_eq!(refusal(&zipped(&many)), TOO_BIG, "by entries");
    }

    #[test]
    fn the_parts_that_hold_charts_are_dropped() {
        let docx = zipped(&[("word/document.xml", b"x"), ("word/charts/chart1.xml", b"secret")]);
        let kept = zip::ZipArchive::new(Cursor::new(without_charts(&docx).unwrap())).unwrap();
        assert_eq!(kept.file_names().map(Result::unwrap).collect::<Vec<_>>(), ["word/document.xml"]);
    }

    #[test]
    fn a_truncated_or_unreadable_file_is_called_damaged() {
        let docx = zipped(&[("[Content_Types].xml", b"x"), ("word/document.xml", b"x")]);
        assert_eq!(refusal(&docx[..docx.len() / 2]), DAMAGED);
        assert_eq!(refusal(OLE_MAGIC), DAMAGED);
        assert_eq!(refusal(&docx), DAMAGED, "the parts are not XML");
        assert_eq!(why(OfficeError::Doc(DocError::Encrypted)), PROTECTED);
        assert_eq!(why(OfficeError::Ppt(PptError::Encrypted)), PROTECTED);
    }

    fn paragraph(text: &str) -> Element {
        let content = vec![InlineContent::Text(TextSpan::plain(text))];
        Element::Paragraph(Paragraph { content, ..Default::default() })
    }

    #[test]
    fn tables_go_row_by_row_and_lists_and_footnotes_are_kept_but_not_comments() {
        let cell = |t: &str| TableCell { content: vec![paragraph(t)], ..Default::default() };
        let row = TableRow { cells: vec![cell("a"), cell("b")], ..Default::default() };
        let item = ListItem { content: vec![paragraph("item")], nested: None };
        let note = |marker: &str, text: &str| Note {
            marker: Some(marker.into()),
            content: vec![paragraph(text)],
            ..Default::default()
        };
        let elements = [
            Element::Table(Table { rows: vec![row.clone(), row], ..Default::default() }),
            Element::List(List { items: vec![item], ..Default::default() }),
            Element::Endnote(note("Comment (A)", "private")),
            Element::Footnote(note("1", "source")),
            paragraph("one\n\n\ntwo"),
            paragraph(" "),
        ];
        assert_eq!(blocks_of(&elements), ["a | b\na | b", "item", "source", "one\ntwo"]);
        let noted = footnotes(elements.iter()).unwrap();
        assert_eq!(noted.text, "# Footnotes\n\nsource");
        assert!(footnotes([paragraph("no note")].iter()).is_none());
    }
}
