//! The kernel's pipeline against a scripted verifier.

use async_trait::async_trait;
use std::collections::VecDeque;
use std::sync::Mutex;
use yn_contracts::grounding::*;
use yn_contracts::ids::{ChunkId, SourceId};
use yn_contracts::model::{ClaimKind, Locator, Outcome, Passage, Refusal};
use yn_contracts::ports::ChatModel;
use yn_contracts::secret::{LeaseToken, ModelCaller};
use yn_contracts::wire::{ChatRequest, ChatResponse};
use yn_contracts::{Dependency, Error, Result};

const P1: &str = "Mitosis\nCells divide in four phases. Aspirin should not be given to young children.";
const P2: &str = "The mitochondrion is the main site of aerobic respiration.";
const UNCITED: &str = "This passage is never cited by any claim at all.";

/// Replies in order, and records every request.
#[derive(Default)]
struct Script {
    replies: Mutex<VecDeque<Result<ChatResponse>>>,
    seen: Mutex<Vec<ChatRequest>>,
}

impl Script {
    fn new(replies: Vec<Result<&str>>) -> Self {
        let replies = replies
            .into_iter()
            .map(|r| {
                r.map(|c| ChatResponse {
                    content: c.into(),
                    truncated: false,
                })
            })
            .collect();
        Self {
            replies: Mutex::new(replies),
            seen: Mutex::default(),
        }
    }
    fn push(&self, reply: Result<ChatResponse>) {
        self.replies.lock().unwrap().push_back(reply);
    }
    fn calls(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
}

#[async_trait]
impl ChatModel for Script {
    async fn chat(&self, _: &ModelCaller, request: ChatRequest) -> Result<ChatResponse> {
        self.seen.lock().unwrap().push(request);
        self.replies.lock().unwrap().pop_front().expect("unexpected model call")
    }
}

fn caller() -> ModelCaller {
    ModelCaller::Job {
        lease: LeaseToken::new("lease"),
    }
}

fn passage(text: &str) -> Passage {
    Passage {
        chunk_id: ChunkId::new(),
        source_id: SourceId::new(),
        source_title: "Lecture 4".into(),
        seq: 0,
        locator: Locator::Page {
            page: 3.try_into().unwrap(),
        },
        heading_path: String::new(),
        text: text.into(),
    }
}

fn evidence() -> Evidence {
    Evidence::new(vec![passage(P1), passage(P2), passage(UNCITED)]).unwrap()
}

fn claim(id: &str, alias: &str, quote: &str) -> DraftClaim {
    DraftClaim {
        id: id.into(),
        text: format!("Claim {id}"),
        kind: ClaimKind::Stated,
        steps: vec![],
        citations: vec![DraftCitation {
            evidence: alias.into(),
            quote: quote.into(),
        }],
    }
}

fn draft(answerable: Answerable, claims: Vec<DraftClaim>) -> Draft {
    Draft { answerable, claims }
}

const Q: &str = "How do cells divide, given 2 cells?";
const A: &str = "Cells divide in four phases.";
const B: &str = "main site of aerobic respiration.";

fn verdicts(pairs: &[(&str, bool)]) -> String {
    let items: Vec<String> = pairs
        .iter()
        .map(|(id, ok)| format!("{{\"id\":\"{id}\",\"supported\":{ok}}}"))
        .collect();
    format!("{{\"verdicts\":[{}]}}", items.join(","))
}

async fn run(d: Draft, model: &Script) -> Result<VerifiedAnswer> {
    Checked::new(Q, evidence(), d)?.verify(model, &caller()).await?.finish()
}

#[tokio::test]
async fn approved_claims_are_answered_with_their_locations() {
    let model = Script::new(vec![Ok(&verdicts(&[("a", true), ("b", true)]))]);
    let answer = run(
        draft(Answerable::Full, vec![claim("a", "E1", A), claim("b", "E2", B)]),
        &model,
    )
    .await
    .unwrap();
    assert_eq!(answer.outcome(), Outcome::Answered);
    assert!(!answer.incomplete());
    assert_eq!(answer.question(), Q);
    let ids: Vec<&str> = answer.claims().iter().map(|c| c.id()).collect();
    assert_eq!(ids, ["a", "b"]);
    let cited = &answer.claims()[1].citations()[0];
    assert_eq!(cited.source_title(), "Lecture 4");
    assert_eq!(
        cited.locator(),
        &Locator::Page {
            page: 3.try_into().unwrap()
        }
    );
}

#[tokio::test]
async fn the_verifier_sees_the_verbatim_question_and_only_cited_passages_in_full() {
    let model = Script::new(vec![Ok(&verdicts(&[("a", true)]))]);
    let bad = claim("x", "E2", "not a quote from anywhere at all");
    run(draft(Answerable::Full, vec![claim("a", "E1", A), bad]), &model)
        .await
        .unwrap();
    let request = model.seen.lock().unwrap()[0].clone();
    let user = &request.messages[1].content;
    let body: serde_json::Value = serde_json::from_str(user).unwrap();
    assert_eq!(body["question"], Q);
    assert_eq!(
        body["passages"].as_array().unwrap().len(),
        1,
        "only E1 is cited by a claim that passed code checks"
    );
    assert_eq!(body["passages"][0]["text"], P1);
    assert_eq!(
        body["claims"].as_array().unwrap().len(),
        1,
        "claims that failed code checks are not sent"
    );
    assert!(!user.contains(UNCITED) && !user.contains(P2));
    assert_eq!(request.temperature, 0.0);
    assert!(request.format.is_some());
}

#[tokio::test]
async fn some_failed_is_incomplete_and_independent_of_partial() {
    let model = Script::new(vec![Ok(&verdicts(&[("a", true), ("b", false)]))]);
    let answer = run(
        draft(Answerable::Full, vec![claim("a", "E1", A), claim("b", "E2", B)]),
        &model,
    )
    .await
    .unwrap();
    assert_eq!((answer.outcome(), answer.incomplete()), (Outcome::Answered, true));

    let model = Script::new(vec![Ok(&verdicts(&[("a", true)]))]);
    let answer = run(draft(Answerable::Partial, vec![claim("a", "E1", A)]), &model)
        .await
        .unwrap();
    assert_eq!((answer.outcome(), answer.incomplete()), (Outcome::Partial, false));
}

#[tokio::test]
async fn failures_are_errors_never_not_in_material() {
    // Every claim unsupported.
    let model = Script::new(vec![Ok(&verdicts(&[("a", false)]))]);
    assert_eq!(
        run(draft(Answerable::Full, vec![claim("a", "E1", A)]), &model).await,
        Err(Error::Unverified)
    );
    // Every claim fails code checks: no verifier call, still an error.
    let model = Script::new(vec![]);
    assert_eq!(
        run(
            draft(Answerable::Full, vec![claim("a", "E1", "nowhere in the text at all")]),
            &model
        )
        .await,
        Err(Error::Unverified)
    );
    assert_eq!(model.calls(), 0);
    // "full" with no claims is malformed output.
    assert!(matches!(
        run(draft(Answerable::Full, vec![]), &Script::new(vec![])).await,
        Err(Error::Upstream {
            dependency: Dependency::ChatModel,
            ..
        })
    ));
    assert!(matches!(
        run(draft(Answerable::Partial, vec![]), &Script::new(vec![])).await,
        Err(Error::Upstream { .. })
    ));
    // Too many claims.
    let many = (0..=MAX_CLAIMS).map(|i| claim(&format!("c{i}"), "E1", A)).collect();
    assert!(Checked::new(Q, evidence(), draft(Answerable::Full, many)).is_err());
    // A model error is returned unchanged.
    let model = Script::new(vec![Err(Error::Unavailable(Dependency::ChatModel))]);
    assert_eq!(
        run(draft(Answerable::Full, vec![claim("a", "E1", A)]), &model).await,
        Err(Error::Unavailable(Dependency::ChatModel))
    );
}

#[tokio::test]
async fn declined_is_the_only_refusal_grounding_makes() {
    let model = Script::new(vec![]);
    let answer = run(draft(Answerable::None, vec![claim("a", "E1", A)]), &model)
        .await
        .unwrap();
    assert_eq!(
        (answer.outcome(), answer.refusal()),
        (Outcome::NotInMaterial, Some(Refusal::ModelDeclined))
    );
    assert!(answer.claims().is_empty());
    assert_eq!(model.calls(), 0);
    let gate = VerifiedAnswer::below_gate(Q);
    assert_eq!(
        (gate.outcome(), gate.refusal(), gate.question()),
        (Outcome::NotInMaterial, Some(Refusal::BelowGate), Q)
    );
}

#[tokio::test]
async fn bad_verifier_replies_are_retried_once_then_an_error() {
    for first in [
        "not json",
        "{\"verdicts\":[{\"id\":\"a\"}]}",
        "{\"verdicts\":[],\"extra\":1}",
        "[]",
    ] {
        let model = Script::new(vec![Ok(first), Ok(&verdicts(&[("a", true)]))]);
        assert!(
            run(draft(Answerable::Full, vec![claim("a", "E1", A)]), &model)
                .await
                .is_ok(),
            "{first}"
        );
        assert_eq!(model.calls(), 2);

        let model = Script::new(vec![Ok(first), Ok(first)]);
        let result = run(draft(Answerable::Full, vec![claim("a", "E1", A)]), &model).await;
        assert!(matches!(result, Err(Error::Upstream { .. })), "{first}");
    }
    let model = Script::new(vec![]);
    model.push(Ok(ChatResponse {
        content: verdicts(&[("a", true)]),
        truncated: true,
    }));
    model.push(Ok(ChatResponse {
        content: verdicts(&[("a", true)]),
        truncated: true,
    }));
    assert!(matches!(
        run(draft(Answerable::Full, vec![claim("a", "E1", A)]), &model).await,
        Err(Error::Upstream { .. })
    ));
}

#[tokio::test]
async fn verdicts_bind_to_the_claims_sent() {
    // Missing verdict, conflicting verdicts, and a verdict for a claim that was never sent.
    let model = Script::new(vec![Ok(&verdicts(&[
        ("b", true),
        ("b", false),
        ("zz", true),
        ("c", true),
    ]))]);
    let answer = run(
        draft(
            Answerable::Full,
            vec![claim("a", "E1", A), claim("b", "E2", B), claim("c", "E1", A)],
        ),
        &model,
    )
    .await
    .unwrap();
    let ids: Vec<&str> = answer.claims().iter().map(|c| c.id()).collect();
    assert_eq!(ids, ["c"]);
    assert!(answer.incomplete());
}

#[tokio::test]
async fn repair_replaces_only_failed_claims_once() {
    let model = Script::new(vec![Ok(&verdicts(&[("a", true), ("b", false)]))]);
    let checked = Checked::new(
        Q,
        evidence(),
        draft(Answerable::Full, vec![claim("a", "E1", A), claim("b", "E1", A)]),
    )
    .unwrap();
    let verified = checked.verify(&model, &caller()).await.unwrap();
    let failed: Vec<(String, Rejection)> = verified.failed().map(|(c, r)| (c.id.clone(), r)).collect();
    assert_eq!(failed, [("b".to_string(), Rejection::Unsupported)]);

    // The repair tries to rewrite the approved claim too; that part is ignored.
    let mut rewrite_a = claim("a", "E1", A);
    rewrite_a.text = "Cells never divide.".into();
    let mut fixed_b = claim("b", "E2", B);
    fixed_b.text = "Fixed b".into();
    let repair = draft(Answerable::Full, vec![rewrite_a, fixed_b, claim("new", "E1", A)]);
    model.push(Ok(ChatResponse {
        content: verdicts(&[("a", true), ("b", true), ("new", true)]),
        truncated: false,
    }));
    let verified = verified
        .repair(repair)
        .unwrap()
        .verify(&model, &caller())
        .await
        .unwrap();
    let sent: serde_json::Value = serde_json::from_str(&model.seen.lock().unwrap()[1].messages[1].content).unwrap();
    assert_eq!(
        sent["claims"].as_array().unwrap().len(),
        1,
        "only the repaired claim is re-verified"
    );

    let answer = verified.finish().unwrap();
    let got: Vec<(&str, &str)> = answer.claims().iter().map(|c| (c.id(), c.text())).collect();
    assert_eq!(got, [("a", "Claim a"), ("b", "Fixed b")]);
    assert!(!answer.incomplete());
}

#[tokio::test]
async fn claims_that_share_an_id_can_all_be_repaired() {
    let model = Script::new(vec![Ok(&verdicts(&[("a", true), ("a-3", true), ("a-2", true)]))]);
    let claims = vec![claim("a", "E1", A), claim("a", "E2", B), claim("a-2", "E1", A)];
    let checked = Checked::new(Q, evidence(), draft(Answerable::Full, claims)).unwrap();
    let failed: Vec<&str> = checked.failed().map(|(c, _)| c.id.as_str()).collect();
    assert_eq!(failed, ["a", "a-3"], "a repeat gets an id no other claim has");

    let verified = checked.verify(&model, &caller()).await.unwrap();
    let repair = draft(Answerable::Full, vec![claim("a", "E1", A), claim("a-3", "E2", B)]);
    model.push(Ok(ChatResponse {
        content: verdicts(&[("a", true), ("a-3", true)]),
        truncated: false,
    }));
    let answer = verified
        .repair(repair)
        .unwrap()
        .verify(&model, &caller())
        .await
        .unwrap()
        .finish()
        .unwrap();
    let ids: Vec<&str> = answer.claims().iter().map(|c| c.id()).collect();
    assert_eq!(ids, ["a", "a-3", "a-2"]);
    assert!(!answer.incomplete());
}

#[tokio::test]
async fn two_quotes_from_one_place_are_one_citation() {
    let model = Script::new(vec![Ok(&verdicts(&[("a", true)]))]);
    let mut twice = claim("a", "E1", A);
    twice
        .citations
        .extend(claim("a", "E1", "Aspirin should not be given").citations);
    twice.citations.extend(claim("a", "E2", B).citations);
    let answer = run(draft(Answerable::Full, vec![twice]), &model).await.unwrap();
    assert_eq!(answer.claims()[0].citations().len(), 2);
}

#[tokio::test]
async fn a_second_repair_is_refused() {
    let model = Script::new(vec![Ok(&verdicts(&[("a", true)]))]);
    let checked = Checked::new(
        Q,
        evidence(),
        draft(
            Answerable::Full,
            vec![claim("a", "E1", A), claim("b", "E1", "nowhere at all in it")],
        ),
    )
    .unwrap();
    let verified = checked.verify(&model, &caller()).await.unwrap();
    let verified = verified
        .repair(draft(Answerable::Full, vec![]))
        .unwrap()
        .verify(&model, &caller())
        .await
        .unwrap();
    assert_eq!(model.calls(), 1, "nothing left to verify after an empty repair");
    assert!(verified.repair(draft(Answerable::Full, vec![])).is_err());
}

#[tokio::test]
async fn code_checks_cannot_be_overridden_by_the_verifier() {
    let mut stated_with_steps = claim("s", "E1", A);
    stated_with_steps.steps = vec!["sneaky".into()];
    let mut derived_no_steps = claim("d", "E1", A);
    derived_no_steps.kind = ClaimKind::Derived;
    let mut invisible = claim("i", "E1", A);
    invisible.text = "\u{200b}\u{3164}".into();
    let claims = vec![
        claim("u", "E9", A),
        claim("q", "E1", "The moon is made of cheese."),
        stated_with_steps,
        derived_no_steps,
        invisible,
        claim("bad id!", "E1", A),
        claim("dup", "E1", A),
        claim("dup", "E1", A),
        claim("ok", "E1", A),
    ];
    let model = Script::new(vec![Ok(&verdicts(&[
        ("u", true),
        ("q", true),
        ("s", true),
        ("d", true),
        ("i", true),
        ("bad id!", true),
        ("dup", true),
        ("ok", true),
    ]))]);
    let answer = run(draft(Answerable::Full, claims), &model).await.unwrap();
    let ids: Vec<&str> = answer.claims().iter().map(|c| c.id()).collect();
    assert_eq!(ids, ["ok"]);
}

#[test]
fn debug_never_prints_material() {
    let e = evidence();
    let printed = format!("{e:?} {:?}", claim("a", "E1", A));
    assert!(!printed.contains("divide") && !printed.contains("Mitosis"), "{printed}");
}
