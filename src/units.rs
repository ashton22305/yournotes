//! Text and Markdown cut into units of reading: for uploaded files (in the parser) and for notes.

use crate::location::{Location, Unit, heading_at, number_on};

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

/// The mark and length of a line that opens or closes a fenced block, and what follows it.
fn fence(line: &str) -> Option<(char, usize, &str)> {
    let line = line.trim();
    let mark = line.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let after = line.trim_start_matches(mark);
    // Three or more; backticks closed again on the same line are inline code.
    let length = line.len() - after.len();
    (length > 2 && !(mark == '`' && after.contains('`'))).then_some((mark, length, after))
}

/// Takes `open`, the fence a block was opened with, past one more line.
fn follow(open: Option<(char, usize)>, line: &str) -> Option<(char, usize)> {
    let found = fence(line);
    let Some((mark, length)) = open else {
        return found.map(|(mark, length, _)| (mark, length));
    };
    let closes = found.is_some_and(|(m, n, after)| m == mark && n >= length && after.is_empty());
    (!closes).then_some((mark, length))
}

/// The heading that starts at line `n`. An underlined one must follow a blank line or a heading.
fn starting<'a>(lines: &[&'a str], n: usize, clear: bool) -> Option<&'a str> {
    let first = lines.get(n)?;
    let second = lines.get(n + 1).copied().unwrap_or_default();
    heading_at(first, second).filter(|(_, taken)| *taken == 1 || clear).map(|(title, _)| title)
}

/// Each heading starts a unit; what comes before the first is a unit with no heading. A heading
/// inside a fenced block is not one.
pub fn markdown(text: &str, max_heading_chars: usize) -> Vec<Unit> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let (mut out, mut heading, mut open) = (vec![], None, Vec::new());
    let (mut fenced, mut clear) = (None, true);
    for (n, line) in lines.iter().enumerate() {
        fenced = follow(fenced, line);
        let next = starting(&lines, n, clear).filter(|_| fenced.is_none());
        if next.is_some() {
            out.extend(section(heading, &open));
            (heading, open) = (next, Vec::new());
        }
        clear = line.trim().is_empty() || next.is_some();
        open.push(*line);
    }
    out.extend(section(heading, &open));
    number_on(&mut out, max_heading_chars);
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
        let units = markdown(text, 200);
        assert_eq!(
            shown(&units),
            [
                (r#"{"heading":null,"paragraph":1}"#.to_owned(), "intro\n"),
                (r#"{"heading":"One","paragraph":1}"#.to_owned(), "# One\na\n```\n# not one\n```\n"),
                (r#"{"heading":"Two","paragraph":1}"#.to_owned(), "## Two\nb"),
            ]
        );
        assert!(markdown("\n\n# Only\n", 200).len() == 1, "a blank start is not a unit");
    }

    #[test]
    fn underlined_headings_start_units_and_repeated_ones_go_on_counting() {
        let units = markdown("Cells\n=====\none\n\nmore\ntext\n---\n\nParts\n-----\n# Cells\ntwo\n", 200);
        let at: Vec<_> = shown(&units).into_iter().map(|(location, _)| location).collect();
        assert_eq!(
            at,
            [
                r#"{"heading":"Cells","paragraph":1}"#,
                r#"{"heading":"Parts","paragraph":1}"#,
                r#"{"heading":"Cells","paragraph":3}"#,
            ]
        );
    }

    #[test]
    fn a_fence_is_closed_only_by_its_own_kind() {
        let headings = |text| markdown(text, 200).len();
        assert_eq!(headings("~~~\n# install\n~~~\n"), 1);
        assert_eq!(headings("````\n```\n# inside\n````\n"), 1);
        assert_eq!(headings("```\n~~~\n```x\n# inside\n```\n"), 1);
        assert_eq!(headings("```ls``` lists files\n# After\n"), 2);
        assert_eq!(headings("``\n# After\n"), 2);
        assert_eq!(headings("```sh\n# inside\n```\n# After\n"), 2);
    }

    #[test]
    fn plain_text_is_cut_every_few_lines() {
        let units = plain("a\nb\n\n\nc\n", 2);
        assert_eq!(
            shown(&units),
            [(r#"{"lines":[1,2]}"#.to_owned(), "a\nb\n"), (r#"{"lines":[5,5]}"#.to_owned(), "c\n")]
        );
    }

    #[test]
    fn a_long_heading_is_cut_in_the_location_and_left_in_the_text() {
        let units = markdown("# éééé\nbody\n", 3);
        assert_eq!(units[0].location, Location::Section { heading: Some("ééé".into()), paragraph: 1 });
        assert_eq!(units[0].text, "# éééé\nbody\n");
    }
}
