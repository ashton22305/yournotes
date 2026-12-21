//! The gateway as its callers see it: both listeners served, the database in memory and a model on
//! this machine that answers as each test says.

#[cfg(test)]
mod cases {
    use super::super::*;
    use crate::fake::db::{FakeStore, Tables};
    use axum::http::HeaderMap;
    use axum::response::IntoResponse;
    use serde_json::{Value, json};
    use std::collections::VecDeque;
    use tokio::sync::Notify;
    use yn_core::caller::LEASE_HEADER;
    use yn_core::config::Limits;
    use yn_core::web::SESSION_COOKIE;

    async fn serve(router: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        format!("http://{at}")
    }

    /// What a model was asked, and with which key.
    #[derive(Clone)]
    struct Asked {
        key: Option<String>,
        body: Value,
    }

    #[derive(Default)]
    struct ModelState {
        asked: Mutex<Vec<Asked>>,
        answers: Mutex<VecDeque<(u16, Value)>>,
        /// Set to hold every answer until `release` is notified.
        holds: Mutex<bool>,
        arrived: Notify,
        release: Notify,
    }

    #[derive(Clone)]
    struct Model {
        url: String,
        port: i32,
        state: Arc<ModelState>,
    }

    fn ok_reply() -> Value {
        json!({"choices": [{"message": {"content": "OK"}, "finish_reason": "stop"}], "usage": {"total_tokens": 100}})
    }

    async fn answer(State(state): State<Arc<ModelState>>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
        let key = headers.get("authorization").map(|v| v.to_str().unwrap().to_owned());
        state.asked.lock().unwrap().push(Asked { key, body });
        state.arrived.notify_one();
        if *state.holds.lock().unwrap() {
            state.release.notified().await;
        }
        let (status, body) = state.answers.lock().unwrap().pop_front().unwrap_or((200, ok_reply()));
        (StatusCode::from_u16(status).unwrap(), Json(body)).into_response()
    }

    type Response = axum::response::Response;

    async fn model() -> Model {
        let state = Arc::new(ModelState::default());
        let router = Router::new().route("/v1/chat/completions", post(answer)).with_state(state.clone());
        let at = serve(router).await;
        let port = at.rsplit(':').next().unwrap().parse().unwrap();
        Model { url: format!("{at}/v1"), port, state }
    }

    impl Model {
        fn asked(&self) -> Vec<Asked> {
            self.state.asked.lock().unwrap().clone()
        }

        fn then(&self, status: u16, body: Value) {
            self.state.answers.lock().unwrap().push_back((status, body));
        }

        fn hold(&self) {
            *self.state.holds.lock().unwrap() = true;
        }
    }

    #[derive(Clone, Copy)]
    enum As {
        Me,
        Admin,
        Job,
        Nobody,
    }

    struct Site {
        store: FakeStore,
        app: Arc<Gateway<FakeStore>>,
        management: String,
        internal: String,
        me: Uuid,
        admin: Uuid,
        model: Model,
    }

    fn vault() -> Vault {
        Vault::parse("1:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=").unwrap()
    }

    async fn site_with(change: impl FnOnce(&mut Limits)) -> Site {
        let mut limits = Limits::defaults().unwrap();
        limits.model_retry_seconds = 0;
        change(&mut limits);
        let store = FakeStore::default();
        let app = Arc::new(Gateway::with_store(store.clone(), vault(), &limits).unwrap());
        let (me, admin) = (Uuid::new_v4(), Uuid::new_v4());
        let model = model().await;
        {
            let mut tables = store.tables();
            tables.sessions = vec![("me".into(), me), ("admin".into(), admin)];
            tables.admins = vec![admin];
            for owner in [Some(me), Some(admin), None] {
                tables.grants.push((owner, "127.0.0.1".into(), model.port));
            }
        }
        let management = serve(management(app.clone())).await;
        let internal = serve(internal(app.clone())).await;
        Site { store, app, management, internal, me, admin, model }
    }

    async fn site() -> Site {
        site_with(|_| {}).await
    }

    fn settings(url: &str, more: Value) -> Value {
        let mut body = json!({"name": "Mine", "base_url": url, "model": "m1", "context_size": 16000});
        body.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        body
    }

    async fn send(at: &str, method: &str, who: As, body: Option<Value>) -> (u16, Value) {
        let mut request = reqwest::Client::new().request(method.parse().unwrap(), at);
        request = match who {
            As::Me => request.header("cookie", format!("{SESSION_COOKIE}=me")),
            As::Admin => request.header("cookie", format!("{SESSION_COOKIE}=admin")),
            As::Job => request.header(LEASE_HEADER, "lease"),
            As::Nobody => request.header("cookie", format!("{SESSION_COOKIE}=gone")),
        };
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.unwrap();
        let status = response.status().as_u16();
        (status, response.json().await.unwrap_or(Value::Null))
    }

    impl Site {
        async fn manage(&self, method: &str, path: &str, who: As, body: Option<Value>) -> (u16, Value) {
            send(&format!("{}{path}", self.management), method, who, body).await
        }

        async fn add(&self, more: Value) -> (u16, Value) {
            self.manage("POST", "/api/endpoints", As::Me, Some(settings(&self.model.url, more))).await
        }

        async fn info(&self, who: As) -> (u16, Value) {
            send(&format!("{}/internal/model", self.internal), "GET", who, None).await
        }

        async fn chat(&self, who: As) -> (u16, Value) {
            let question = json!({"messages": [{"role": "user", "content": "abcdef"}], "max_tokens": 40,
                "temperature": 0.0});
            send(&format!("{}/internal/chat", self.internal), "POST", who, Some(question)).await
        }

        /// A saved model of `owner`'s, or the shared one.
        fn endpoint(&self, owner: Option<Uuid>, change: impl FnOnce(&mut Endpoint)) -> Uuid {
            let mut endpoint = Endpoint {
                id: Uuid::new_v4(),
                account_id: owner,
                name: "Saved".into(),
                base_url: self.model.url.clone(),
                model: "m0".into(),
                context_tokens: 16000,
                vision: true,
                reasoning: false,
                key_cipher: None,
                key_version: None,
                revision: 4,
            };
            change(&mut endpoint);
            let id = endpoint.id;
            self.store.tables().endpoints.push(endpoint);
            id
        }

        fn choose(&self, account: Uuid, choice: &str, id: Option<Uuid>) {
            self.store.tables().choices.push((account, choice.into(), id));
        }

        /// The shared model, chosen by me.
        fn on_shared(&self) -> Uuid {
            let id = self.endpoint(None, |_| {});
            self.choose(self.me, "shared", None);
            id
        }

        fn pin(&self, id: Option<Uuid>) {
            self.store.tables().leases = vec![("lease".into(), self.me, id)];
        }

        fn tables(&self) -> Tables {
            self.store.tables().clone()
        }

        fn key_of(&self, endpoint: &Endpoint) -> Option<String> {
            let bound = model_key_binding(endpoint.account_id, endpoint.id, &endpoint.base_url);
            let cipher = endpoint.key_cipher.as_deref()?;
            Some(vault().decrypt(cipher, endpoint.key_version.unwrap(), &bound).unwrap())
        }
    }

    fn message(reply: &(u16, Value)) -> (u16, &str) {
        (reply.0, reply.1["message"].as_str().unwrap_or_default())
    }

    #[tokio::test]
    async fn nothing_is_shown_or_changed_without_a_live_session() {
        let s = site().await;
        let id = s.endpoint(Some(s.me), |_| {});
        let body = || Some(settings(&s.model.url, json!({})));
        let choice = Some(json!({"choice": id}));
        let one = format!("/api/endpoints/{id}");
        for (method, path, body) in [
            ("GET", "/api/endpoints", None),
            ("POST", "/api/endpoints", body()),
            ("PATCH", one.as_str(), body()),
            ("DELETE", one.as_str(), None),
            ("PUT", "/api/endpoints/choice", choice),
        ] {
            assert_eq!(s.manage(method, path, As::Nobody, body).await.0, 401, "{method} {path}");
        }
        assert_eq!(s.manage("PUT", "/api/endpoints/shared", As::Nobody, body()).await.0, 403);
        assert_eq!((s.info(As::Nobody).await.0, s.chat(As::Nobody).await.0), (401, 401));
        assert_eq!((s.tables().endpoints.len(), s.model.asked().len()), (1, 0));
    }

    #[tokio::test]
    async fn a_person_sees_their_models_and_only_the_name_of_the_shared_one() {
        let s = site().await;
        let own = s.endpoint(Some(s.me), |e| {
            e.vision = true;
            e.reasoning = false;
            e.key_cipher = Some(vec![1]);
        });
        s.endpoint(Some(s.admin), |_| {});
        let shared = s.endpoint(None, |e| e.name = "Everyone's".into());
        let (status, seen) = s.manage("GET", "/api/endpoints", As::Me, None).await;
        let mine = json!({"id": own, "name": "Saved", "base_url": s.model.url, "model": "m0", "context_size": 16000,
            "has_key": true, "capabilities": {"vision": true, "reasoning": false}, "revision": 4});
        let listed = json!({"models": [mine], "shared": {"name": "Everyone's", "model": "m0"}, "choice": null});
        assert_eq!((status, seen), (200, listed));

        s.choose(s.me, "own", Some(own));
        s.choose(s.admin, "shared", None);
        assert_eq!(s.manage("GET", "/api/endpoints", As::Me, None).await.1["choice"], json!(own));
        let seen = s.manage("GET", "/api/endpoints", As::Admin, None).await.1;
        assert_eq!(seen["choice"], "shared");
        assert_eq!((&seen["shared"]["id"], &seen["shared"]["base_url"]), (&json!(shared), &json!(s.model.url)));
        assert_eq!(seen["shared"]["has_key"], false);
    }

    #[tokio::test]
    async fn a_model_that_answers_is_saved_with_its_key_sealed() {
        let s = site().await;
        let more = json!({"key": "sk-1", "vision": true, "reasoning": true});
        let (status, view) = s.add(more).await;
        assert_eq!((status, &view["revision"], &view["has_key"]), (201, &json!(1), &json!(true)));
        let saved = s.tables().endpoints[0].clone();
        assert_eq!((saved.account_id, saved.name.as_str(), saved.model.as_str()), (Some(s.me), "Mine", "m1"));
        assert_eq!((saved.context_tokens, saved.vision, saved.reasoning), (16000, true, true));
        assert_eq!(s.key_of(&saved).unwrap(), "sk-1");
        let asked = s.model.asked();
        assert_eq!((asked[0].key.as_deref(), &asked[0].body["model"]), (Some("Bearer sk-1"), &json!("m1")));
        assert_eq!(asked[0].body["max_completion_tokens"], s.app.limits.model_probe_tokens);
        // Without a key, none is stored or sent.
        assert_eq!(s.add(json!({"key": ""})).await.1["has_key"], false);
        assert_eq!(s.model.asked()[1].key, None);
    }

    #[tokio::test]
    async fn a_model_that_fails_its_test_call_or_may_not_be_reached_is_not_saved() {
        let s = site().await;
        s.model.then(401, json!({}));
        assert_eq!(message(&s.add(json!({})).await), (502, "The model rejected the key."));
        s.store.tables().grants.clear();
        assert_eq!(s.add(json!({})).await.0, 403);
        s.store.tables().grants = vec![(Some(s.me), "127.0.0.1".into(), s.model.port + 1)];
        assert_eq!(s.add(json!({})).await.0, 403);
        assert_eq!((s.tables().endpoints.len(), s.model.asked().len()), (0, 1));
    }

    #[tokio::test]
    async fn an_address_in_a_blocked_range_is_refused_even_with_a_grant() {
        let s = site_with(|limits| limits.blocked_ranges = vec!["127.0.0.0/8".into()]).await;
        assert_eq!(s.add(json!({})).await.0, 403);
        assert!(s.model.asked().is_empty());
        let mut limits = Limits::defaults().unwrap();
        limits.blocked_ranges = vec!["nonsense".into()];
        assert!(Gateway::with_store(FakeStore::default(), vault(), &limits).is_err());
    }

    #[tokio::test]
    async fn names_and_context_sizes_are_checked_before_anything_is_called() {
        let s = site().await;
        let (least, most) = (s.app.limits.min_model_context, s.app.limits.max_model_context);
        for bad in [
            json!({"name": " "}),
            json!({"model": "a\nb"}),
            json!({"context_size": least - 1}),
            json!({"context_size": most + 1}),
            json!({"base_url": "ftp://x"}),
        ] {
            assert_eq!(s.add(bad.clone()).await.0, 422, "{bad}");
        }
        assert!(s.model.asked().is_empty());
        for size in [least, most] {
            assert_eq!(s.add(json!({"context_size": size})).await.0, 201, "{size}");
        }
    }

    #[tokio::test]
    async fn a_person_has_only_so_many_models() {
        let s = site_with(|limits| limits.models_per_user = 2).await;
        s.endpoint(Some(s.me), |_| {});
        s.endpoint(Some(s.admin), |_| {});
        s.endpoint(None, |_| {});
        assert_eq!(s.add(json!({})).await.0, 201);
        assert_eq!(message(&s.add(json!({})).await), (409, "Delete a model before adding another."));
        assert_eq!(s.tables().endpoints.len(), 4);
    }

    #[tokio::test]
    async fn a_change_keeps_the_stored_key_for_the_same_address_only() {
        let s = site().await;
        s.add(json!({"key": "sk-1"})).await;
        let path = format!("/api/endpoints/{}", s.tables().endpoints[0].id);
        let change = |url: &str, more| Some(settings(url, more));
        let renamed = change(&s.model.url, json!({"name": "New", "revision": 1}));
        let (status, view) = s.manage("PATCH", &path, As::Me, renamed).await;
        assert_eq!((status, &view["name"], &view["revision"]), (200, &json!("New"), &json!(2)));
        assert_eq!(s.key_of(&s.tables().endpoints[0]).unwrap(), "sk-1");
        assert_eq!(s.model.asked()[1].key.as_deref(), Some("Bearer sk-1"));

        let elsewhere = format!("{}/other", s.model.url);
        let reply = s.manage("PATCH", &path, As::Me, change(&elsewhere, json!({}))).await;
        assert_eq!(message(&reply), (422, "Enter the key again, because the URL changed."));
        // A new key, and then none.
        let fresh = change(&s.model.url, json!({"key": "sk-2"}));
        assert_eq!(s.manage("PATCH", &path, As::Me, fresh).await.0, 200);
        assert_eq!(s.key_of(&s.tables().endpoints[0]).unwrap(), "sk-2");
        let none = change(&s.model.url, json!({"key": ""}));
        assert_eq!(s.manage("PATCH", &path, As::Me, none).await.1["has_key"], false);
    }

    #[tokio::test]
    async fn with_no_key_stored_the_address_may_change() {
        let s = site().await;
        let path = format!("/api/endpoints/{}", s.endpoint(Some(s.me), |_| {}));
        let change = |url: &str, more| Some(settings(url, more));
        let other = model().await;
        s.store.tables().grants.push((Some(s.me), "127.0.0.1".into(), other.port));
        let (status, view) = s.manage("PATCH", &path, As::Me, change(&other.url, json!({}))).await;
        assert_eq!((status, &view["base_url"]), (200, &json!(other.url)));
    }

    #[tokio::test]
    async fn a_change_made_from_an_old_revision_is_refused() {
        let s = site().await;
        let id = s.endpoint(Some(s.me), |_| {});
        let path = format!("/api/endpoints/{id}");
        let stale = Some(settings(&s.model.url, json!({"revision": 3})));
        let reply = s.manage("PATCH", &path, As::Me, stale).await;
        assert_eq!(message(&reply), (409, "That model was changed elsewhere. Reload and try again."));
        assert_eq!(s.tables().endpoints[0].name, "Saved");
        // Without one, the revision just read is used.
        let unsaid = Some(settings(&s.model.url, json!({})));
        assert_eq!(s.manage("PATCH", &path, As::Me, unsaid).await.0, 200);
        assert_eq!(s.tables().endpoints[0].revision, 5);
    }

    #[tokio::test]
    async fn nobody_reaches_another_persons_model_or_changes_the_shared_one_as_their_own() {
        let s = site().await;
        let theirs = s.endpoint(Some(s.admin), |_| {});
        let shared = s.endpoint(None, |_| {});
        for id in [theirs, shared] {
            let path = format!("/api/endpoints/{id}");
            let body = Some(settings(&s.model.url, json!({})));
            assert_eq!(s.manage("PATCH", &path, As::Me, body).await.0, 404);
            assert_eq!(s.manage("DELETE", &path, As::Me, None).await.0, 404);
            let choice = Some(json!({"choice": id}));
            assert_eq!(s.manage("PUT", "/api/endpoints/choice", As::Me, choice).await.0, 404);
        }
        let choice = Some(json!({"choice": "not-an-id"}));
        assert_eq!(s.manage("PUT", "/api/endpoints/choice", As::Me, choice).await.0, 404);
        assert_eq!((s.tables().endpoints.len(), s.tables().choices.len()), (2, 0));
    }

    #[tokio::test]
    async fn a_person_chooses_a_model_and_removes_it() {
        let s = site().await;
        let id = s.endpoint(Some(s.me), |_| {});
        for (choice, kept) in [(id.to_string(), ("own", Some(id))), ("shared".into(), ("shared", None))] {
            let body = Some(json!({"choice": choice}));
            assert_eq!(s.manage("PUT", "/api/endpoints/choice", As::Me, body).await.0, 204);
            let chosen = s.tables().choices[0].clone();
            assert_eq!((chosen.0, chosen.1.as_str(), chosen.2), (s.me, kept.0, kept.1));
        }
        assert_eq!(s.manage("DELETE", &format!("/api/endpoints/{id}"), As::Me, None).await.0, 204);
        assert!(s.tables().endpoints.is_empty());
    }

    #[tokio::test]
    async fn only_a_recent_admin_sets_the_shared_model_and_there_is_one() {
        let s = site().await;
        let body = |name: &str| Some(settings(&s.model.url, json!({"name": name})));
        let reply = s.manage("PUT", "/api/endpoints/shared", As::Me, body("a")).await;
        assert_eq!(reply.0, 403);
        assert!(s.model.asked().is_empty());
        for name in ["first", "second"] {
            assert_eq!(s.manage("PUT", "/api/endpoints/shared", As::Admin, body(name)).await.0, 200);
        }
        let saved = s.tables().endpoints;
        assert_eq!((saved.len(), saved[0].account_id, saved[0].name.as_str()), (1, None, "second"));
    }

    #[tokio::test]
    async fn the_model_told_of_is_the_persons_choice_or_the_jobs_own() {
        let s = site().await;
        assert_eq!(message(&s.info(As::Me).await), (409, "Choose a model in Settings before asking."));
        let own = s.endpoint(Some(s.me), |e| {
            e.context_tokens = 9000;
            e.vision = false;
        });
        s.on_shared();
        s.pin(Some(own));
        assert_eq!(s.info(As::Me).await, (200, json!({"context_size": 16000, "vision": true})));
        assert_eq!(s.info(As::Job).await, (200, json!({"context_size": 9000, "vision": false})));
        s.pin(None);
        assert_eq!(message(&s.info(As::Job).await), (409, NO_PINNED_MODEL));
        assert_eq!(message(&s.chat(As::Job).await), (409, NO_PINNED_MODEL));
    }

    #[tokio::test]
    async fn a_call_to_the_shared_model_is_reserved_and_then_settled_to_what_was_spent() {
        let s = site().await;
        s.on_shared();
        assert_eq!(s.chat(As::Me).await, (200, json!({"content": "OK", "truncated": false})));
        let tables = s.tables();
        let limits = (s.app.limits.shared_tokens_per_5h, s.app.limits.shared_tokens_per_day);
        assert_eq!(tables.limits_asked, [limits, limits]);
        // The prompt's two tokens and the forty the reply may take.
        assert_eq!(tables.reserved[0].1, 42);
        assert_eq!(tables.settled, [(tables.reserved[0].0, 100)]);
        assert_eq!(s.model.asked()[0].body["max_tokens"], 40);

        // More than the database can hold is kept as the most it can.
        s.model.then(200, json!({"choices": [], "usage": {"total_tokens": u64::MAX}}));
        assert_eq!(s.chat(As::Me).await.0, 502);
        assert_eq!(s.tables().settled[1].1, i32::MAX);
        // A refused call cost nothing, and is still settled.
        s.model.then(400, json!({}));
        assert_eq!(message(&s.chat(As::Me).await), (502, REFUSED));
        assert_eq!(s.tables().settled[2].1, 0);
    }

    #[tokio::test]
    async fn a_reasoning_model_is_reserved_room_to_think() {
        let s = site().await;
        s.endpoint(None, |e| e.reasoning = true);
        s.choose(s.me, "shared", None);
        assert_eq!(s.chat(As::Me).await.0, 200);
        let room = 40 + s.app.limits.reasoning_headroom_tokens;
        assert_eq!(s.tables().reserved[0].1, i32::try_from(room).unwrap() + 2);
        assert_eq!(s.model.asked()[0].body["max_completion_tokens"], room);
    }

    #[tokio::test]
    async fn a_call_to_ones_own_model_is_not_counted_and_sends_its_key() {
        let s = site().await;
        let id = Uuid::new_v4();
        let bound = model_key_binding(Some(s.me), id, &s.model.url);
        let (cipher, version) = vault().encrypt("sk-own", &bound).unwrap();
        s.endpoint(Some(s.me), |e| {
            e.id = id;
            e.key_cipher = Some(cipher);
            e.key_version = Some(version);
        });
        s.choose(s.me, "own", Some(id));
        s.store.tables().free_at = Some(time::OffsetDateTime::UNIX_EPOCH);
        assert_eq!(s.chat(As::Me).await.0, 200);
        assert_eq!(s.model.asked()[0].key.as_deref(), Some("Bearer sk-own"));
        let tables = s.tables();
        assert_eq!((tables.reserved.len(), tables.settled.len(), tables.limits_asked.len()), (0, 0, 0));
    }

    #[tokio::test]
    async fn the_shared_limit_refuses_the_call_and_says_when_to_try_again() {
        let s = site().await;
        s.on_shared();
        let when = Some(time::OffsetDateTime::UNIX_EPOCH);
        let refused = |reply: (u16, Value)| (reply.0, reply.1["retry_at"].clone());
        let expected = (429, json!("1970-01-01T00:00:00Z"));
        s.store.tables().free_at = when;
        assert_eq!(refused(s.chat(As::Me).await), expected);
        // Reached by a question sent alongside: the reservation says so, and keeps nothing.
        s.store.tables().free_at = None;
        s.store.tables().refuse_reserving_until = when;
        assert_eq!(refused(s.chat(As::Me).await), expected);
        assert!(s.tables().reserved.is_empty());
        s.store.tables().refuse_reserving_until = None;
        s.store.tables().reserve_without_record = true;
        assert_eq!(s.chat(As::Me).await.0, 500);
        assert!(s.model.asked().is_empty());
    }

    #[tokio::test]
    async fn a_call_runs_to_the_end_and_is_counted_when_the_caller_goes_away() {
        let s = site().await;
        s.on_shared();
        s.model.hold();
        let gone = tokio::time::timeout(Duration::from_millis(300), s.chat(As::Me)).await;
        assert!(gone.is_err());
        s.model.state.release.notify_one();
        for _ in 0..100 {
            if !s.tables().settled.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(s.tables().settled[0].1, 100);
    }

    /// Runs a call against a model that holds its answer, and has a question start to wait for
    /// the lane meanwhile.
    async fn asked_over(s: &Site, id: Uuid, who: As, also_hold_a_slot: bool) -> (u16, Value) {
        s.model.hold();
        let endpoint = s.tables().endpoints.into_iter().find(|e| e.id == id).unwrap();
        let lane = lane_for(&s.app, &endpoint);
        let held = if also_hold_a_slot { lane.question().await } else { None };
        let call = s.chat(who);
        let question = async {
            s.model.state.arrived.notified().await;
            let waiting = tokio::time::timeout(Duration::from_millis(200), lane.question()).await;
            s.model.state.release.notify_one();
            drop(waiting);
        };
        let reply = tokio::join!(call, question).0;
        drop(held);
        reply
    }

    #[tokio::test]
    async fn a_job_on_ones_own_single_slot_gives_way_to_a_question() {
        let s = site_with(|limits| limits.own_model_concurrency = 1).await;
        let id = s.endpoint(Some(s.me), |_| {});
        s.pin(Some(id));
        assert_eq!(message(&asked_over(&s, id, As::Job, false).await), (503, GAVE_WAY));
    }

    #[tokio::test]
    async fn a_question_is_never_dropped_for_another() {
        let s = site_with(|limits| limits.own_model_concurrency = 1).await;
        let id = s.endpoint(Some(s.me), |_| {});
        s.choose(s.me, "own", Some(id));
        assert_eq!(asked_over(&s, id, As::Me, false).await.0, 200);
    }

    #[tokio::test]
    async fn a_job_keeps_a_call_on_the_shared_model_which_would_still_be_paid_for() {
        let s = site_with(|limits| limits.shared_model_concurrency = 1).await;
        let id = s.on_shared();
        s.pin(Some(id));
        assert_eq!(asked_over(&s, id, As::Job, false).await.0, 200);
    }

    #[tokio::test]
    async fn a_job_keeps_its_call_where_there_are_slots_to_spare() {
        let s = site_with(|limits| limits.own_model_concurrency = 2).await;
        let id = s.endpoint(Some(s.me), |_| {});
        s.pin(Some(id));
        assert_eq!(asked_over(&s, id, As::Job, true).await.0, 200);
    }

    #[tokio::test]
    async fn waiting_too_long_for_a_slot_is_told_apart_for_a_job_and_a_person() {
        let s = site_with(|limits| {
            limits.model_wait_seconds = 0;
            limits.shared_model_concurrency = 1;
        })
        .await;
        let id = s.on_shared();
        s.pin(Some(id));
        let endpoint = s.tables().endpoints[0].clone();
        let _held = lane_for(&s.app, &endpoint).question().await;
        assert_eq!(message(&s.chat(As::Job).await), (503, GAVE_WAY));
        assert_eq!(message(&s.chat(As::Me).await), (503, down().message.as_str()));
    }

    #[tokio::test]
    async fn each_model_has_one_lane_as_wide_as_its_kind_allows() {
        let s = site_with(|limits| {
            limits.own_model_concurrency = 1;
            limits.shared_model_concurrency = 3;
        })
        .await;
        s.endpoint(Some(s.me), |_| {});
        s.endpoint(None, |_| {});
        let endpoints = s.tables().endpoints;
        let (own, shared) = (lane_for(&s.app, &endpoints[0]), lane_for(&s.app, &endpoints[1]));
        assert!(own.gives_way() && !shared.gives_way());
        assert!(Arc::ptr_eq(&own, &lane_for(&s.app, &endpoints[0])));
    }

    #[tokio::test]
    async fn the_record_of_a_call_says_who_how_long_and_how_it_ended() {
        let s = site().await;
        s.on_shared();
        let endpoint = s.tables().endpoints[0].clone();
        let (lane, caller) = (lane_for(&s.app, &endpoint), Caller::Session("me".into()));
        let route = Route { base_url: String::new(), url: "http://x".parse().unwrap(), allowed: false };
        let request = ChatRequest { messages: vec![], max_tokens: 1, temperature: 0.0, schema: None };
        let call = Chatting { app: s.app.clone(), caller, me: s.me, endpoint, route, request, lane };
        let kept = call.record(Duration::from_millis(7), &Err(down()));
        let expected = json!({"account_id": s.me, "shared": true, "duration_ms": 7, "error_code": "unavailable"});
        assert_eq!(kept, expected);
    }

    #[test]
    fn a_job_is_given_longest_and_pictures_longer_than_text() {
        let limits = Limits::defaults().unwrap();
        let app = Gateway::with_store(FakeStore::default(), vault(), &limits).unwrap();
        let mut request = ChatRequest::new("s", "u".into(), 1, None);
        let (person, job) = (Caller::Session(String::new()), Caller::Lease(String::new()));
        let seconds = |caller: &Caller, request: &ChatRequest| app.call_timeout(caller, request).as_secs();
        assert_eq!(seconds(&person, &request), limits.model_call_seconds);
        assert_eq!(seconds(&job, &request), limits.job_model_call_seconds);
        request = request.with_images(vec![Image { label: "l".into(), media_type: "t".into(), data: "d".into() }]);
        assert_eq!(seconds(&person, &request), limits.picture_call_seconds);
        assert_eq!(seconds(&job, &request), limits.job_model_call_seconds);
    }

    #[test]
    fn a_reasoning_model_gets_headroom_that_still_fits_its_context() {
        let request = ChatRequest { messages: vec![], max_tokens: 100, temperature: 0.5, schema: None };
        assert_eq!(allowance(&request, false, 50, 1000, 10), 100);
        assert_eq!(allowance(&request, true, 50, 1000, 10), 150);
        assert_eq!(allowance(&request, true, 50, 130, 10), 120);
        assert_eq!(allowance(&request, true, 50, 50, 10), 100);
        let plain = request_body("m", &request, false, 7);
        assert_eq!(plain, json!({"model": "m", "messages": [], "max_tokens": 7, "temperature": 0.5}));
        let schema = Some(json!({"type": "object"}));
        let shaped = request_body("m", &ChatRequest { schema, ..request }, true, 7);
        let format = json!({"type": "json_schema",
            "json_schema": {"name": "reply", "strict": true, "schema": {"type": "object"}}});
        let expected = json!({"model": "m", "messages": [], "max_completion_tokens": 7, "response_format": format});
        assert_eq!(shaped, expected);
    }

    #[test]
    fn each_refusal_says_what_was_wrong() {
        let said = |status| refusal_for(status).unwrap().message;
        assert_eq!(said(401), "The model rejected the key.");
        assert_eq!(said(404), "No model was found at that URL with that name.");
        for status in [400, 413, 422] {
            assert_eq!(said(status), REFUSED, "{status}");
        }
        assert_eq!(said(418), "The model returned an unexpected response.");
        assert_eq!(said(429), RATE_LIMITED);
        assert_eq!(said(599), down().message);
    }

    fn bounds(timeout: u64, max_reply: usize) -> Bounds {
        Bounds { timeout: Duration::from_millis(timeout), max_reply, retry_wait: Duration::ZERO }
    }

    async fn posted(base: &str, bounds: Bounds) -> std::result::Result<Value, (String, bool)> {
        let client = netguard::client(&netguard::normalize(base).unwrap().1, true, &[]).await.unwrap();
        let reply = post_model(&client, base, None, &json!({}), bounds).await;
        reply.map_err(|f| (f.error.message, f.billed))
    }

    #[tokio::test]
    async fn a_reply_may_be_as_large_as_allowed_and_an_error_inside_it_is_not_billed() {
        let m = model().await;
        let size = ok_reply().to_string().len();
        assert_eq!(posted(&m.url, bounds(5000, size)).await, Ok(ok_reply()));
        let too_large = Err((REPLY_TOO_LARGE.to_owned(), true));
        assert_eq!(posted(&m.url, bounds(5000, size - 1)).await, too_large);
        m.then(200, json!({"error": {"message": "no balance"}}));
        let reported = Err(("The model reported an error.".to_owned(), false));
        assert_eq!(posted(&m.url, bounds(5000, 1000)).await, reported);
        m.then(200, json!({"error": null}));
        assert!(posted(&m.url, bounds(5000, 1000)).await.is_ok());
        m.then(200, json!("x".repeat(3)));
        assert!(posted(&m.url, bounds(5000, 1000)).await.is_ok());
    }

    /// The address of a server that reads one request, writes `reply`, and then hangs up or not.
    async fn broken(reply: &'static str, stays: bool) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            assert!(socket.read(&mut [0; 1024]).await.unwrap() > 0);
            socket.write_all(reply.as_bytes()).await.unwrap();
            if stays {
                std::future::pending::<()>().await;
            }
        });
        base
    }

    #[tokio::test]
    async fn only_a_call_that_may_have_been_worked_on_is_billed() {
        // Sent, and no answer in time.
        let m = model().await;
        m.hold();
        let late = Err((TIMED_OUT.to_owned(), true));
        assert_eq!(posted(&m.url, bounds(200, 1000)).await, late);
        // Nothing listening, and a connection closed without an answer.
        let unpaid = Err((down().message, false));
        assert_eq!(posted("http://127.0.0.1:1", bounds(5000, 1000)).await, unpaid);
        assert_eq!(posted(&broken("", false).await, bounds(5000, 1000)).await, unpaid);
        // An answer begun and never finished, and one that is not JSON.
        let begun = broken("HTTP/1.1 200 OK\r\ncontent-length: 99\r\n\r\n{", true).await;
        assert_eq!(posted(&begun, bounds(500, 1000)).await, late);
        let garbled = broken("HTTP/1.1 200 OK\r\ncontent-length: 1\r\n\r\n{", true).await;
        assert_eq!(posted(&garbled, bounds(500, 1000)).await, Err((UNREADABLE_REPLY.to_owned(), true)));
    }

    #[tokio::test]
    async fn the_tokens_spent_are_what_the_model_says_or_an_estimate() {
        let m = model().await;
        let client = netguard::client(&netguard::normalize(&m.url).unwrap().1, true, &[]).await.unwrap();
        let (base_url, context, picture_tokens) = (m.url.as_str(), 1000, 1);
        let target =
            Target { client: &client, base_url, key: None, model: "m", context, reasoning: false, picture_tokens };
        let request = ChatRequest::new("", "abcdef".into(), 40, None);
        let spent = async || complete(&target, &request, 0, bounds(300, 1000)).await.1;
        assert_eq!(spent().await, 100);
        // Without the model's count: the prompt's two and the reply's one.
        m.then(200, json!({"choices": [{"message": {"content": "OK"}, "finish_reason": "length"}]}));
        assert_eq!(spent().await, 3);
        // Sent and unanswered: the most it could have cost.
        m.hold();
        assert_eq!(spent().await, 42);
    }

    #[test]
    fn a_reply_says_whether_it_was_cut_short() {
        let cut = json!({"choices": [{"message": {"content": "a"}, "finish_reason": "length"}]});
        assert!(content(&cut).unwrap().truncated);
        assert!(!content(&ok_reply()).unwrap().truncated);
    }

    #[tokio::test]
    async fn an_empty_list_of_choices_is_not_a_chat_model() {
        let s = site().await;
        s.model.then(200, json!({"choices": []}));
        assert_eq!(message(&s.add(json!({})).await), (502, "That isn't an OpenAI-compatible chat model."));
    }
}
