//! The grounding kernel.
//!
//! `VerifiedAnswer` has private fields and no `Deserialize`. [`seal`] is the only constructor,
//! and it re-checks every citation itself, so no component can save or show a claim whose
//! quote is not in a passage that was given to the model for this question.
//!
//! ```compile_fail
//! use yn_contracts::{grounding::VerifiedAnswer, model::Outcome};
//! let answer = VerifiedAnswer { claims: vec![], outcome: Outcome::Answered };
//! ```

use crate::ids::{ChunkId, SourceId};
use crate::limits::MIN_QUOTE_CHARS;
use crate::model::{ClaimKind, Locator, Outcome, Passage};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use unicode_normalization::UnicodeNormalization;

/// Passages given to the model for one request, addressed as `E1`, `E2`, ...
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Evidence {
    items: Vec<Passage>,
}

impl Evidence {
    pub fn new(items: Vec<Passage>) -> Self {
        Self { items }
    }

    pub fn iter(&self) -> impl Iterator<Item = (String, &Passage)> {
        self.items.iter().enumerate().map(|(i, p)| (format!("E{}", i + 1), p))
    }

    pub fn get(&self, alias: &str) -> Option<&Passage> {
        let digits = alias.strip_prefix('E')?;
        if digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        self.items.get(digits.parse::<usize>().ok()?.checked_sub(1)?)
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answerable {
    Full,
    Partial,
    None,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftCitation {
    pub evidence: String,
    pub quote: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftClaim {
    pub id: String,
    pub text: String,
    pub kind: ClaimKind,
    #[serde(default)]
    pub steps: Vec<String>,
    pub citations: Vec<DraftCitation>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Draft {
    pub answerable: Answerable,
    pub claims: Vec<DraftClaim>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rejection {
    EmptyClaim,
    DuplicateId,
    NoCitation,
    UnknownEvidence,
    QuoteTooShort,
    QuoteNotFound,
    DerivedWithoutSteps,
    Unsupported,
}

fn squash(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn canonical(text: &str) -> String {
    text.nfkc()
        .filter(|c| *c != '\u{ad}')
        .collect::<String>()
        .replace("\r\n", "\n")
}

/// Rejoins words hyphenated across a line break, either dropping or keeping the hyphen.
fn join_hyphenated(text: &str, keep_hyphen: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("-\n") {
        let after = rest[at + 2..].trim_start_matches([' ', '\t']);
        let before_is_letter = rest[..at].chars().next_back().is_some_and(char::is_alphabetic);
        if before_is_letter && after.chars().next().is_some_and(char::is_alphabetic) {
            out.push_str(&rest[..at]);
            if keep_hyphen {
                out.push('-');
            }
            rest = after;
        } else {
            out.push_str(&rest[..at + 2]);
            rest = &rest[at + 2..];
        }
    }
    out.push_str(rest);
    out
}

/// Exact match after normalizing Unicode, whitespace and line-break hyphens. Never fuzzy.
pub fn check_quote(passage: &str, quote: &str) -> Result<(), Rejection> {
    let passage = canonical(passage);
    let quote = canonical(quote);
    let wanted = squash(&join_hyphenated(&quote, false));
    if wanted.is_empty() {
        return Err(Rejection::QuoteTooShort);
    }
    let whole_line = passage.lines().any(|line| squash(line) == wanted);
    if wanted.chars().count() < MIN_QUOTE_CHARS && !whole_line {
        return Err(Rejection::QuoteTooShort);
    }
    let found = whole_line
        || [false, true]
            .into_iter()
            .any(|keep| squash(&join_hyphenated(&passage, keep)).contains(&squash(&join_hyphenated(&quote, keep))));
    if found { Ok(()) } else { Err(Rejection::QuoteNotFound) }
}

/// Everything code can check without a model. Run this before spending a verifier call.
pub fn check_claim(evidence: &Evidence, claim: &DraftClaim) -> Result<(), Rejection> {
    if claim.id.trim().is_empty() || claim.text.trim().is_empty() {
        return Err(Rejection::EmptyClaim);
    }
    if claim.kind == ClaimKind::Derived && claim.steps.iter().all(|s| s.trim().is_empty()) {
        return Err(Rejection::DerivedWithoutSteps);
    }
    if claim.citations.is_empty() {
        return Err(Rejection::NoCitation);
    }
    for citation in &claim.citations {
        let passage = evidence.get(&citation.evidence).ok_or(Rejection::UnknownEvidence)?;
        check_quote(&passage.text, &citation.quote)?;
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedCitation {
    chunk_id: ChunkId,
    source_id: SourceId,
    source_title: String,
    locator: Locator,
    quote: String,
}

impl VerifiedCitation {
    pub fn chunk_id(&self) -> ChunkId {
        self.chunk_id
    }
    pub fn source_id(&self) -> SourceId {
        self.source_id
    }
    pub fn source_title(&self) -> &str {
        &self.source_title
    }
    pub fn locator(&self) -> &Locator {
        &self.locator
    }
    pub fn quote(&self) -> &str {
        &self.quote
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedClaim {
    id: String,
    text: String,
    kind: ClaimKind,
    steps: Vec<String>,
    citations: Vec<VerifiedCitation>,
}

impl VerifiedClaim {
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn text(&self) -> &str {
        &self.text
    }
    pub fn kind(&self) -> ClaimKind {
        self.kind
    }
    pub fn steps(&self) -> &[String] {
        &self.steps
    }
    pub fn citations(&self) -> &[VerifiedCitation] {
        &self.citations
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedAnswer {
    outcome: Outcome,
    claims: Vec<VerifiedClaim>,
}

impl VerifiedAnswer {
    pub fn not_in_material() -> Self {
        Self {
            outcome: Outcome::NotInMaterial,
            claims: vec![],
        }
    }
    pub fn outcome(&self) -> Outcome {
        self.outcome
    }
    pub fn claims(&self) -> &[VerifiedClaim] {
        &self.claims
    }
}

/// `supported` holds the claim ids the verifier approved; a missing verdict is unsupported.
///
/// Pass every claim of the draft, including failed ones, so that dropping one yields `Partial`.
pub fn seal(
    evidence: &Evidence,
    draft: &Draft,
    supported: &HashSet<String>,
) -> (VerifiedAnswer, Vec<(String, Rejection)>) {
    if draft.answerable == Answerable::None {
        return (VerifiedAnswer::not_in_material(), vec![]);
    }
    let mut seen = HashSet::new();
    let mut duplicated = HashSet::new();
    for claim in &draft.claims {
        if !seen.insert(claim.id.as_str()) {
            duplicated.insert(claim.id.as_str());
        }
    }

    let (mut claims, mut rejected) = (vec![], vec![]);
    for claim in &draft.claims {
        let verdict = if duplicated.contains(claim.id.as_str()) {
            Err(Rejection::DuplicateId)
        } else {
            check_claim(evidence, claim).and_then(|()| {
                if supported.contains(&claim.id) {
                    Ok(())
                } else {
                    Err(Rejection::Unsupported)
                }
            })
        };
        match verdict {
            Err(reason) => rejected.push((claim.id.clone(), reason)),
            Ok(()) => claims.push(VerifiedClaim {
                id: claim.id.clone(),
                text: claim.text.clone(),
                kind: claim.kind,
                steps: claim.steps.clone(),
                citations: claim
                    .citations
                    .iter()
                    .filter_map(|c| {
                        evidence.get(&c.evidence).map(|p| VerifiedCitation {
                            chunk_id: p.chunk_id,
                            source_id: p.source_id,
                            source_title: p.source_title.clone(),
                            locator: p.locator.clone(),
                            quote: c.quote.clone(),
                        })
                    })
                    .collect(),
            }),
        }
    }

    let outcome = if claims.is_empty() {
        Outcome::NotInMaterial
    } else if !rejected.is_empty() || draft.answerable == Answerable::Partial {
        Outcome::Partial
    } else {
        Outcome::Answered
    };
    (VerifiedAnswer { outcome, claims }, rejected)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "Mitosis\nCells divide in four phases.\nThe photo-\nsynthesis rate is well-\nknown.";

    fn evidence() -> Evidence {
        Evidence::new(vec![Passage {
            chunk_id: ChunkId::new(),
            source_id: SourceId::new(),
            source_title: "Lecture 4".into(),
            seq: 0,
            locator: Locator::Page { page: 3 },
            heading_path: String::new(),
            text: TEXT.into(),
        }])
    }

    fn claim(id: &str, alias: &str, quote: &str) -> DraftClaim {
        DraftClaim {
            id: id.into(),
            text: "A claim".into(),
            kind: ClaimKind::Stated,
            steps: vec![],
            citations: vec![DraftCitation {
                evidence: alias.into(),
                quote: quote.into(),
            }],
        }
    }

    fn draft(claims: Vec<DraftClaim>) -> Draft {
        Draft {
            answerable: Answerable::Full,
            claims,
        }
    }

    fn approve(ids: &[&str]) -> HashSet<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }

    const GOOD: &str = "Cells divide in four phases.";

    #[test]
    fn quote_normalization() {
        for quote in [
            GOOD,
            "Cells  divide\nin four phases.",
            "The photosynthesis rate",
            "rate is well-known.",
            "Mitosis",
        ] {
            assert_eq!(check_quote(TEXT, quote), Ok(()), "{quote}");
        }
        assert_eq!(
            check_quote("an e\u{fb03}cient process here", "an efficient process here"),
            Ok(())
        );
    }

    #[test]
    fn quotes_are_never_fuzzy() {
        for quote in [
            "Cells divide in five phases.",
            "cells divide in four phases.",
            "Cells divide into four phases.",
        ] {
            assert_eq!(check_quote(TEXT, quote), Err(Rejection::QuoteNotFound), "{quote}");
        }
        for quote in ["", "   ", "divide", "phases."] {
            assert_eq!(check_quote(TEXT, quote), Err(Rejection::QuoteTooShort), "{quote}");
        }
    }

    #[test]
    fn aliases_are_strict() {
        let e = evidence();
        assert!(e.get("E1").is_some());
        for alias in ["E0", "E2", "E01", "E+1", "1", "e1", "E", "E99999999999999999999999"] {
            assert!(e.get(alias).is_none(), "{alias}");
        }
    }

    #[test]
    fn seal_outcomes() {
        let e = evidence();
        let all = draft(vec![claim("a", "E1", GOOD)]);
        assert_eq!(seal(&e, &all, &approve(&["a"])).0.outcome(), Outcome::Answered);
        assert_eq!(seal(&e, &all, &approve(&[])).0.outcome(), Outcome::NotInMaterial);

        let some = draft(vec![claim("a", "E1", GOOD), claim("b", "E1", GOOD)]);
        let (answer, rejected) = seal(&e, &some, &approve(&["a"]));
        assert_eq!(answer.outcome(), Outcome::Partial);
        assert_eq!(rejected, vec![("b".to_string(), Rejection::Unsupported)]);
    }

    #[test]
    fn verifier_approval_cannot_override_code() {
        let e = evidence();
        for bad in [claim("a", "E9", GOOD), claim("a", "E1", "The moon is made of cheese.")] {
            assert!(seal(&e, &draft(vec![bad]), &approve(&["a"])).0.claims().is_empty());
        }
        let twins = draft(vec![claim("a", "E1", GOOD), claim("a", "E1", GOOD)]);
        assert!(seal(&e, &twins, &approve(&["a"])).0.claims().is_empty());
    }

    #[test]
    fn derived_needs_steps() {
        let mut c = claim("a", "E1", GOOD);
        c.kind = ClaimKind::Derived;
        assert_eq!(check_claim(&evidence(), &c), Err(Rejection::DerivedWithoutSteps));
        c.steps = vec!["4 phases x 2".into()];
        assert_eq!(check_claim(&evidence(), &c), Ok(()));
    }
}
