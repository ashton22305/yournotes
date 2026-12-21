//! Cuts a page into passages. Each is an exact substring of its page, cut at line boundaries where
//! it can be, so quotes can be checked against it and a table row or equation stays whole.

use crate::llm::estimate_tokens;

/// `target` and `max` are in tokens: a passage is cut near the first and never goes past the second.
pub fn chunk(page: &str, target: usize, max: usize) -> Vec<&str> {
    let (mut out, mut start, mut tokens, mut at) = (vec![], 0, 0, 0);
    for line in page.split_inclusive('\n').flat_map(|line| pieces(line, target, max)) {
        let size = estimate_tokens(line);
        if tokens > 0 && (tokens >= target || tokens + size > max) {
            out.push(page.get(start..at).unwrap_or_default());
            (start, tokens) = (at, 0);
        }
        (tokens, at) = (tokens + size, at + line.len());
    }
    out.push(page.get(start..).unwrap_or_default());
    out.into_iter().map(str::trim).filter(|c| !c.is_empty()).collect()
}

/// The longest start of `text`, in bytes, that stays within `target` tokens.
fn fit(text: &str, target: usize) -> usize {
    let (mut limit, mut ascii, mut other) = (0, 0, 0);
    for c in text.chars() {
        if c.is_ascii() {
            ascii += 1;
        } else {
            other += c.len_utf8();
        }
        if usize::div_ceil(ascii, 3) + other > target {
            break;
        }
        limit += c.len_utf8();
    }
    limit
}

/// A line too long for one passage is cut after sentences, else at spaces.
fn pieces(line: &str, target: usize, max: usize) -> Vec<&str> {
    let mut out = vec![];
    let mut rest = line;
    while estimate_tokens(rest) > max {
        let limit = fit(rest, target);
        let Some((head, _)) = rest.split_at_checked(limit) else { break };
        let cut = head.rfind(". ").map(|i| i + 2).or_else(|| head.rfind(' ').map(|i| i + 1)).unwrap_or(limit);
        let Some((piece, after)) = rest.split_at_checked(cut).filter(|_| cut > 0) else { break };
        out.push(piece);
        rest = after;
    }
    out.push(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const TARGET: usize = 350;
    const MAX: usize = 500;

    #[test]
    fn keeps_lines_whole_and_loses_nothing() {
        let page: String = (0..200).map(|i| format!("Line {i} of the lecture notes here.\n")).collect();
        let chunks = chunk(&page, TARGET, MAX);
        assert!(chunks.len() > 2);
        assert!(chunks.iter().all(|c| page.contains(c) && estimate_tokens(c) <= MAX));
        assert!(chunks.iter().all(|c| c.starts_with("Line ") && c.ends_with("here.")));
        let lines: usize = chunks.iter().map(|c| c.lines().count()).sum();
        assert_eq!(lines, 200);
    }

    #[test]
    fn splits_an_endless_line() {
        let page = "word ".repeat(2000) + &"é".repeat(3000);
        let chunks = chunk(&page, TARGET, MAX);
        assert!(chunks.iter().all(|c| estimate_tokens(c) <= MAX));
    }
}
