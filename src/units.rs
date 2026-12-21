//! Text and Markdown cut into units of reading: for uploaded files (in the parser) and for notes.

use crate::location::{Location, Unit, heading_of};

/// Text as stored: UTF-8 without a byte-order mark or NUL bytes, with `\n` line endings. `None`
/// for anything else.
pub fn decode(bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    (!text.contains('\0')).then(|| text.replace("\r\n", "\n").replace('\r', "\n"))
}

fn section(heading: Option<&str>, lines: &[&str]) -> Option<Unit> {
    let text = lines.concat();
    let location = Location::Section { heading: heading.map(str::to_owned), paragraph: 1 };
    (!text.trim().is_empty()).then(|| Unit::new(location, text))
}

/// Each heading starts a unit; what comes before the first is a unit with no heading. A `#` inside
/// a fenced block is not a heading.
pub fn markdown(text: &str) -> Vec<Unit> {
    let (mut out, mut heading, mut open) = (vec![], None, Vec::new());
    let mut fenced = false;
    for line in text.split_inclusive('\n') {
        fenced ^= line.trim_start().starts_with("```");
        if let Some(next) = heading_of(line.trim_end()).filter(|_| !fenced) {
            out.extend(section(heading, &open));
            (heading, open) = (Some(next), Vec::new());
        }
        open.push(line);
    }
    out.extend(section(heading, &open));
    out
}

/// Units of `size` lines each.
pub fn plain(text: &str, size: usize) -> Vec<Unit> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let unit = |(n, block): (usize, &[&str])| {
        let from = (n * size) as u32 + 1;
        let location = Location::Lines { lines: [from, from + block.len() as u32 - 1] };
        Unit::new(location, block.concat())
    };
    lines.chunks(size.max(1)).enumerate().map(unit).filter(|u| !u.text.trim().is_empty()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(units: &[Unit]) -> Vec<(String, &str)> {
        units.iter().map(|u| (serde_json::to_string(&u.location).unwrap(), u.text.as_str())).collect()
    }

    #[test]
    fn only_clean_utf8_is_text() {
        assert_eq!(decode(b"\xef\xbb\xbfa\r\nb\rc").as_deref(), Some("a\nb\nc"));
        assert_eq!(decode(b"a\0b"), None);
        assert_eq!(decode(b"\xff\xfe"), None);
    }

    #[test]
    fn markdown_is_cut_at_headings_outside_fences() {
        let text = "intro\n# One\na\n```\n# not one\n```\n## Two\nb";
        let units = markdown(text);
        assert_eq!(
            shown(&units),
            [
                (r#"{"heading":null,"paragraph":1}"#.to_owned(), "intro\n"),
                (r#"{"heading":"One","paragraph":1}"#.to_owned(), "# One\na\n```\n# not one\n```\n"),
                (r#"{"heading":"Two","paragraph":1}"#.to_owned(), "## Two\nb"),
            ]
        );
        assert!(markdown("\n\n# Only\n").len() == 1, "a blank start is not a unit");
    }

    #[test]
    fn plain_text_is_cut_every_few_lines() {
        let units = plain("a\nb\n\n\nc\n", 2);
        assert_eq!(
            shown(&units),
            [(r#"{"lines":[1,2]}"#.to_owned(), "a\nb\n"), (r#"{"lines":[5,5]}"#.to_owned(), "c\n")]
        );
    }
}
