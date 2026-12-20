//! Is this quote really in the passage? No fuzzy matching. Both ends must fall on boundaries from
//! an allow-list, so a quote cannot drop a sign, a negation symbol, a digit group or an exponent.

use unicode_normalization::UnicodeNormalization;

#[derive(Clone, Copy)]
struct Unit {
    c: char,
    /// A line break comes before this character.
    line_start: bool,
    /// A hyphen that broke a word across lines: it may be present or absent in a quote.
    optional: bool,
}

/// NFC, then only folds that cannot change meaning.
fn fold(text: &str) -> Vec<char> {
    let mut chars: Vec<char> = Vec::with_capacity(text.len());
    for c in text.nfc() {
        match c {
            // Invisible characters.
            '\u{200b}'..='\u{200d}' | '\u{2060}' | '\u{feff}' => {}
            // pdfium marks a line-break hyphen with these.
            '\u{fffe}' | '\u{2}' => chars.push('\u{ad}'),
            '\u{fb00}'..='\u{fb06}' | '\u{ff01}'..='\u{ff5e}' | '\u{2026}' => chars.extend(std::iter::once(c).nfkc()),
            '\u{2010}' | '\u{2011}' | '\u{2212}' => chars.push('-'),
            '\u{2018}' | '\u{2019}' => chars.push('\''),
            '\u{201c}' | '\u{201d}' => chars.push('"'),
            c => chars.push(c),
        }
    }
    chars
}

/// The index of the first character after the whitespace that starts at `from`.
fn skip_space(chars: &[char], from: usize) -> usize {
    from + chars.iter().skip(from).take_while(|c| c.is_whitespace()).count()
}

/// A hyphen that broke a word across lines. Two letters on each side, so that `x-` / `y` stays a
/// subtraction.
fn breaks_word(chars: &[char], i: usize, next: usize, space: bool) -> bool {
    let letter = |k: usize| chars.get(k).is_some_and(|c| c.is_alphabetic());
    let c = chars[i];
    let hyphen = c == '-' || c == '\u{ad}';
    let around = i >= 2 && letter(i - 1) && letter(i - 2) && letter(next) && letter(next + 1);
    hyphen && !space && around && (next > i + 1 || c == '\u{ad}')
}

fn push_unit(out: &mut Vec<Unit>, c: char, line_start: bool, space: bool, optional: bool) {
    if space && !out.is_empty() {
        out.push(Unit { c: ' ', line_start, optional: false });
    }
    out.push(Unit { c: if c == '\u{ad}' { '-' } else { c }, line_start, optional });
}

/// Whitespace collapsed to one space, and words broken across lines rejoined. Superscripts,
/// fractions and the like are never folded.
fn units(text: &str) -> Vec<Unit> {
    let chars = fold(text);
    let mut out: Vec<Unit> = Vec::with_capacity(chars.len());
    let (mut line_start, mut space, mut i) = (true, false, 0);
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            (space, i) = (true, i + 1);
            line_start |= matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}');
            continue;
        }
        let next = skip_space(&chars, i + 1);
        let breaks = breaks_word(&chars, i, next, space);
        push_unit(&mut out, c, line_start, space, breaks);
        (space, line_start) = (false, false);
        i = if breaks { next } else { i + 1 };
    }
    out
}

fn quote_chars(quote: &str) -> Vec<char> {
    units(quote).into_iter().map(|u| u.c).collect()
}

/// Where the quote ends if it starts at `from`.
fn match_at(text: &[Unit], from: usize, wanted: &[char]) -> Option<usize> {
    let (mut i, mut j) = (from, 0);
    while j < wanted.len() {
        let unit = text.get(i)?;
        if unit.c == wanted[j] {
            j += 1;
        } else if !unit.optional {
            return None;
        }
        i += 1;
    }
    Some(i)
}

const OPENING: &str = "([{\"'\u{ab}\u{2022}\u{25e6}\u{25aa}\u{2014}";
const CLOSING: &str = ".,;:!?)]}\"'\u{bb}\u{2014}";
/// Detached symbols that apply to what follows them.
const PREFIX: &str =
    "\u{ac}~\u{223c}\u{2204}\u{2209}\u{2260}<>=\u{2264}\u{2265}\u{b1}\u{2248}\u{2200}\u{2203}\u{221a}\u{d7}+-/*^";
/// Detached symbols that apply to what comes before them.
const SUFFIX: &str = "%\u{2030}\u{b0}^\u{d7}\u{b1}\u{2032}\u{2033}\u{b2}\u{b3}\u{b9}+-/*=<>\u{2264}\u{2265}\u{2260}";

fn digits_from(text: &[Unit], from: usize) -> usize {
    text.iter().skip(from).take_while(|u| u.c.is_ascii_digit()).count()
}

/// Steps back over opening marks. None when one is a minus sign.
fn before_openers(text: &[Unit], from: usize) -> Option<usize> {
    let mut i = from;
    while i > 0 && OPENING.contains(text[i - 1].c) {
        // A dash before a number may be a minus sign.
        if text[i - 1].c == '\u{2014}' && text[from].c.is_numeric() {
            return None;
        }
        i -= 1;
    }
    Some(i)
}

/// "x = 5" may be quoted from "5" only if the operator is kept: "= 5" is refused too.
fn operator_before(text: &[Unit], i: usize, before: char) -> bool {
    let detached = i < 3 || text[i - 3].c == ' ';
    PREFIX.contains(before) && (detached || "\u{ac}~\u{2260}<>\u{2264}\u{2265}\u{221a}".contains(before))
}

fn starts_cleanly(text: &[Unit], from: usize) -> bool {
    let Some(i) = before_openers(text, from) else { return false };
    if i == 0 || text[i].line_start {
        return true;
    }
    if text[i - 1].c != ' ' {
        return i < from && text[i].c == '\u{2014}';
    }
    let Some(before) = i.checked_sub(2).map(|k| text[k].c) else { return true };
    // "2 500" is one number.
    let split_number = text[from].c.is_numeric() && before.is_ascii_digit() && digits_from(text, from) == 3;
    !operator_before(text, i, before) && !split_number
}

/// Steps forward over closing marks. None when one is a dash after a number.
fn after_closers(text: &[Unit], end: usize) -> Option<usize> {
    let last_numeric = text[end - 1].c.is_numeric();
    let mut i = end;
    while text.get(i).is_some_and(|u| CLOSING.contains(u.c)) {
        if text[i].c == '\u{2014}' && last_numeric {
            return None;
        }
        i += 1;
    }
    Some(i)
}

fn operator_after(text: &[Unit], i: usize, after: char) -> bool {
    let detached = text.get(i + 2).is_none_or(|u| u.c == ' ');
    SUFFIX.contains(after) && (detached || "%\u{b0}^\u{b2}\u{b3}\u{b9}".contains(after))
}

fn ends_cleanly(text: &[Unit], end: usize) -> bool {
    let Some(i) = after_closers(text, end) else { return false };
    let Some(next) = text.get(i) else { return true };
    if next.line_start {
        return true;
    }
    if next.c != ' ' {
        return i > end && text[i - 1].c == '\u{2014}';
    }
    let Some(after) = text.get(i + 1) else { return true };
    let split_number = text[end - 1].c.is_numeric() && i == end && digits_from(text, i + 1) == 3;
    after.line_start || (!operator_after(text, i, after.c) && !split_number)
}

/// An equation, or a word of `letters` letters or more.
fn substantial(wanted: &[char], letters: usize) -> bool {
    let equation = wanted.iter().position(|&c| c == '=').is_some_and(|k| {
        wanted[..k].iter().any(|c| c.is_alphanumeric()) && wanted[k..].iter().any(|c| c.is_alphanumeric())
    });
    let mut run = 0;
    equation
        || wanted.iter().any(|c| {
            run = if c.is_alphabetic() { run + 1 } else { 0 };
            run >= letters
        })
}

/// The numbers of the quote check, from the configuration.
#[derive(Clone, Copy)]
pub struct Quote {
    /// A quote shorter than this must be a whole line with real content...
    pub short: usize,
    /// ...an equation, or a word of this many letters.
    pub word_letters: usize,
    /// A longer quote is refused.
    pub max_chars: usize,
    /// A quote with fewer letters and digits than this is refused, however long.
    pub min_alphanumeric: usize,
}

fn whole_line(text: &[Unit], from: usize, end: usize) -> bool {
    text[from].line_start
        && text.get(end).is_none_or(|u| u.line_start)
        && !text[from + 1..end].iter().any(|u| u.line_start)
}

/// Whether the quote, matched from `from`, starts and ends cleanly (and is a whole line if short).
fn matches_at(text: &[Unit], from: usize, wanted: &[char], short: bool) -> bool {
    if text[from].c != wanted[0] || !starts_cleanly(text, from) {
        return false;
    }
    let Some(end) = match_at(text, from, wanted) else { return false };
    ends_cleanly(text, end) && (!short || whole_line(text, from, end))
}

/// `short` is the length under which a quote must be a whole line with real content: an equation,
/// or a word of `word_letters` letters or more.
pub fn found_in(passage: &str, quote: &str, limits: Quote) -> bool {
    let Quote { short, word_letters, max_chars, min_alphanumeric } = limits;
    if quote.chars().count() > max_chars {
        return false;
    }
    let wanted = quote_chars(quote);
    let short = wanted.len() < short;
    let real = wanted.iter().filter(|c| c.is_alphanumeric()).count() >= min_alphanumeric;
    if !real || (short && !substantial(&wanted, word_letters)) {
        return false;
    }
    let text = units(passage);
    (0..text.len()).any(|from| matches_at(&text, from, &wanted, short))
}

#[cfg(test)]
mod tests {
    use super::{Quote, found_in as check};

    fn found_in(passage: &str, quote: &str) -> bool {
        check(passage, quote, Quote { short: 15, word_letters: 6, max_chars: 8000, min_alphanumeric: 3 })
    }

    const TEXT: &str = "Mitosis\nCells divide in four phases.\nThe photo-\nsynthesis rate is well-\nknown.";

    #[test]
    fn accepts_faithful_quotes() {
        for quote in [
            "Cells divide in four phases.",
            "Cells  divide\nin four phases",
            "The photosynthesis rate",
            "rate is well-known.",
            "Mitosis",
        ] {
            assert!(found_in(TEXT, quote), "{quote}");
        }
        assert!(found_in("Energy:\nE = mc^2\n", "E = mc^2"));
        assert!(found_in("The \u{fb01}rst law of motion applies.", "The first law of motion"));
        assert!(found_in("Heat \u{201c}flows\u{201d} from hot to cold.", "\"flows\" from hot to cold"));
    }

    #[test]
    fn rejects_what_is_not_there() {
        for quote in ["Cells divide in five phases.", "divide in four phase", "ells divide in four", "phases."] {
            assert!(!found_in(TEXT, quote), "{quote}");
        }
    }

    #[test]
    fn a_quote_cannot_drop_meaning() {
        for (passage, quote) in [
            ("The result is \u{ac} permitted here today.", "permitted here today."),
            ("The temperature was - 40 degrees in winter.", "40 degrees in winter."),
            ("The town has 2 500 residents in total.", "500 residents in total."),
            ("The town has 2 500 residents in total.", "The town has 2"),
            ("The charge is 3.5 coulombs per plate.", "5 coulombs per plate."),
            ("The yield rose by nearly 40 % last year.", "The yield rose by nearly 40"),
            ("The area grows as the side squared N^2 overall.", "The area grows as the side squared N"),
            ("The limit is x \u{2264} 100 for every sample.", "100 for every sample."),
            ("Set the value to 1,000 before starting.", "Set the value to 1"),
        ] {
            assert!(!found_in(passage, quote), "{quote} in {passage}");
        }
    }

    #[test]
    fn short_quotes_must_be_whole_lines() {
        assert!(!found_in("Cells have a nucleus inside.", "nucleus"));
        assert!(found_in("Parts\nnucleus\nmembrane", "nucleus"));
        assert!(!found_in("a\nthe\nb", "the"));
    }

    #[test]
    fn a_quote_must_hold_real_content_and_not_be_endless() {
        let passage = "----- a -----\nCells divide in four phases of growth.\n";
        assert!(!found_in(passage, "----- a -----"), "dashes around one letter");
        let long = "Cells divide in four phases of growth. ".repeat(300);
        let limits = Quote { short: 15, word_letters: 6, max_chars: 100, min_alphanumeric: 3 };
        assert!(!check(&long, &long, limits), "too long");
        assert!(check(passage, "Cells divide in four phases of growth.", limits));
    }
}
