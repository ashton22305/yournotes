//! The kinds of file that can be added: how an upload is told apart, and the media type stored with it.

pub const PDF: &str = "application/pdf";
pub const TEXT: &str = "text/plain";
pub const MARKDOWN: &str = "text/markdown";
/// A web page. Only a link brings one: it cannot be uploaded.
pub const HTML: &str = "text/html";
pub const DOCX: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml.document";
pub const PPTX: &str = "application/vnd.openxmlformats-officedocument.presentationml.presentation";
pub const DOC: &str = "application/msword";
pub const PPT: &str = "application/vnd.ms-powerpoint";
/// An Office file whose name does not say which; the parser tells by its content.
pub const ZIP: &str = "application/zip";
pub const OLE: &str = "application/x-ole-storage";
pub const PNG: &str = "image/png";
pub const JPEG: &str = "image/jpeg";

const PDF_MAGIC: &[u8] = b"%PDF-";
const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";
const JPEG_MAGIC: &[u8] = b"\xff\xd8\xff";
/// How a zip begins: a .docx or .pptx.
pub const ZIP_MAGIC: &[u8] = b"PK\x03\x04";
/// How an OLE2 compound file begins: a .doc, a .ppt or a password-protected .docx.
pub const OLE_MAGIC: &[u8] = b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1";

/// Enough of a file's start to tell what it is.
pub const START_BYTES: usize = OLE_MAGIC.len();

/// The extension of a name, in lower case.
fn extension(name: &str) -> String {
    name.rsplit_once('.').map(|(_, ext)| ext.to_ascii_lowercase()).unwrap_or_default()
}

/// Which of the two an Office file's name says it is, else `otherwise`.
fn office(extension: &str, otherwise: &'static str) -> &'static str {
    match extension {
        "docx" => DOCX,
        "pptx" => PPTX,
        "doc" => DOC,
        "ppt" => PPT,
        _ => otherwise,
    }
}

/// PDF, images, Word and PowerPoint are told by their first bytes, and an Office file's name only says
/// which of them it is. Text has nothing to tell it by but its name. `None` if it is neither.
pub fn of_upload(name: &str, start: &[u8]) -> Option<&'static str> {
    let extension = extension(name);
    if start.starts_with(PDF_MAGIC) {
        Some(PDF)
    } else if start.starts_with(PNG_MAGIC) {
        Some(PNG)
    } else if start.starts_with(JPEG_MAGIC) {
        Some(JPEG)
    } else if start.starts_with(ZIP_MAGIC) {
        Some(office(&extension, ZIP))
    } else if start.starts_with(OLE_MAGIC) {
        Some(office(&extension, OLE))
    } else {
        match extension.as_str() {
            "txt" => Some(TEXT),
            "md" | "markdown" => Some(MARKDOWN),
            _ => None,
        }
    }
}

/// What a fetched link holds, from the type the server gave, the end of its address and its first
/// bytes. A server saying "this is a page" wins over a name that says text, such as a `.md` shown
/// as a page; the content wins over both.
pub fn of_link(path: &str, content_type: &str, start: &[u8]) -> Option<&'static str> {
    let said = content_type.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
    let page = matches!(said.as_str(), HTML | "application/xhtml+xml");
    match of_upload(path, start) {
        Some(known) if !(page && is_text(known)) => Some(known),
        _ if page => Some(HTML),
        _ => [TEXT, MARKDOWN].into_iter().find(|known| *known == said),
    }
}

/// A web page's stored type: with the character set the server named for it, if it is a known one.
pub fn page_type(content_type: &str) -> String {
    let parameters = content_type.split(';').skip(1).filter_map(|p| p.split_once('='));
    let mut charsets = parameters.filter(|(name, _)| name.trim().eq_ignore_ascii_case("charset"));
    let label = charsets.next().map(|(_, value)| value.trim().trim_matches('"'));
    match label.and_then(|l| encoding_rs::Encoding::for_label(l.as_bytes())) {
        Some(encoding) => format!("{HTML};charset={}", encoding.name()),
        None => HTML.to_owned(),
    }
}

/// A stored type as its essence and the character set kept with it.
pub fn split_charset(media_type: &str) -> (&str, Option<&str>) {
    match media_type.split_once(";charset=") {
        Some((essence, charset)) => (essence, Some(charset)),
        None => (media_type, None),
    }
}

/// The name a download is offered under: the title, with the type's extension if it was renamed
/// without it.
pub fn download_name(title: &str, media_type: &str) -> String {
    let fitting: &[&str] = match media_type {
        PDF => &["pdf"],
        DOCX => &["docx"],
        PPTX => &["pptx"],
        DOC => &["doc"],
        PPT => &["ppt"],
        TEXT => &["txt"],
        MARKDOWN => &["md", "markdown"],
        HTML => &["html", "htm"],
        PNG => &["png"],
        JPEG => &["jpg", "jpeg"],
        _ => &[],
    };
    match fitting.first() {
        Some(usual) if !fitting.contains(&extension(title).as_str()) => format!("{title}.{usual}"),
        _ => title.to_owned(),
    }
}

pub fn is_image(media_type: &str) -> bool {
    [PNG, JPEG].contains(&media_type)
}

pub fn is_text(media_type: &str) -> bool {
    [TEXT, MARKDOWN].contains(&media_type)
}

pub fn is_office(media_type: &str) -> bool {
    [DOCX, PPTX, DOC, PPT, ZIP, OLE].contains(&media_type)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pdf_and_office_are_told_by_content_and_text_by_name() {
        let told = [
            ("notes.txt", b"%PDF-1.7".as_slice(), Some(PDF)),
            ("A.DOCX", ZIP_MAGIC, Some(DOCX)),
            ("talk.pptx", ZIP_MAGIC, Some(PPTX)),
            ("talk", ZIP_MAGIC, Some(ZIP)),
            ("old.doc", OLE_MAGIC, Some(DOC)),
            ("old.ppt", OLE_MAGIC, Some(PPT)),
            ("locked.docx", OLE_MAGIC, Some(DOCX)),
            ("x.bin", OLE_MAGIC, Some(OLE)),
            ("notes.TXT", b"hello", Some(TEXT)),
            ("a.md", b"", Some(MARKDOWN)),
            ("a.markdown", b"# A", Some(MARKDOWN)),
            ("lecture.pdf", b"%PD", None),
            ("scan.txt", b"\x89PNG\r\n\x1a\n", Some(PNG)),
            ("photo", b"\xff\xd8\xff\xe0", Some(JPEG)),
            ("virus.docx", b"MZ", None),
        ];
        for (name, start, expected) in told {
            assert_eq!(of_upload(name, start), expected, "{name}");
        }
    }

    #[test]
    fn a_link_is_told_by_content_then_by_what_the_server_says() {
        let told = [
            ("/a", "text/html; charset=utf-8", b"<!doctyp".as_slice(), Some(HTML)),
            ("/a", "Application/XHTML+XML", b"<html/>", Some(HTML)),
            ("/a.pdf", "text/html", b"%PDF-1.7", Some(PDF)),
            ("/a.md", "text/html", b"<html>", Some(HTML)),
            ("/a.md", "text/plain", b"# A", Some(MARKDOWN)),
            ("/a.pdf", "text/html", b"<html>", Some(HTML)),
            ("/notes", "text/plain", b"hello", Some(TEXT)),
            ("/notes", " text/markdown ", b"# A", Some(MARKDOWN)),
            ("/talk.pptx", "application/octet-stream", ZIP_MAGIC, Some(PPTX)),
            ("/a.bin", "application/octet-stream", b"MZ", None),
            ("/", "", b"<html>", None),
        ];
        for (path, said, start, expected) in told {
            assert_eq!(of_link(path, said, start), expected, "{path} {said}");
        }
        assert_eq!(download_name("x.example/a", HTML), "x.example/a.html");
    }

    #[test]
    fn a_page_keeps_the_character_set_named_for_it_if_it_is_a_known_one() {
        let kept = page_type(r#"text/html; boundary=x; Charset="koi8-r""#);
        assert_eq!(kept, "text/html;charset=KOI8-R");
        assert_eq!(split_charset(&kept), (HTML, Some("KOI8-R")));
        for said in ["text/html", "text/html; charset=nonsense", "text/html; level=1"] {
            assert_eq!(page_type(said), HTML, "{said}");
        }
        assert_eq!(split_charset(HTML), (HTML, None));
    }

    #[test]
    fn a_download_keeps_an_extension_that_opens_it() {
        assert_eq!(download_name("essay.DOCX", DOCX), "essay.DOCX");
        assert_eq!(download_name("Essay draft", DOCX), "Essay draft.docx");
        assert_eq!(download_name("notes.markdown", MARKDOWN), "notes.markdown");
        assert_eq!(download_name("v1.2", PDF), "v1.2.pdf");
        assert_eq!(download_name("odd", ZIP), "odd");
        assert_eq!(download_name("photo.JPEG", JPEG), "photo.JPEG");
        assert_eq!(download_name("photo", JPEG), "photo.jpg");
        assert_eq!(download_name("figure", PNG), "figure.png");
    }

    #[test]
    fn the_types_are_grouped_for_the_size_limit_and_the_parser() {
        assert!(is_text(MARKDOWN) && !is_text(PDF));
        assert!(is_office(ZIP) && !is_office(TEXT));
        assert!(is_image(PNG) && is_image(JPEG) && !is_image(PDF));
    }
}
