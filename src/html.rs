//! A web page's text, cut at its headings like Markdown. Only the tokenizer is used: no tree is
//! built, no script runs, and images are not read. Runs in the parser's child, on untrusted bytes.

use crate::location::{Location, Unit, number_on};
use crate::parsing::Parsed;
use encoding_rs::{Encoding, UTF_8, WINDOWS_1252};
use html5ever::TokenizerResult;
use html5ever::buffer_queue::BufferQueue;
use html5ever::tokenizer::states::RawKind;
use html5ever::tokenizer::{Tag, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer};
use std::cell::RefCell;

/// Elements whose content is not part of what the page says: code, menus, controls and asides.
const LEFT_OUT: &[&str] = &[
    "script", "style", "title", "textarea", "noscript", "template", "svg", "nav", "footer", "aside", "select", "button",
];
const HEADINGS: &[&str] = &["h1", "h2", "h3", "h4", "h5", "h6"];
/// Elements that end the paragraph before them and the one inside them.
const BLOCKS: &[&str] = &[
    "p",
    "div",
    "li",
    "ul",
    "ol",
    "tr",
    "table",
    "section",
    "article",
    "main",
    "header",
    "blockquote",
    "dl",
    "dt",
    "dd",
    "figure",
    "figcaption",
    "hr",
    "form",
    "fieldset",
    "details",
    "summary",
    "address",
    "body",
];

/// How the tokenizer must read what is inside an element, where that is not as markup.
fn raw_kind(name: &str) -> Option<RawKind> {
    match name {
        "script" => Some(RawKind::ScriptData),
        "style" => Some(RawKind::Rawtext),
        "title" | "textarea" => Some(RawKind::Rcdata),
        _ => None,
    }
}

/// Runs of spaces as one, and no empty lines.
fn tidy(block: &str) -> String {
    let lines = block.lines().map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "));
    lines.filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n")
}

/// What has been read of the page so far.
#[derive(Default)]
struct Page {
    /// The left-out element being passed over, and how many of its name are open.
    left_out: Option<(String, usize)>,
    preformatted: usize,
    in_heading: bool,
    /// The paragraph being gathered.
    block: String,
    heading: Option<String>,
    paragraphs: Vec<String>,
    units: Vec<Unit>,
}

impl Page {
    fn text(&mut self, text: &str) {
        if self.left_out.is_some() {
            return;
        }
        // Outside `pre`, a line break in the source is only a space.
        let plain = self.preformatted == 0;
        let spaced = |c: char| if plain && matches!(c, '\n' | '\t') { ' ' } else { c };
        self.block.extend(text.chars().filter(|&c| c != '\0').map(spaced));
    }

    fn end_paragraph(&mut self) {
        if self.in_heading {
            return;
        }
        let block = std::mem::take(&mut self.block);
        let kept = if self.preformatted > 0 { block.trim_matches('\n').to_owned() } else { tidy(&block) };
        if !kept.trim().is_empty() {
            self.paragraphs.push(kept);
        }
    }

    fn end_section(&mut self) {
        self.end_paragraph();
        let mut parts = std::mem::take(&mut self.paragraphs);
        parts.splice(0..0, self.heading.iter().map(|h| format!("# {h}")));
        if parts.is_empty() {
            return;
        }
        let location = Location::Section { heading: self.heading.clone(), paragraph: 1 };
        self.units.push(Unit::new(location, parts.join("\n\n") + "\n"));
    }

    /// The text gathered since the heading opened is its name.
    fn end_heading(&mut self) {
        if !std::mem::take(&mut self.in_heading) {
            return;
        }
        let title = tidy(&std::mem::take(&mut self.block)).replace('\n', " ");
        if !title.is_empty() {
            self.end_section();
            self.heading = Some(title);
        }
    }

    /// Counts the elements of the left-out one's name, until the last of them closes.
    fn pass_over(&mut self, name: &str, kind: TagKind) {
        let Some((open, depth)) = &mut self.left_out else { return };
        if open != name {
            return;
        }
        match kind {
            TagKind::StartTag => *depth += 1,
            TagKind::EndTag => *depth -= 1,
        }
        if *depth == 0 {
            self.left_out = None;
        }
    }

    fn start_tag(&mut self, name: &str) {
        if LEFT_OUT.contains(&name) {
            self.left_out = Some((name.to_owned(), 1));
        } else if HEADINGS.contains(&name) {
            self.end_heading();
            self.end_paragraph();
            self.in_heading = true;
        } else {
            self.inline_or_block(name);
            self.preformatted += usize::from(name == "pre");
        }
    }

    fn end_tag(&mut self, name: &str) {
        if HEADINGS.contains(&name) {
            self.end_heading();
        } else if name == "pre" {
            self.end_paragraph();
            self.preformatted = self.preformatted.saturating_sub(1);
        } else {
            self.inline_or_block(name);
        }
    }

    fn inline_or_block(&mut self, name: &str) {
        match name {
            "br" => self.block.push('\n'),
            "td" | "th" => self.block.push(' '),
            "pre" => self.end_paragraph(),
            _ if BLOCKS.contains(&name) => self.end_paragraph(),
            _ => {}
        }
    }

    fn tag(&mut self, tag: &Tag) -> TokenSinkResult<()> {
        let name = &*tag.name;
        let opens = tag.kind == TagKind::StartTag;
        if self.left_out.is_some() {
            self.pass_over(name, tag.kind);
        } else if !opens {
            self.end_tag(name);
        } else if !(tag.self_closing && LEFT_OUT.contains(&name)) {
            self.start_tag(name);
        }
        match raw_kind(name).filter(|_| opens && !tag.self_closing) {
            Some(kind) => TokenSinkResult::RawData(kind),
            None => TokenSinkResult::Continue,
        }
    }

    fn finish(mut self) -> Vec<Unit> {
        // A heading never closed is text like any other.
        self.in_heading = false;
        self.end_section();
        number_on(&mut self.units);
        self.units
    }
}

struct Sink(RefCell<Page>);

impl TokenSink for Sink {
    type Handle = ();

    fn process_token(&self, token: Token, _: u64) -> TokenSinkResult<()> {
        match token {
            Token::TagToken(tag) => return self.0.borrow_mut().tag(&tag),
            Token::CharacterTokens(text) => self.0.borrow_mut().text(&text),
            _ => {}
        }
        TokenSinkResult::Continue
    }
}

/// The character set a page names for itself, if it names one.
fn declared(bytes: &[u8]) -> Option<&'static Encoding> {
    const MARK: &[u8] = b"charset=";
    let at = bytes.windows(MARK.len()).position(|w| w.eq_ignore_ascii_case(MARK))?;
    let rest = bytes.get(at + MARK.len()..)?;
    let rest = rest.strip_prefix(b"\"").or_else(|| rest.strip_prefix(b"'")).unwrap_or(rest);
    let label = rest.split(|b| !(b.is_ascii_alphanumeric() || b"-_".contains(b))).next()?;
    Encoding::for_label(label)
}

/// The page as text. A byte-order mark decides; then bytes that are UTF-8 are read as it; then what
/// the page says of itself; and otherwise the old Western set, as browsers do.
fn decode(bytes: &[u8]) -> String {
    let utf8 = std::str::from_utf8(bytes).is_ok();
    let encoding = if utf8 { UTF_8 } else { declared(bytes).unwrap_or(WINDOWS_1252) };
    encoding.decode(bytes).0.into_owned()
}

const NO_TEXT: &str = "No text was found on that page. A page that needs JavaScript to show its text can't be read.";

/// Runs in the parser's child. `Err` is a reason about the page, in a student's words.
pub fn read(bytes: &[u8]) -> Result<Parsed, String> {
    let tokenizer = Tokenizer::new(Sink(RefCell::default()), Default::default());
    let input = BufferQueue::default();
    input.push_back(decode(bytes).into());
    // It stops only for a script to run, which none is asked to.
    while let TokenizerResult::Script(()) = tokenizer.feed(&input) {}
    tokenizer.end();
    let units = tokenizer.sink.0.into_inner().finish();
    if units.is_empty() {
        return Err(NO_TEXT.to_owned());
    }
    Ok(Parsed { producer: "html".into(), units, media_type: None })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::location::paragraphs;

    fn units(html: &str) -> Vec<(Option<String>, u32, String)> {
        let shown = |u: Unit| match u.location {
            Location::Section { heading, paragraph } => (heading, paragraph, u.text),
            other => panic!("{other:?}"),
        };
        read(html.as_bytes()).unwrap().units.into_iter().map(shown).collect()
    }

    fn texts(html: &str) -> Vec<String> {
        units(html).into_iter().map(|(.., text)| text).collect()
    }

    #[test]
    fn a_page_is_cut_at_its_headings_into_paragraphs() {
        let page = "<!DOCTYPE html><html><head><title>T</title></head><body>
            <p>Intro  &amp;\n more</p>
            <h1>Cells</h1><div>One <b>bold</b><br>two</div><ul><li>a<li>b</ul>
            <h2>Parts<br>of <em>it</em></h2><table><tr><td>x</td><th>y</th></tr></table>
            <h2>Cells</h2></body></html>";
        let expected = [
            (None, 1, "Intro & more\n".to_owned()),
            (Some("Cells".to_owned()), 1, "# Cells\n\nOne bold\ntwo\n\na\n\nb\n".to_owned()),
            (Some("Parts of it".to_owned()), 1, "# Parts of it\n\nx y\n".to_owned()),
            (Some("Cells".to_owned()), 1, "# Cells\n".to_owned()),
        ];
        let mut found = units(page);
        // The repeated heading goes on numbering.
        assert_eq!(found[3].1, 4);
        found[3].1 = 1;
        assert_eq!(found, expected);
        assert_eq!(paragraphs(&found[1].2), ["One bold\ntwo", "a", "b"]);
    }

    #[test]
    fn menus_scripts_and_controls_are_left_out() {
        let page = "<nav><nav>in</nav> still</nav><p>kept<script>if (a<b) '</p>'</script> on</p>
            <style>p{}</style><footer>f</footer><aside>a</aside><noscript>n</noscript><template>t</template>
            <svg><text>s</text></svg><svg/><select><option>o</select><button>b</button><textarea><p>x</textarea>
            <img src=x alt=picture><!-- no --><p>end</p>";
        assert_eq!(texts(page), ["kept on\n\nend\n"]);
    }

    #[test]
    fn what_is_inside_code_and_text_boxes_is_not_markup() {
        for name in ["script", "style", "title", "textarea"] {
            let page = format!("<{name}><{name}></{name}><p>after</p><{name}/>");
            assert_eq!(texts(&page), ["after\n"], "{name}");
        }
    }

    #[test]
    fn preformatted_text_keeps_its_lines() {
        assert_eq!(texts("<p>a</p><pre>\none\n  two\n</pre><p>b\nc</p>"), ["a\n\none\n  two\n\nb c\n"]);
        assert_eq!(texts("a<pre>b  c</pre>d"), ["a\n\nb  c\n\nd\n"]);
    }

    #[test]
    fn unfinished_and_empty_headings_lose_nothing() {
        assert_eq!(texts("<h1>Never closed"), ["Never closed\n"]);
        assert_eq!(units("<p>a</p><h1> </h1><p>b</p>"), [(None, 1, "a\n\nb\n".to_owned())]);
        let two = units("<h1>One<h2>Two</h2>");
        assert_eq!(two.iter().map(|u| u.0.as_deref().unwrap()).collect::<Vec<_>>(), ["One", "Two"]);
        assert_eq!(texts("</pre></h1><p>a\nb</p>"), ["a b\n"]);
    }

    #[test]
    fn a_page_with_no_text_says_so() {
        for page in ["", "<div id=app></div><script>render()</script>"] {
            assert_eq!(read(page.as_bytes()).err().as_deref(), Some(NO_TEXT), "{page}");
        }
    }

    #[test]
    fn older_character_sets_are_read() {
        assert_eq!(decode("é".as_bytes()), "é");
        assert_eq!(decode(b"\xe9"), "é");
        assert_eq!(decode(b"\xff\xfea\0"), "a");
        assert!(decode(b"<meta charset=\"koi8-r\">\xc1").ends_with('а'));
        assert!(decode(b"<meta content='x; CHARSET=iso-8859-7'>\xe1").ends_with('α'));
        assert!(decode(b"<meta charset='koi8-r'>\xc1").ends_with('а'));
        assert!(decode(b"<meta charset=shift_jis>\x82\xa0").ends_with('あ'));
        assert!(decode(b"<meta charset=nonsense>\xe9").ends_with('é'));
        // Valid UTF-8 is read as it, whatever the page claims.
        assert!(decode("<meta charset=koi8-r>é".as_bytes()).ends_with('é'));
    }
}
