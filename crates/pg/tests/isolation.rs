//! DESIGN 17: every table as user A against user B's ids; no, forged, expired and revoked tokens;
//! disabled accounts; pooled-connection reuse; each role against everything outside its grants.

mod common;

use common::*;
use yn_contracts::Error;
use yn_contracts::secret::{LeaseToken, SessionToken};
use yn_pg::testing::{Role, TestDb, raw_tx};

const TABLES: [&str; 13] = [
    "notebook",
    "source",
    "source_blob",
    "segment",
    "chunk",
    "conversation",
    "message",
    "citation",
    "study_item",
    "attempt",
    "job",
    "endpoint",
    "private_endpoint_grant",
];

#[tokio::test]
async fn a_cannot_see_bs_rows_in_any_table() {
    let db = TestDb::new().await;
    let (a, b) = (db.user().await, db.user().await);
    World::new(&db, &a).await;
    World::new(&db, &b).await;
    let s = a.session.expose();
    let api = db.pool(Role::Api).await;
    let gateway = db.pool(Role::Gateway).await;

    for table in TABLES {
        let pool = match table {
            "endpoint" | "private_endpoint_grant" => &gateway,
            _ => &api,
        };
        let users = rows(pool, s, "", &format!("SELECT DISTINCT user_id FROM {table}")).await;
        assert_eq!(users, Ok(vec![a.id.0.to_string()]), "{table}");
    }
}

#[tokio::test]
async fn a_cannot_write_bs_rows() {
    let db = TestDb::new().await;
    let (a, b) = (db.user().await, db.user().await);
    let mine = World::new(&db, &a).await;
    let theirs = World::new(&db, &b).await;
    let s = a.session.expose();
    let api = db.pool(Role::Api).await;
    let gateway = db.pool(Role::Gateway).await;
    let (ua, ub) = (q(a.id.0), q(b.id.0));
    let (nb, src, conv, chunk) = (
        q(theirs.notebook.0),
        q(theirs.source.0),
        q(theirs.conversation.0),
        q(theirs.chunk.0),
    );

    // Updates and deletes find nothing.
    for sql in [
        format!("UPDATE notebook SET name = 'x' WHERE id = {nb}"),
        format!("UPDATE source SET title = 'x' WHERE id = {src}"),
        format!("UPDATE conversation SET title = 'x' WHERE id = {conv}"),
    ] {
        assert_eq!(run(&api, s, "", &sql).await, Ok(0), "{sql}");
    }
    for sql in [
        format!("UPDATE endpoint SET name = 'x' WHERE id = {}", q(theirs.endpoint.0)),
        format!("DELETE FROM endpoint WHERE id = {}", q(theirs.endpoint.0)),
    ] {
        assert_eq!(run(&gateway, s, "", &sql).await, Ok(0), "{sql}");
    }

    // Inserts as B, or into B's parents, are refused.
    for (sql, want) in [
        (
            format!("INSERT INTO notebook (user_id, name) VALUES ({ub}, 'x')"),
            "42501",
        ),
        (
            format!("INSERT INTO conversation (user_id, notebook_id) VALUES ({ub}, {nb})"),
            "42501",
        ),
        (
            format!("INSERT INTO conversation (user_id, notebook_id) VALUES ({ua}, {nb})"),
            "23503",
        ),
        (
            format!("INSERT INTO source_blob VALUES ({ub}, {nb}, {src}, 7, 'x')"),
            "42501",
        ),
        (
            format!("INSERT INTO source_blob VALUES ({ua}, {nb}, {src}, 7, 'x')"),
            "YN007",
        ),
        (
            format!(
                "INSERT INTO message (user_id, notebook_id, conversation_id, seq, role, body)
                 VALUES ({ua}, {nb}, {conv}, 10, 'user', '{{}}')"
            ),
            "23503",
        ),
        (
            format!(
                "INSERT INTO citation (user_id, notebook_id, message_id, seq, part, chunk_id, quote)
                 VALUES ({ua}, {}, {}, 5, 'c1', {chunk}, 'most of the cell')",
                q(mine.notebook.0),
                q(mine.message)
            ),
            "YN005",
        ),
        (format!("SELECT start_upload({nb}, 'x', 'application/pdf')"), "YN007"),
        (format!("SELECT finish_upload({src}, sha256('x'))"), "YN007"),
        (format!("SELECT delete_source({src})"), "YN007"),
        (format!("SELECT delete_notebook({nb})"), "YN007"),
        (format!("SELECT cancel_job({})", q(theirs.job.0)), "YN007"),
        (format!("SELECT next_exchange({conv})"), "YN007"),
    ] {
        assert_eq!(run(&api, s, "", &sql).await, Err(want.into()), "{sql}");
    }
    assert_eq!(
        run(
            &gateway,
            s,
            "",
            &format!(
                "INSERT INTO endpoint (id, user_id, name, base_url, model, context_tokens)
                 VALUES (gen_random_uuid(), {ub}, 'x', 'https://x.example', 'm', 8192)"
            )
        )
        .await,
        Err("42501".into())
    );

    // Nothing of B's changed.
    let (status, _) = db.status(theirs.job_source).await;
    assert_eq!(status, "queued");
    let name: String = sqlx::query_scalar("SELECT name FROM notebook WHERE id = $1")
        .bind(theirs.notebook.0)
        .fetch_one(&db.admin)
        .await
        .unwrap();
    assert_eq!(name, "Biology");
}

#[tokio::test]
async fn dead_credentials_see_nothing() {
    let db = TestDb::new().await;
    let a = db.user().await;
    World::new(&db, &a).await;
    let api = db.pool(Role::Api).await;

    let expired = db.session(a.id).await;
    sqlx::query(
        "UPDATE session SET expires_at = now() - interval '1 second' WHERE token_hash = sha256(convert_to($1, 'UTF8'))",
    )
    .bind(expired.expose())
    .execute(&db.admin)
    .await
    .unwrap();
    let revoked = db.session(a.id).await;
    sqlx::query("DELETE FROM session WHERE token_hash = sha256(convert_to($1, 'UTF8'))")
        .bind(revoked.expose())
        .execute(&db.admin)
        .await
        .unwrap();
    for bad in ["", "forged", expired.expose(), revoked.expose()] {
        assert_eq!(
            yn_pg::begin_session(&api, &SessionToken::new(bad)).await.err(),
            Some(Error::Unauthenticated),
            "{bad:?}"
        );
        assert_eq!(rows(&api, bad, "", "SELECT id FROM notebook").await, Ok(vec![]));
    }
    // A session token is not a lease, and a lease is not a session, whatever the role.
    assert_eq!(
        yn_pg::begin_lease(&db.pool(Role::Worker).await, &LeaseToken::new(a.session.expose()))
            .await
            .err(),
        Some(Error::LeaseLost)
    );
    assert_eq!(
        rows(&api, "", a.session.expose(), "SELECT id FROM notebook").await,
        Ok(vec![])
    );

    // Disabling the account ends the session.
    yn_pg::begin_session(&api, &a.session)
        .await
        .unwrap()
        .commit()
        .await
        .unwrap();
    sqlx::query("UPDATE account SET disabled = true WHERE id = $1")
        .bind(a.id.0)
        .execute(&db.admin)
        .await
        .unwrap();
    assert_eq!(
        yn_pg::begin_session(&api, &a.session).await.err(),
        Some(Error::Unauthenticated)
    );
    let sessions: i64 = sqlx::query_scalar("SELECT count(*) FROM session WHERE user_id = $1")
        .bind(a.id.0)
        .fetch_one(&db.admin)
        .await
        .unwrap();
    assert_eq!(sessions, 0);
}

#[tokio::test]
async fn pooled_connections_keep_nothing() {
    let db = TestDb::new().await;
    let a = db.user().await;
    World::new(&db, &a).await;
    let api = db.pool_of(Role::Api, 1).await;

    let mut tx = yn_pg::begin_session(&api, &a.session).await.unwrap();
    let seen: i64 = sqlx::query_scalar("SELECT count(*) FROM notebook")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(seen, 1);
    tx.commit().await.unwrap();

    // The same connection, outside any credential transaction.
    let seen: i64 = sqlx::query_scalar("SELECT count(*) FROM notebook")
        .fetch_one(&api)
        .await
        .unwrap();
    assert_eq!(seen, 0);
    let mut tx = api.begin().await.unwrap();
    let seen: i64 = sqlx::query_scalar("SELECT count(*) FROM notebook")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(seen, 0);
}

#[tokio::test]
async fn a_credential_revoked_mid_transaction_is_unauthenticated() {
    let db = TestDb::new().await;
    let a = db.user().await;
    let api = db.pool(Role::Api).await;
    let mut tx = yn_pg::begin_session(&api, &a.session).await.unwrap();
    sqlx::query("DELETE FROM session WHERE user_id = $1")
        .bind(a.id.0)
        .execute(&db.admin)
        .await
        .unwrap();
    let err = sqlx::query("INSERT INTO notebook (user_id, name) VALUES ($1, 'x')")
        .bind(a.id.0)
        .execute(&mut *tx)
        .await
        .unwrap_err();
    assert_eq!(yn_pg::db_error(err), Error::Unauthenticated);

    let mut tx = yn_pg::begin_session(&api, &db.session(a.id).await).await.unwrap();
    sqlx::query("DELETE FROM session WHERE user_id = $1")
        .bind(a.id.0)
        .execute(&db.admin)
        .await
        .unwrap();
    let err = sqlx::query("SELECT start_upload(gen_random_uuid(), 'x', 'application/pdf')")
        .execute(&mut *tx)
        .await
        .unwrap_err();
    assert_eq!(yn_pg::db_error(err), Error::Unauthenticated);
}

#[tokio::test]
async fn each_role_is_refused_outside_its_grants() {
    let db = TestDb::new().await;
    let a = db.user().await;
    let w = World::new(&db, &a).await;
    let lease = db.claim().await;
    let s = a.session.expose();
    let (u, nb, src, chunk, msg) = (q(a.id.0), q(w.notebook.0), q(w.source.0), q(w.chunk.0), q(w.message));

    let api: Vec<String> = vec![
        format!("UPDATE message SET body = '{{}}' WHERE id = {msg}"),
        format!("UPDATE message SET outcome = 'answered' WHERE id = {msg}"),
        format!("DELETE FROM message WHERE id = {msg}"),
        format!("UPDATE citation SET quote = 'x' WHERE id = {}", q(w.citation)),
        format!("UPDATE citation SET source_title = 'x' WHERE id = {}", q(w.citation)),
        format!("DELETE FROM citation WHERE id = {}", q(w.citation)),
        format!(
            "INSERT INTO citation (user_id, notebook_id, message_id, seq, part, chunk_id, quote, source_title, locator)
                 VALUES ({u}, {nb}, {msg}, 9, 'c', {chunk}, 'Mitochondria make', 'forged', '{{\"page\":99}}')"
        ),
        format!(
            "INSERT INTO study_item (user_id, notebook_id, kind, source_ids, body) VALUES ({u}, {nb}, 'quiz', '{{}}', '{{}}')"
        ),
        format!("UPDATE study_item SET body = '{{}}' WHERE id = {}", q(w.study_item)),
        format!("DELETE FROM study_item WHERE id = {}", q(w.study_item)),
        format!("UPDATE source SET status = 'ready' WHERE id = {src}"),
        format!("UPDATE source SET sha256 = sha256('x') WHERE id = {src}"),
        format!("UPDATE source SET size_bytes = 0 WHERE id = {src}"),
        format!("UPDATE source SET user_id = {u} WHERE id = {src}"),
        format!("DELETE FROM source WHERE id = {src}"),
        format!("INSERT INTO source (user_id, notebook_id, title, media_type) VALUES ({u}, {nb}, 'x', 'text/plain')"),
        format!("DELETE FROM notebook WHERE id = {nb}"),
        format!("UPDATE notebook SET user_id = {u} WHERE id = {nb}"),
        format!("INSERT INTO notebook (id, user_id, name) VALUES (gen_random_uuid(), {u}, 'x')"),
        format!("INSERT INTO conversation (id, user_id, notebook_id) VALUES (gen_random_uuid(), {u}, {nb})"),
        format!(
            "UPDATE conversation SET next_seq = 0 WHERE id = {}",
            q(w.conversation.0)
        ),
        format!(
            "UPDATE conversation SET source_ids = NULL WHERE id = {}",
            q(w.conversation.0)
        ),
        format!("DELETE FROM conversation WHERE id = {}", q(w.conversation.0)),
        format!("INSERT INTO job (user_id, notebook_id, source_id, kind) VALUES ({u}, {nb}, {src}, 'ingest')"),
        format!("UPDATE job SET state = 'done' WHERE id = {}", q(w.job.0)),
        "SELECT lease_hash FROM job".into(),
        "SELECT key_ciphertext FROM endpoint".into(),
        format!(
            "INSERT INTO segment (user_id, notebook_id, source_id, seq, locator, method, producer) VALUES ({u}, {nb}, {src}, 5, '{{}}', 'text', 'x')"
        ),
        format!("UPDATE chunk SET body = 'x' WHERE id = {chunk}"),
        format!("DELETE FROM chunk WHERE id = {chunk}"),
        format!(
            "INSERT INTO attempt (user_id, notebook_id, study_item_id, responses) VALUES ({u}, {nb}, {}, '[]')",
            q(w.study_item)
        ),
        "SELECT * FROM session".into(),
        "SELECT * FROM account".into(),
        "SELECT * FROM invite".into(),
        "SELECT * FROM password_reset".into(),
        "SELECT * FROM user_lock".into(),
        "SELECT * FROM private_endpoint_grant".into(),
        "SELECT * FROM claim_job()".into(),
        "SELECT sweep_uploads()".into(),
        "SELECT ingest_start()".into(),
        "SELECT assert_lease()".into(),
    ];
    let worker: Vec<String> = vec![
        format!(
            "INSERT INTO citation (user_id, notebook_id, message_id, seq, part, chunk_id, quote) VALUES ({u}, {nb}, {msg}, 9, 'c', {chunk}, 'Mitochondria make')"
        ),
        format!(
            "INSERT INTO message (user_id, notebook_id, conversation_id, seq, role, body) VALUES ({u}, {nb}, {}, 20, 'user', '{{}}')",
            q(w.conversation.0)
        ),
        format!(
            "INSERT INTO study_item (user_id, notebook_id, kind, source_ids, body) VALUES ({u}, {nb}, 'quiz', '{{}}', '{{}}')"
        ),
        format!("UPDATE source SET status = 'ready' WHERE id = {}", q(w.job_source.0)),
        format!("UPDATE source SET error = 'x' WHERE id = {}", q(w.job_source.0)),
        format!("UPDATE source SET title = 'x' WHERE id = {}", q(w.job_source.0)),
        format!("DELETE FROM source WHERE id = {}", q(w.job_source.0)),
        format!(
            "INSERT INTO source_blob VALUES ({u}, {nb}, {}, 5, 'x')",
            q(w.job_source.0)
        ),
        format!("UPDATE job SET state = 'done' WHERE id = {}", q(w.job.0)),
        "SELECT lease_hash FROM job".into(),
        format!("UPDATE chunk SET body = 'x' WHERE source_id = {}", q(w.job_source.0)),
        "SELECT * FROM conversation".into(),
        "SELECT * FROM message".into(),
        "SELECT * FROM citation".into(),
        "SELECT * FROM notebook".into(),
        "SELECT * FROM endpoint".into(),
        "SELECT * FROM account".into(),
        "SELECT * FROM session".into(),
        format!("SELECT cancel_job({})", q(w.job.0)),
        format!("SELECT start_upload({nb}, 'x', 'text/plain')"),
        format!("SELECT delete_notebook({nb})"),
    ];
    let gateway: Vec<String> = vec![
        "SELECT * FROM notebook".into(),
        "SELECT * FROM chunk".into(),
        "SELECT * FROM job".into(),
        "SELECT * FROM session".into(),
        format!("UPDATE endpoint SET revision = 1 WHERE id = {}", q(w.endpoint.0)),
        format!("UPDATE endpoint SET user_id = {u} WHERE id = {}", q(w.endpoint.0)),
        format!("INSERT INTO private_endpoint_grant VALUES ({u}, 'x', 1)"),
        "DELETE FROM private_endpoint_grant".into(),
        "SELECT * FROM claim_job()".into(),
        format!("SELECT delete_notebook({nb})"),
    ];
    let auth: Vec<String> = vec![
        "SELECT * FROM notebook".into(),
        "SELECT * FROM endpoint".into(),
        "UPDATE account SET disabled = false".into(),
        "UPDATE account SET quota_bytes = 1".into(),
        "UPDATE account SET login = 'x'".into(),
        "INSERT INTO invite VALUES (sha256('x'), now())".into(),
        format!("INSERT INTO password_reset VALUES (sha256('x'), {u}, now())"),
        "UPDATE session SET expires_at = now()".into(),
        "DELETE FROM account".into(),
        "SELECT current_user_id()".into(),
        "SELECT * FROM claim_job()".into(),
    ];
    let everyone: Vec<String> = vec![
        "CREATE TEMP TABLE scratch (a int)".into(),
        "CREATE TABLE public.scratch (a int)".into(),
        "CREATE FUNCTION public.scratch() RETURNS int LANGUAGE sql AS 'SELECT 1'".into(),
        "SELECT lo_create(0)".into(),
        "SELECT lo_creat(-1)".into(),
        "SELECT lo_from_bytea(0, 'x')".into(),
        "SELECT pg_advisory_lock(1)".into(),
    ];

    let lease = lease.expose();
    for (role, (session, lease), sqls) in [
        (Role::Api, (s, ""), &api),
        (Role::Worker, ("", lease), &worker),
        (Role::Gateway, (s, ""), &gateway),
        (Role::Auth, ("", ""), &auth),
    ] {
        let pool = db.pool(role).await;
        for sql in sqls {
            assert_eq!(
                run(&pool, session, lease, sql).await,
                Err("42501".into()),
                "{role:?}: {sql}"
            );
        }
        for sql in &everyone {
            if sql.contains("advisory") {
                continue; // see below
            }
            assert_eq!(
                run(&pool, session, lease, sql).await,
                Err("42501".into()),
                "{role:?}: {sql}"
            );
        }
    }
    // Advisory locks cannot be revoked, so nothing in the schema relies on one: a service taking
    // every key stalls nobody. Proof: hold the old claim key and claim anyway.
    let api = db.pool(Role::Api).await;
    let mut hog = raw_tx(&api, "", "").await;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('yournotes.claim_job'))")
        .execute(&mut *hog)
        .await
        .unwrap();
    let source = db.source(&a, w.notebook, "queued").await;
    db.ingest_job(&a, w.notebook, source, None).await;
    tokio::time::timeout(std::time::Duration::from_secs(5), db.try_claim())
        .await
        .expect("claim must not wait on an advisory lock");
}

#[tokio::test]
async fn api_never_reads_endpoint_keys() {
    let db = TestDb::new().await;
    let a = db.user().await;
    let e = db.endpoint(&a).await;
    sqlx::query("UPDATE endpoint SET key_ciphertext = '\\x010203', key_version = 1 WHERE id = $1")
        .bind(e.0)
        .execute(&db.admin)
        .await
        .unwrap();
    let api = db.pool(Role::Api).await;
    let s = a.session.expose();
    assert_eq!(
        rows(&api, s, "", "SELECT key_ciphertext FROM endpoint").await,
        Err("42501".into())
    );
    assert_eq!(
        rows(&api, s, "", "SELECT name FROM endpoint").await,
        Ok(vec!["Mine".into()])
    );
}
