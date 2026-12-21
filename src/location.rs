//! Where in a file or note something is: the shapes in docs/contracts.md. The unit of reading (a
//! page, a slide, a section, a block of lines) has one, and a passage or citation narrows it.

use serde::{Deserialize, Serialize};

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

/// A heading line of Markdown: one to six `#` and a space.
pub fn heading_of(line: &str) -> Option<&str> {
    let rest = line.trim_start_matches('#');
    let marks = line.len() - rest.len();
    (1..=6).contains(&marks).then(|| rest.strip_prefix(' ')).flatten().map(str::trim)
}

/// The paragraphs of a section: runs of lines between blank lines and headings.
pub fn paragraphs(text: &str) -> Vec<String> {
    let (mut out, mut open) = (Vec::<String>::new(), false);
    for line in text.lines() {
        if line.trim().is_empty() || heading_of(line).is_some() {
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

    const TEXT: &str = "# Cells\n\nFirst one\nstill first\n\nSecond one\n\n## Sub\nThird one\n";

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
    fn a_heading_is_one_to_six_marks_and_a_space() {
        assert_eq!(heading_of("# One "), Some("One"));
        assert_eq!(heading_of("###### Six"), Some("Six"));
        assert_eq!(heading_of("####### Seven"), None);
        assert_eq!(heading_of("#none"), None);
        assert_eq!(heading_of("plain"), None);
        assert_eq!(heading_of(" plain"), None);
    }

    #[test]
    fn paragraphs_are_split_at_blank_lines_and_headings() {
        assert_eq!(paragraphs(TEXT), ["First one\nstill first", "Second one", "Third one"]);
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
