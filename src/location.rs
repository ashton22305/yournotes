//! Where in a file or note something is: the shapes in docs/contracts.md. The unit of reading (a
//! page, a slide, a section, a block of lines) has one, and a passage or citation narrows it.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Location {
    Page { page: u32 },
    Slide { slide: u32 },
    Section { heading: Option<String>, paragraph: u32 },
    Lines { lines: [u32; 2] },
}

/// What one unit of a file or note says, and where it is.
#[derive(Clone, Serialize, Deserialize)]
pub struct Unit {
    pub location: Location,
    pub text: String,
    /// The unit may hold more than its text: little text, unreadable characters or large images.
    #[serde(default)]
    pub flagged: bool,
}

impl Unit {
    pub fn new(location: Location, text: impl Into<String>) -> Self {
        Self { location, text: text.into(), flagged: false }
    }
}

/// A heading line of Markdown: `#` marks and a space.
pub fn heading_of(line: &str) -> Option<&str> {
    let rest = line.strip_prefix('#')?.trim_start_matches('#');
    rest.strip_prefix(' ').map(str::trim)
}

/// A line that makes the line of text above it a heading: all `=` or all `-`.
fn underlines(line: &str) -> bool {
    let line = line.trim_end();
    !line.is_empty() && (line.chars().all(|c| c == '=') || line.chars().all(|c| c == '-'))
}

/// The text of a line that can be underlined into a heading: not a list, quote, table or code.
fn titled(line: &str) -> Option<&str> {
    let text = line.trim();
    let other = text.starts_with(['-', '*', '+', '>', '|', '#', '`', '~']) || line.starts_with("    ");
    (!text.is_empty() && !other && !underlines(text)).then_some(text)
}

/// The heading that begins at `first`, the line before `second`, and how many lines it takes.
pub fn heading_at<'a>(first: &'a str, second: &str) -> Option<(&'a str, usize)> {
    if let Some(title) = heading_of(first.trim_end()) {
        return Some((title, 1));
    }
    titled(first).filter(|_| underlines(second)).map(|title| (title, 2))
}

/// Sections that share a heading go on numbering their paragraphs, so that a location names one.
pub fn number_on(units: &mut [Unit], max_heading_chars: usize) {
    let mut next: HashMap<Option<String>, u32> = HashMap::new();
    for unit in units {
        let Location::Section { heading, paragraph } = &mut unit.location else { continue };
        // A location is copied onto every passage, so a heading in one is bounded.
        *heading = heading.as_deref().map(|h| h.chars().take(max_heading_chars).collect());
        let from = next.entry(heading.clone()).or_insert(1);
        *paragraph = *from;
        *from += paragraphs(&unit.text).len().max(1) as u32;
    }
}

/// The paragraphs of a section: runs of lines between blank lines. Only the first lines can be the
/// section's heading; a `#` further down is code or a table.
pub fn paragraphs(text: &str) -> Vec<String> {
    let (mut out, mut open) = (Vec::<String>::new(), false);
    let mut lines = text.lines();
    let (first, second) = (lines.next().unwrap_or_default(), lines.next().unwrap_or_default());
    let headed = heading_at(first, second).map_or(0, |(_, taken)| taken);
    for line in text.lines().skip(headed) {
        if line.trim().is_empty() {
            open = false;
            continue;
        }
        match out.last_mut().filter(|_| open) {
            Some(last) => last.extend(["\n", line]),
            None => out.push(line.to_owned()),
        }
        open = true;
    }
    out
}

fn newlines(text: &str) -> u32 {
    text.matches('\n').count() as u32
}

impl Location {
    /// The location of the passage `text[start..start + len]` of the unit that is here.
    pub fn narrowed(&self, text: &str, start: usize, len: usize) -> Self {
        let before = text.get(..start).unwrap_or_default();
        match self {
            Self::Lines { lines: [from, _] } => {
                let first = from + newlines(before);
                let last = first + newlines(text.get(start..start + len).unwrap_or_default());
                Self::Lines { lines: [first, last] }
            }
            Self::Section { heading, paragraph } => {
                let first_line = text.get(start..).and_then(|rest| rest.lines().next()).unwrap_or_default();
                let through = paragraphs(&format!("{before}{first_line}")).len() as u32;
                Self::Section { heading: heading.clone(), paragraph: paragraph + through.saturating_sub(1) }
            }
            other => other.clone(),
        }
    }

    /// A section's passage may run over several paragraphs: the one that `holds` the quoted words
    /// is the one to name. Other locations stay as they are.
    pub fn at_quote(&self, passage: &str, holds: impl Fn(&str) -> bool) -> Self {
        let Self::Section { heading, paragraph } = self else {
            return self.clone();
        };
        let further = paragraphs(passage).iter().position(|p| holds(p)).unwrap_or(0) as u32;
        Self::Section { heading: heading.clone(), paragraph: paragraph + further }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "# Cells\n\nFirst one\nstill first\n\nSecond one\n\n# set y\nThird one\n";

    fn section(paragraph: u32) -> Location {
        Location::Section { heading: Some("Cells".into()), paragraph }
    }

    fn at(needle: &str) -> usize {
        TEXT.find(needle).unwrap()
    }

    #[test]
    fn each_shape_is_written_as_the_contract_says() {
        let shapes = [
            (Location::Page { page: 3 }, r#"{"page":3}"#),
            (Location::Slide { slide: 5 }, r#"{"slide":5}"#),
            (section(2), r#"{"heading":"Cells","paragraph":2}"#),
            (Location::Section { heading: None, paragraph: 1 }, r#"{"heading":null,"paragraph":1}"#),
            (Location::Lines { lines: [4, 9] }, r#"{"lines":[4,9]}"#),
        ];
        for (location, json) in shapes {
            assert_eq!(serde_json::to_string(&location).unwrap(), json);
            assert_eq!(serde_json::from_str::<Location>(json).unwrap(), location);
        }
    }

    #[test]
    fn a_heading_is_marks_and_a_space() {
        assert_eq!(heading_of("# One "), Some("One"));
        assert_eq!(heading_of("###### Six"), Some("Six"));
        assert_eq!(heading_of("#none"), None);
        assert_eq!(heading_of("plain"), None);
        assert_eq!(heading_of(" plain"), None);
    }

    #[test]
    fn paragraphs_are_split_at_blank_lines_and_the_heading_is_not_one() {
        assert_eq!(paragraphs(TEXT), ["First one\nstill first", "Second one", "# set y\nThird one"]);
    }

    #[test]
    fn a_line_underlined_is_a_heading_too() {
        assert_eq!(heading_at("Title\n", "===\n"), Some(("Title", 2)));
        assert_eq!(heading_at("Title", "--- "), Some(("Title", 2)));
        assert_eq!(heading_at("# One", "text"), Some(("One", 1)));
        for (first, second) in
            [("- item", "---"), ("| a |", "---"), ("", "---"), ("===", "==="), ("Title", "-=-"), ("Title", "")]
        {
            assert_eq!(heading_at(first, second), None, "{first:?} over {second:?}");
        }
        assert_eq!(paragraphs("Title\n=====\nbody\n"), ["body"]);
    }

    #[test]
    fn sections_of_the_same_name_are_numbered_on() {
        let unit = |heading: &str, text: &str| {
            Unit::new(Location::Section { heading: Some(heading.into()), paragraph: 1 }, text)
        };
        let mut units = [unit("a", "one\n\ntwo"), unit("b", "x"), unit("a", "# a\n"), unit("a", "three")];
        number_on(&mut units, 200);
        let numbers: Vec<_> =
            units.iter().map(|u| serde_json::to_value(&u.location).unwrap()["paragraph"].clone()).collect();
        assert_eq!(numbers, [1, 1, 3, 4]);
    }

    #[test]
    fn a_passage_is_in_the_paragraph_it_starts_in() {
        let unit = section(1);
        assert_eq!(unit.narrowed(TEXT, 0, 5), section(1));
        assert_eq!(unit.narrowed(TEXT, at("still"), 5), section(1));
        assert_eq!(unit.narrowed(TEXT, at("Second"), 5), section(2));
        assert_eq!(unit.narrowed(TEXT, at("Third"), 5), section(3));
        assert_eq!(section(4).narrowed(TEXT, at("Second"), 5), section(5));
    }

    #[test]
    fn a_passage_has_the_lines_it_covers() {
        let unit = Location::Lines { lines: [11, 20] };
        let start = at("First");
        let len = "First one\nstill first".len();
        assert_eq!(unit.narrowed(TEXT, start, len), Location::Lines { lines: [13, 14] });
        assert_eq!(Location::Page { page: 2 }.narrowed(TEXT, start, len), Location::Page { page: 2 });
    }

    #[test]
    fn a_quote_names_its_own_paragraph() {
        let holds = |word: &'static str| move |p: &str| p.contains(word);
        assert_eq!(section(2).at_quote(TEXT, holds("Second")), section(3));
        assert_eq!(section(2).at_quote(TEXT, holds("nowhere")), section(2));
        let page = Location::Page { page: 1 };
        assert_eq!(page.at_quote(TEXT, holds("Second")), page);
    }
}
