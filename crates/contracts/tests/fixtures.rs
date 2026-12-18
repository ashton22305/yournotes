//! The golden files in `contracts/fixtures` are what the browser, the Python parser and every
//! Rust component agree on. web/src/lib/api/fixtures.test.ts checks the same files from
//! TypeScript. A fixture file that no test reads fails `every_fixture_is_tested`.

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::BTreeSet;
use yn_contracts::error::{Dependency, Error, ErrorBody};
use yn_contracts::model::*;
use yn_contracts::wire::*;
use yn_contracts::{limits, model};

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../contracts/fixtures");

fn read(name: &str) -> String {
    std::fs::read_to_string(format!("{DIR}/{name}")).unwrap_or_else(|e| panic!("{name}: {e}"))
}

fn json(name: &str) -> Value {
    serde_json::from_str(&read(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// Decodes and re-encodes to exactly the same JSON.
fn round_trip<T: Serialize + DeserializeOwned>(name: &str, value: &Value) -> T {
    let decoded: T = serde_json::from_value(value.clone()).unwrap_or_else(|e| panic!("{name}: {e}"));
    assert_eq!(&serde_json::to_value(&decoded).unwrap(), value, "{name}");
    decoded
}

fn file<T: Serialize + DeserializeOwned>(name: &str) -> T {
    round_trip(name, &json(name))
}

const TESTED: &[&str] = &[
    "account.json",
    "notebook.json",
    "source.json",
    "source_failed.json",
    "conversation.json",
    "conversation_selected.json",
    "message_question.json",
    "message_answer.json",
    "message_not_in_material.json",
    "job.json",
    "job_cancelled.json",
    "endpoint.json",
    "progress.json",
    "enums.json",
    "errors.json",
    "locators.json",
    "requests.json",
    "requests_invalid.json",
    "chat_request.json",
    "chat_response.json",
    "parsed_document.json",
    "parser_errors.json",
    "embed_request.json",
    "embed_response.json",
    "limits.json",
    "sse_ask.txt",
    "sse_ask_error.txt",
    "sse_job.txt",
];

#[test]
fn every_fixture_is_tested() {
    let present: BTreeSet<String> = std::fs::read_dir(DIR)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    let tested: BTreeSet<String> = TESTED.iter().map(|s| s.to_string()).collect();
    assert_eq!(present, tested);
}

#[test]
fn views() {
    file::<AccountView>("account.json");
    file::<NotebookView>("notebook.json");
    assert_eq!(file::<SourceView>("source.json").status, SourceStatus::Ready);
    assert!(file::<SourceView>("source_failed.json").error.is_some());
    assert_eq!(file::<ConversationView>("conversation.json").source_ids, None);
    assert_eq!(
        file::<ConversationView>("conversation_selected.json")
            .source_ids
            .map(|s| s.len()),
        Some(1)
    );
    file::<MessageView>("message_question.json");
    let answer = file::<MessageView>("message_answer.json");
    assert!(answer.incomplete && answer.outcome == Some(Outcome::Partial) && answer.skipped_sources.len() == 2);
    let refused = file::<MessageView>("message_not_in_material.json");
    assert_eq!(refused.refusal, Some(Refusal::BelowGate));
    file::<JobView>("job.json");
    file::<JobView>("job_cancelled.json");
    file::<EndpointView>("endpoint.json");
    file::<Progress>("progress.json");
}

/// Each list must name every variant, in declaration order. The `match`es fail to compile when
/// a variant is added, which sends you here to add it to the fixture too.
#[test]
fn enums_name_every_variant() {
    let all = json("enums.json");
    fn list<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(all: &Value, key: &str, want: &[T]) {
        let got: Vec<T> = round_trip(key, &all[key]);
        assert_eq!(got, want, "{key}");
    }
    use model::{
        ClaimKind as C, JobKind as K, JobState as J, Outcome as O, Refusal as F, Role as R, SourceStatus as S,
        Stage as G,
    };
    let s = [S::Queued, S::Processing, S::Ready, S::Failed];
    for v in s {
        match v {
            S::Queued | S::Processing | S::Ready | S::Failed => {}
        }
    }
    list(&all, "source_status", &s);
    let k = [K::Ingest];
    for v in k {
        match v {
            K::Ingest => {}
        }
    }
    list(&all, "job_kind", &k);
    let j = [J::Queued, J::Running, J::Done, J::Failed, J::Cancelled];
    for v in j {
        match v {
            J::Queued | J::Running | J::Done | J::Failed | J::Cancelled => {}
        }
    }
    list(&all, "job_state", &j);
    let r = [R::User, R::Assistant];
    for v in r {
        match v {
            R::User | R::Assistant => {}
        }
    }
    list(&all, "role", &r);
    let o = [O::Answered, O::Partial, O::NotInMaterial];
    for v in o {
        match v {
            O::Answered | O::Partial | O::NotInMaterial => {}
        }
    }
    list(&all, "outcome", &o);
    let f = [F::BelowGate, F::ModelDeclined];
    for v in f {
        match v {
            F::BelowGate | F::ModelDeclined => {}
        }
    }
    list(&all, "refusal", &f);
    let c = [C::Stated, C::Derived];
    for v in c {
        match v {
            C::Stated | C::Derived => {}
        }
    }
    list(&all, "claim_kind", &c);
    let g = [
        G::Understanding,
        G::Searching,
        G::Reading,
        G::Checking,
        G::Repairing,
        G::Saving,
    ];
    for v in g {
        match v {
            G::Understanding | G::Searching | G::Reading | G::Checking | G::Repairing | G::Saving => {}
        }
    }
    list(&all, "stage", &g);
    let cr = [ChatRole::System, ChatRole::User, ChatRole::Assistant];
    for v in cr {
        match v {
            ChatRole::System | ChatRole::User | ChatRole::Assistant => {}
        }
    }
    list(&all, "chat_role", &cr);
    use Dependency as D;
    let d = [D::Database, D::ChatModel, D::Embedder, D::Parser, D::Gateway];
    for v in d {
        match v {
            D::Database | D::ChatModel | D::Embedder | D::Parser | D::Gateway => {}
        }
    }
    list(&all, "dependency", &d);
    let codes: Vec<String> = serde_json::from_value(all["error_code"].clone()).unwrap();
    let mine: Vec<String> = every_error()
        .iter()
        .map(|e| e.code().to_owned())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    assert_eq!(
        codes.iter().cloned().collect::<BTreeSet<_>>(),
        mine.into_iter().collect()
    );
    let keys: BTreeSet<&str> = all.as_object().unwrap().keys().map(|k| k.as_str()).collect();
    assert_eq!(keys.len(), 11, "every list above is checked: {keys:?}");
}

fn every_error() -> Vec<Error> {
    let all = vec![
        Error::Unauthenticated,
        Error::Forbidden("The request came from another site.".into()),
        Error::NotFound,
        Error::Conflict("That file is already in this notebook.".into()),
        Error::Invalid("Wrong username or password.".into()),
        Error::TooLarge,
        Error::RateLimited,
        Error::LeaseLost,
        Error::Unavailable(Dependency::ChatModel),
        Error::Unavailable(Dependency::Embedder),
        Error::Upstream {
            dependency: Dependency::ChatModel,
            message: "Your model rejected the key.".into(),
        },
        Error::Unverified,
        Error::Internal("detail for logs".into()),
    ];
    for e in &all {
        match e {
            Error::Unauthenticated
            | Error::Forbidden(_)
            | Error::NotFound
            | Error::Conflict(_)
            | Error::Invalid(_)
            | Error::TooLarge
            | Error::RateLimited
            | Error::LeaseLost
            | Error::Unavailable(_)
            | Error::Upstream { .. }
            | Error::Unverified
            | Error::Internal(_) => {}
        }
    }
    all
}

#[test]
fn every_error_has_its_status_and_body() {
    let want: Vec<Value> = serde_json::from_value(json("errors.json")).unwrap();
    let got: Vec<Value> = every_error()
        .iter()
        .map(|e| serde_json::json!({"status": e.status(), "body": e.body()}))
        .collect();
    assert_eq!(got, want);
    for (e, w) in every_error().iter().zip(&want) {
        let body: ErrorBody = serde_json::from_value(w["body"].clone()).unwrap();
        if !matches!(e, Error::Internal(_)) {
            assert_eq!(&Error::from_body(body), e);
        }
    }
}

#[test]
fn locators() {
    let all = json("locators.json");
    for v in all["valid"].as_array().unwrap() {
        round_trip::<Locator>("locators.json", v);
    }
    for v in all["invalid"].as_array().unwrap() {
        assert!(serde_json::from_value::<Locator>(v.clone()).is_err(), "accepted {v}");
    }
}

#[test]
fn request_bodies() {
    let all = json("requests.json");
    fn ok<T: DeserializeOwned>(all: &Value, key: &str) -> T {
        serde_json::from_value(all[key].clone()).unwrap_or_else(|e| panic!("{key}: {e}"))
    }
    ok::<AcceptInviteBody>(&all, "accept_invite");
    ok::<LoginBody>(&all, "login");
    ok::<PasswordBody>(&all, "password");
    ok::<ResetPasswordBody>(&all, "reset_password");
    ok::<NameBody>(&all, "name");
    assert!(
        ok::<NewConversationBody>(&all, "new_conversation_all")
            .source_ids
            .is_none()
    );
    assert_eq!(
        ok::<NewConversationBody>(&all, "new_conversation_some")
            .source_ids
            .map(|s| s.len()),
        Some(1)
    );
    ok::<AskBody>(&all, "ask");
    assert_eq!(ok::<SourcePatch>(&all, "source_patch").label.as_deref(), Some(""));
    assert_eq!(
        ok::<EndpointInput>(&all, "endpoint_create")
            .key
            .map(|k| k.expose().to_owned())
            .as_deref(),
        Some("sk-test")
    );
    let update = ok::<EndpointInput>(&all, "endpoint_update");
    assert!(update.key.is_none() && update.revision == Some(3));
    assert_eq!(all.as_object().unwrap().len(), 11);

    let bad = json("requests_invalid.json");
    fn refused<T: DeserializeOwned>(bad: &Value, key: &str) {
        for v in bad[key].as_array().unwrap() {
            assert!(serde_json::from_value::<T>(v.clone()).is_err(), "{key} accepted {v}");
        }
    }
    refused::<LoginBody>(&bad, "login");
    refused::<NewConversationBody>(&bad, "new_conversation");
    refused::<AskBody>(&bad, "ask");
    refused::<SourcePatch>(&bad, "source_patch");
    refused::<EndpointInput>(&bad, "endpoint_input");
    assert_eq!(bad.as_object().unwrap().len(), 5);
    let echoed = serde_json::from_value::<LoginBody>(bad["login"][2].clone())
        .unwrap_err()
        .to_string();
    assert!(!echoed.contains("31337"), "a decode error echoed a password: {echoed}");
}

#[test]
fn internal_shapes() {
    file::<ChatRequest>("chat_request.json");
    file::<ChatResponse>("chat_response.json");
    let doc = file::<ParsedDocument>("parsed_document.json");
    assert!(doc.pages[0].text.contains('\u{fffe}'), "pdfium's hyphen marker is kept");
    for v in serde_json::from_value::<Vec<Value>>(json("parser_errors.json")).unwrap() {
        let body: ErrorBody = round_trip("parser_errors.json", &v["body"]);
        let e = Error::from_body(body);
        assert_eq!(serde_json::json!(e.status()), v["status"]);
        assert!(
            !matches!(e, Error::Internal(_)),
            "parser error decodes as internal: {v}"
        );
    }
    let req = file::<EmbedRequest>("embed_request.json");
    assert_eq!(req.model, limits::EMBEDDING_MODEL);
    assert!(req.input[0].starts_with(EMBED_DOCUMENT_PREFIX));
    file::<EmbedResponse>("embed_response.json");
}

#[test]
fn python_mirrors_these_limits() {
    let want = serde_json::json!({
        "max_file_bytes": limits::MAX_FILE_BYTES,
        "max_pages": limits::MAX_PAGES,
        "max_text_bytes": limits::MAX_TEXT_BYTES,
        "parser_child_timeout_secs": limits::PARSER_CHILD_TIMEOUT.as_secs(),
        "flag_ratio": FLAG_RATIO,
        "flag_min_chars": FLAG_MIN_CHARS,
    });
    let got = json("limits.json");
    assert_eq!(got.as_object().unwrap().len(), want.as_object().unwrap().len());
    for (k, v) in want.as_object().unwrap() {
        let g = &got[k];
        assert!(
            (g.as_f64().unwrap() - v.as_f64().unwrap()).abs() < 1e-6,
            "{k}: {g} != {v}"
        );
    }
}

/// `(event, data)` pairs. Comment lines are keep-alives and are skipped.
fn frames(text: &str) -> Vec<(String, Value)> {
    text.split("\n\n")
        .filter(|f| !f.trim().is_empty())
        .filter_map(|frame| {
            let mut event = None;
            let mut data = None;
            for line in frame.lines() {
                if let Some(v) = line.strip_prefix("event: ") {
                    event = Some(v.to_owned());
                } else if let Some(v) = line.strip_prefix("data: ") {
                    data = Some(serde_json::from_str(v).unwrap());
                } else {
                    assert!(line.starts_with(':'), "unexpected line {line:?}");
                }
            }
            Some((event?, data?))
        })
        .collect()
}

#[test]
fn sse_streams() {
    let ask = frames(&read("sse_ask.txt"));
    let (last, rest) = ask.split_last().unwrap();
    for (event, data) in rest {
        assert_eq!(event, EVENT_PROGRESS);
        round_trip::<Progress>("sse_ask.txt", data);
    }
    assert_eq!(last.0, EVENT_RESULT);
    let answer: MessageView = round_trip("sse_ask.txt", &last.1);
    assert_eq!(serde_json::to_value(&answer).unwrap(), json("message_answer.json"));

    let failed = frames(&read("sse_ask_error.txt"));
    assert_eq!(failed.last().unwrap().0, EVENT_ERROR);
    let body: ErrorBody = round_trip("sse_ask_error.txt", &failed.last().unwrap().1);
    assert_eq!(Error::from_body(body), Error::Unverified);

    let job = frames(&read("sse_job.txt"));
    assert!(job.iter().all(|(e, _)| e == EVENT_JOB));
    let last: JobView = round_trip("sse_job.txt", &job.last().unwrap().1);
    assert_eq!(last.state, JobState::Done);
}
