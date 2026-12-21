//! The database is the last line between users, so it is tested directly, as each service's role.
//! Needs TEST_DATABASE_URL (scripts/dev provides one).

#![expect(
    clippy::too_many_lines,
    reason = "a scenario reads top to bottom, as a person would do it; its helpers are short"
)]

mod common;

use common::{World, world};
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;
use yournotes::config::Limits;
use yournotes::error::Code;
use yournotes::setup::{Start, start_shared_model};
use yournotes::vault::{Vault, model_key_binding};
use yournotes::{db, setup};

struct User {
    id: Uuid,
    token: String,
    notebook: Uuid,
}

async fn exec(pool: &PgPool, sql: &str) {
    sqlx::query(AssertSqlSafe(sql.to_owned())).execute(pool).await.unwrap_or_else(|e| panic!("{sql}: {e}"));
}

async fn session(w: &World, account: Uuid, admin: bool) -> String {
    let token = yournotes::web::new_token().unwrap();
    sqlx::query(
        "INSERT INTO session (token_hash, account_id, is_admin, expires_at)
         VALUES (sha256(convert_to($1, 'UTF8')), $2, $3, now() + interval '1 day')",
    )
    .bind(&token)
    .bind(account)
    .bind(admin)
    .execute(&w.auth)
    .await
    .unwrap();
    token
}

async fn user(w: &World, name: &str) -> User {
    let (id,): (Uuid,) = sqlx::query_as("INSERT INTO account (entra_oid, email) VALUES ($1, $1) RETURNING id")
        .bind(name)
        .fetch_one(&w.auth)
        .await
        .unwrap();
    let token = session(w, id, false).await;
    let mut tx = db::as_session(&w.api, &token).await.unwrap();
    let (notebook,): (Uuid,) = sqlx::query_as("INSERT INTO notebook (account_id, name) VALUES ($1, 'n') RETURNING id")
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    User { id, token, notebook }
}

async fn upload(w: &World, u: &User, hash: u8) -> yournotes::error::Result<(Uuid, Uuid)> {
    let mut tx = db::as_session(&w.api, &u.token).await?;
    let (source,): (Uuid,) = sqlx::query_as("SELECT start_upload($1, 'f.pdf', 'application/pdf')")
        .bind(u.notebook)
        .fetch_one(&mut *tx)
        .await?;
    let (job,): (Uuid,) = sqlx::query_as("SELECT finish_upload($1, $2, 10, 'req')")
        .bind(source)
        .bind(vec![hash; 32])
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok((source, job))
}

/// How many rows of `table` this session can see.
async fn seen(pool: &PgPool, token: &str, table: &str) -> i64 {
    let mut tx = db::as_session(pool, token).await.unwrap();
    sqlx::query_as::<_, (i64,)>(AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
        .fetch_one(&mut *tx)
        .await
        .unwrap()
        .0
}

async fn claim(w: &World) -> Option<(String, Uuid)> {
    sqlx::query_as("SELECT lease, job_id FROM claim_job()").fetch_optional(&w.worker).await.unwrap()
}

/// Gets one file to `ready` the way the worker does.
async fn make_ready(w: &World, u: &User, source: Uuid, lease: &str) {
    make_searchable(w, u, source, lease).await;
    let mut tx = db::as_lease(&w.worker, lease).await.unwrap();
    exec_tx(&mut tx, "SELECT ingest_publish()").await;
    tx.commit().await.unwrap();
}

/// A file's text published, with its job still running, as while its pictures are read.
async fn make_searchable(w: &World, u: &User, source: Uuid, lease: &str) {
    add_text(w, u, source, lease).await;
    let mut tx = db::as_lease(&w.worker, lease).await.unwrap();
    exec_tx(&mut tx, "SELECT ingest_publish_text()").await;
    tx.commit().await.unwrap();
}

/// A file read and embedded, and not yet published.
async fn add_text(w: &World, u: &User, source: Uuid, lease: &str) {
    let mut tx = db::as_lease(&w.worker, lease).await.unwrap();
    exec_tx(&mut tx, "SELECT ingest_start()").await;
    sqlx::query(
        "INSERT INTO chunk (account_id, notebook_id, source_id, seq, location, body) VALUES ($1, $2, $3, 0, '{\"page\":1}', 'text')",
    )
    .bind(u.id)
    .bind(u.notebook)
    .bind(source)
    .execute(&mut *tx)
    .await
    .unwrap();
    exec_tx(&mut tx, "UPDATE chunk SET embedding = '[1,0]', embedding_model = 'm'").await;
    sqlx::query(
        "INSERT INTO segment (account_id, notebook_id, source_id, unit, location, method, producer, body)
         VALUES ($1, $2, $3, 1, '{\"page\":1}', 'text', 'p', 'text')",
    )
    .bind(u.id)
    .bind(u.notebook)
    .bind(source)
    .execute(&mut *tx)
    .await
    .unwrap();
    exec_tx(&mut tx, "UPDATE source SET pages = 1").await;
    tx.commit().await.unwrap();
}

async fn exec_tx(tx: &mut db::Tx, sql: &str) {
    sqlx::query(AssertSqlSafe(sql.to_owned())).execute(&mut **tx).await.unwrap_or_else(|e| panic!("{sql}: {e}"));
}

/// A saved answer in a conversation of its own, to hang citations on.
async fn an_answer(w: &World, u: &User) -> Uuid {
    let mut tx = db::as_session(&w.api, &u.token).await.unwrap();
    let (conversation,): (Uuid,) =
        sqlx::query_as("INSERT INTO conversation (account_id, notebook_id) VALUES ($1, $2) RETURNING id")
            .bind(u.id)
            .bind(u.notebook)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    let (message,): (Uuid,) = sqlx::query_as(
        "INSERT INTO message (account_id, notebook_id, conversation_id, seq, role, outcome, body)
         VALUES ($1, $2, $3, 1, 'assistant', 'answered', '{}') RETURNING id",
    )
    .bind(u.id)
    .bind(u.notebook)
    .bind(conversation)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    message
}

async fn create_note(w: &World, u: &User, body: &str) -> yournotes::error::Result<(Uuid, Uuid)> {
    let mut tx = db::as_session(&w.api, &u.token).await?;
    let made = sqlx::query_as("SELECT note_id, job_id FROM create_note($1, 't', $2, 'req')")
        .bind(u.notebook)
        .bind(body)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(made)
}

/// The new job, if the text changed.
async fn save_note(w: &World, u: &User, note: Uuid, body: &str) -> yournotes::error::Result<Option<Uuid>> {
    let mut tx = db::as_session(&w.api, &u.token).await?;
    let (job,): (Option<Uuid>,) =
        sqlx::query_as("SELECT save_note($1, 't2', $2, 'req')").bind(note).bind(body).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(job)
}

/// Runs one of the functions that takes an id, as this user.
async fn call(w: &World, u: &User, sql: &'static str, id: Uuid) -> yournotes::error::Result<()> {
    let mut tx = db::as_session(&w.api, &u.token).await?;
    sqlx::query(sql).bind(id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

async fn current(w: &World, note: Uuid) -> Uuid {
    let find = "SELECT current_version FROM note WHERE id = $1";
    sqlx::query_as::<_, (Uuid,)>(find).bind(note).fetch_one(&w.owner).await.unwrap().0
}

async fn count(w: &World, sql: &str) -> i64 {
    sqlx::query_as::<_, (i64,)>(AssertSqlSafe(sql.to_owned())).fetch_one(&w.owner).await.unwrap().0
}

/// One embedded passage of the leased version.
async fn add_passage(w: &World, u: &User, version: Uuid, lease: &str) {
    let mut tx = db::as_lease(&w.worker, lease).await.unwrap();
    sqlx::query(
        "INSERT INTO chunk (account_id, notebook_id, note_version_id, seq, location, body)
         VALUES ($1, $2, $3, 0, '{\"heading\":null,\"paragraph\":1}', 'text')",
    )
    .bind(u.id)
    .bind(u.notebook)
    .bind(version)
    .execute(&mut *tx)
    .await
    .unwrap();
    exec_tx(&mut tx, "UPDATE chunk SET embedding = '[1,0]', embedding_model = 'm'").await;
    tx.commit().await.unwrap();
}

async fn publish(w: &World, lease: &str) {
    let mut tx = db::as_lease(&w.worker, lease).await.unwrap();
    exec_tx(&mut tx, "SELECT ingest_publish()").await;
    tx.commit().await.unwrap();
}

/// Claims the next job, which is this version's, and gets it ready the way the worker does.
async fn ready_note(w: &World, u: &User, version: Uuid) {
    let (lease, _) = claim(w).await.unwrap();
    add_passage(w, u, version, &lease).await;
    publish(w, &lease).await;
}

async fn cite_note(w: &World, u: &User, message: Uuid, number: i32, version: Uuid) -> yournotes::error::Result<()> {
    let mut tx = db::as_session(&w.api, &u.token).await?;
    sqlx::query(
        "INSERT INTO citation (account_id, notebook_id, message_id, number, note_version_id, source_title, location)
         VALUES ($1, $2, $3, $4, $5, '', '{\"heading\":null,\"paragraph\":1}')",
    )
    .bind(u.id)
    .bind(u.notebook)
    .bind(message)
    .bind(number)
    .bind(version)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn one_user_never_reaches_anothers_notes() {
    let w = world().await;
    let (a, b) = (user(&w, "a").await, user(&w, "b").await);
    let (note, _) = create_note(&w, &b, "b's").await.unwrap();
    let version = current(&w, note).await;
    for table in ["note", "note_version"] {
        assert_eq!(seen(&w.api, &a.token, table).await, 0, "{table}");
        assert_eq!(seen(&w.api, &b.token, table).await, 1, "{table}");
    }
    assert_eq!(save_note(&w, &a, note, "mine now").await.unwrap_err().code, Code::NotFound);
    assert_eq!(call(&w, &a, "SELECT delete_note($1)", note).await.unwrap_err().code, Code::NotFound);
    let into_b = User { id: a.id, token: a.token.clone(), notebook: b.notebook };
    assert_eq!(create_note(&w, &into_b, "x").await.unwrap_err().code, Code::NotFound);
    ready_note(&w, &b, version).await;
    let message = an_answer(&w, &a).await;
    assert_eq!(cite_note(&w, &a, message, 1, version).await.unwrap_err().code, Code::Conflict);
    // Notes are written only through the functions.
    let mut tx = db::as_session(&w.api, &b.token).await.unwrap();
    assert!(sqlx::query("UPDATE note_version SET body = 'x'").execute(&mut *tx).await.is_err());
}

#[tokio::test]
async fn saving_makes_a_version_only_when_the_text_changes() {
    let w = world().await;
    let a = user(&w, "a").await;
    let (note, first) = create_note(&w, &a, "one").await.unwrap();
    assert_eq!(save_note(&w, &a, note, "one").await.unwrap(), None);
    assert_eq!(count(&w, "SELECT count(*) FROM note WHERE title = 't2'").await, 1, "the title still changes");
    let second = save_note(&w, &a, note, "two").await.unwrap().unwrap();
    // The job for the replaced version had not started, so it is dropped.
    assert_eq!(count(&w, "SELECT count(*) FROM job").await, 1);
    assert_ne!(first, second);
    assert_eq!(count(&w, "SELECT max(number)::bigint FROM note_version").await, 2);
    // Every version counts toward the storage limit, and an empty one costs nothing.
    exec(&w.admin, "UPDATE account SET quota_bytes = 8").await;
    assert_eq!(save_note(&w, &a, note, "three").await.unwrap_err().code, Code::Conflict);
    assert_eq!(create_note(&w, &a, "too long").await.unwrap_err().code, Code::Conflict);
    assert!(save_note(&w, &a, note, "").await.unwrap().is_some());
    assert_eq!(count(&w, "SELECT count(*) FROM note").await, 1, "a refused note leaves nothing");
}

#[tokio::test]
async fn a_lease_reaches_only_its_own_version() {
    let w = world().await;
    let a = user(&w, "a").await;
    let (one, _) = create_note(&w, &a, "one").await.unwrap();
    let (two, _) = create_note(&w, &a, "two").await.unwrap();
    let (lease, job) = claim(&w).await.unwrap();
    let mine = count(&w, &format!("SELECT count(*) FROM job WHERE id = '{job}'")).await;
    assert_eq!(mine, 1);
    let mut tx = db::as_lease(&w.worker, &lease).await.unwrap();
    let seen: Vec<(Uuid,)> = sqlx::query_as("SELECT id FROM note_version").fetch_all(&mut *tx).await.unwrap();
    let (first, other) = (current(&w, one).await, current(&w, two).await);
    assert_eq!(seen, [(first,)]);
    drop(tx);
    let mut tx = db::as_lease(&w.worker, &lease).await.unwrap();
    let r = sqlx::query(
        "INSERT INTO chunk (account_id, notebook_id, note_version_id, seq, location, body)
         VALUES ($1, $2, $3, 0, '{\"page\":1}', 'x')",
    )
    .bind(a.id)
    .bind(a.notebook)
    .bind(other)
    .execute(&mut *tx)
    .await;
    assert!(r.is_err(), "another version");
}

#[tokio::test]
async fn a_version_replaced_while_being_read_keeps_no_passages() {
    let w = world().await;
    let a = user(&w, "a").await;
    let (note, _) = create_note(&w, &a, "one").await.unwrap();
    let old = current(&w, note).await;
    let (slow, _) = claim(&w).await.unwrap();
    save_note(&w, &a, note, "two").await.unwrap();
    let new = current(&w, note).await;
    ready_note(&w, &a, new).await;
    // The first worker finishes last.
    add_passage(&w, &a, old, &slow).await;
    publish(&w, &slow).await;
    let left: Vec<(Uuid,)> = sqlx::query_as("SELECT note_version_id FROM chunk").fetch_all(&w.owner).await.unwrap();
    assert_eq!(left, [(new,)]);
}

#[tokio::test]
async fn a_note_that_cannot_be_read_is_said_to_be_a_note() {
    let w = world().await;
    let a = user(&w, "a").await;
    create_note(&w, &a, "one").await.unwrap();
    exec(&w.owner, "UPDATE job SET failures = 4").await;
    let (lease, _) = claim(&w).await.unwrap();
    let mut tx = db::as_lease(&w.worker, &lease).await.unwrap();
    exec_tx(&mut tx, "SELECT release_job('failed')").await;
    tx.commit().await.unwrap();
    let (error,): (String,) = sqlx::query_as("SELECT error FROM note_version").fetch_one(&w.owner).await.unwrap();
    assert!(error.starts_with("This note couldn't be processed"), "{error}");
}

#[tokio::test]
async fn cited_and_current_versions_are_kept() {
    let w = world().await;
    let a = user(&w, "a").await;
    let (note, _) = create_note(&w, &a, "one").await.unwrap();
    let cited = current(&w, note).await;
    let message = an_answer(&w, &a).await;
    assert_eq!(cite_note(&w, &a, message, 1, cited).await.unwrap_err().code, Code::Conflict, "not ready yet");
    ready_note(&w, &a, cited).await;
    cite_note(&w, &a, message, 1, cited).await.unwrap();
    save_note(&w, &a, note, "two").await.unwrap();
    let uncited = current(&w, note).await;
    save_note(&w, &a, note, "three").await.unwrap();
    let latest = current(&w, note).await;
    let kept = async |days: i32| {
        sqlx::query("SELECT sweep()").execute(&w.worker).await.unwrap();
        let find = "SELECT id FROM note_version ORDER BY number";
        let rows: Vec<(Uuid,)> = sqlx::query_as(find).fetch_all(&w.owner).await.unwrap();
        assert!(!rows.is_empty(), "after {days} days");
        rows.into_iter().map(|r| r.0).collect::<Vec<_>>()
    };
    // Old text that was replaced a moment ago is still kept.
    exec(&w.owner, "UPDATE note_version SET created_at = now() - interval '90 days' WHERE number < 3").await;
    assert_eq!(kept(0).await, [cited, uncited, latest]);
    exec(&w.owner, "UPDATE note_version SET created_at = now() - interval '31 days' WHERE number = 3").await;
    assert_eq!(kept(31).await, [cited, latest]);
    // Deleting the note keeps the citation's name and place.
    call(&w, &a, "SELECT delete_note($1)", note).await.unwrap();
    let left = "SELECT note_version_id, source_title FROM citation";
    let (version, title): (Option<Uuid>, String) = sqlx::query_as(left).fetch_one(&w.owner).await.unwrap();
    assert_eq!((version, title.as_str()), (None, "t"));
    assert_eq!(count(&w, "SELECT count(*) FROM note_version").await, 0);
    assert_eq!(count(&w, "SELECT count(*) FROM job").await, 0);
}

#[tokio::test]
async fn a_notebook_or_account_with_cited_notes_can_be_deleted() {
    let w = world().await;
    for (name, whole_account) in [("a", false), ("b", true)] {
        let u = user(&w, name).await;
        let (note, _) = create_note(&w, &u, "one").await.unwrap();
        let version = current(&w, note).await;
        ready_note(&w, &u, version).await;
        cite_note(&w, &u, an_answer(&w, &u).await, 1, version).await.unwrap();
        save_note(&w, &u, note, "two").await.unwrap();
        if whole_account {
            exec(&w.owner, "UPDATE account SET deleted_at = now() - interval '31 days' WHERE email = 'b'").await;
            sqlx::query("SELECT sweep()").execute(&w.worker).await.unwrap();
        } else {
            call(&w, &u, "SELECT delete_notebook($1)", u.notebook).await.unwrap();
        }
        for table in ["note", "note_version", "chunk", "job", "citation"] {
            assert_eq!(count(&w, &format!("SELECT count(*) FROM {table}")).await, 0, "{table}");
        }
    }
}

#[tokio::test]
async fn saving_deleting_and_claiming_together_cannot_deadlock() {
    let w = world().await;
    let a = user(&w, "a").await;
    for _ in 0..8 {
        let (note, _) = create_note(&w, &a, "one").await.unwrap();
        let both = async {
            tokio::join!(save_note(&w, &a, note, "two"), call(&w, &a, "SELECT delete_note($1)", note), claim(&w))
        };
        let (saved, deleted, _) =
            tokio::time::timeout(std::time::Duration::from_secs(20), both).await.expect("no deadlock");
        deleted.unwrap();
        assert!(saved.is_ok() || saved.is_err_and(|e| e.code == Code::NotFound));
    }
}

#[tokio::test]
async fn one_user_never_reaches_anothers_rows() {
    let w = world().await;
    let (a, b) = (user(&w, "a").await, user(&w, "b").await);
    let (source, _) = upload(&w, &b, 1).await.unwrap();
    for table in ["notebook", "source", "job"] {
        let expected = i64::from(table == "notebook");
        if table != "job" {
            assert_eq!(seen(&w.api, &a.token, table).await, expected, "{table}");
        }
    }
    let mut tx = db::as_session(&w.api, &a.token).await.unwrap();
    for sql in [
        format!("UPDATE notebook SET name = 'x' WHERE id = '{}'", b.notebook),
        format!("DELETE FROM source WHERE id = '{source}'"),
    ] {
        let done = sqlx::query(AssertSqlSafe(sql.clone())).execute(&mut *tx).await.unwrap();
        assert_eq!(done.rows_affected(), 0, "{sql}");
    }
    drop(tx);
    // Writing a row that claims to be B's, or that points into B's notebook, is refused.
    for (owner, notebook) in [(b.id, b.notebook), (a.id, b.notebook)] {
        let mut tx = db::as_session(&w.api, &a.token).await.unwrap();
        let r = sqlx::query("INSERT INTO conversation (account_id, notebook_id) VALUES ($1, $2)")
            .bind(owner)
            .bind(notebook)
            .execute(&mut *tx)
            .await;
        assert!(r.is_err());
    }
    for (sql, id) in [("SELECT delete_source($1)", source), ("SELECT delete_notebook($1)", b.notebook)] {
        let mut tx = db::as_session(&w.api, &a.token).await.unwrap();
        let r = sqlx::query(sql).bind(id).execute(&mut *tx).await;
        assert_eq!(yournotes::error::Error::from(r.unwrap_err()).code, Code::NotFound);
    }
    let mut tx = db::as_session(&w.api, &a.token).await.unwrap();
    let r = sqlx::query("SELECT start_upload($1, 'f', 't')").bind(b.notebook).execute(&mut *tx).await;
    assert_eq!(yournotes::error::Error::from(r.unwrap_err()).code, Code::NotFound);
}

#[tokio::test]
async fn only_a_live_session_of_an_enabled_account_counts() {
    let w = world().await;
    let a = user(&w, "a").await;
    assert_eq!(seen(&w.api, &a.token, "notebook").await, 1);
    assert_eq!(seen(&w.api, "forged", "notebook").await, 0);
    assert_eq!(seen(&w.api, "", "notebook").await, 0);
    // The setting is per transaction, so the pooled connection keeps nothing.
    let (left,): (i64,) = sqlx::query_as("SELECT count(*) FROM notebook").fetch_one(&w.api).await.unwrap();
    assert_eq!(left, 0);
    exec(&w.owner, "UPDATE session SET expires_at = now() - interval '1 second'").await;
    assert_eq!(seen(&w.api, &a.token, "notebook").await, 0);
    let fresh = session(&w, a.id, false).await;
    exec(&w.admin, "UPDATE account SET blocked_at = now()").await;
    assert_eq!(seen(&w.api, &fresh, "notebook").await, 0);
    let (sessions,): (i64,) = sqlx::query_as("SELECT count(*) FROM session").fetch_one(&w.auth).await.unwrap();
    assert_eq!(sessions, 0, "disabling ends every session");
}

#[tokio::test]
async fn roles_are_held_to_their_grants() {
    let w = world().await;
    let a = user(&w, "a").await;
    let denied = |pool: &PgPool, sql: &'static str| {
        let pool = pool.clone();
        async move {
            let r = sqlx::query(sql).execute(&pool).await;
            let code = r.err().and_then(|e| e.as_database_error().and_then(|d| d.code().map(|c| c.into_owned())));
            assert_eq!(code.as_deref(), Some("42501"), "{sql}");
        }
    };
    for (pool, sql) in [
        (&w.admin, "SELECT * FROM notebook"),
        (&w.admin, "SELECT * FROM source"),
        (&w.admin, "SELECT * FROM message"),
        (&w.auth, "SELECT * FROM notebook"),
        (&w.api, "SELECT key_cipher FROM endpoint"),
        (&w.api, "SELECT * FROM session"),
        (&w.api, "SELECT claim_job()"),
        (&w.api, "UPDATE account SET quota_bytes = 0"),
        (&w.api, "UPDATE message SET body = '{}'"),
        (&w.gateway, "SELECT * FROM source"),
        (&w.gateway, "SELECT * FROM chunk"),
        (&w.gateway, "INSERT INTO private_grant VALUES (NULL, 'x', 1)"),
        (&w.worker, "SELECT * FROM session"),
        (&w.worker, "SELECT * FROM message"),
        (&w.worker, "SELECT * FROM endpoint"),
        (&w.auth, "SELECT sweep()"),
        (&w.api, "CREATE TABLE t (x int)"),
        (&w.api, "CREATE TEMP TABLE t (x int)"),
    ] {
        denied(pool, sql).await;
    }
    // Without a lease the worker sees no content.
    upload(&w, &a, 1).await.unwrap();
    let (rows,): (i64,) = sqlx::query_as("SELECT count(*) FROM source").fetch_one(&w.worker).await.unwrap();
    assert_eq!(rows, 0);
}

#[tokio::test]
async fn the_shared_model_is_only_for_a_recent_admin_to_set() {
    let w = world().await;
    let a = user(&w, "a").await;
    let insert = "INSERT INTO endpoint (id, account_id, name, base_url, model, context_tokens, vision, reasoning)
                  VALUES (gen_random_uuid(), NULL, 'n', 'https://x', 'm', 8000, false, false)";
    let mut tx = db::as_session(&w.gateway, &a.token).await.unwrap();
    assert!(sqlx::query(insert).execute(&mut *tx).await.is_err());
    let admin = session(&w, a.id, true).await;
    let mut tx = db::as_session(&w.gateway, &admin).await.unwrap();
    exec_tx(&mut tx, insert).await;
    tx.commit().await.unwrap();
    // Everyone sees it; nobody else can change it, and an old sign-in is not enough.
    let b = user(&w, "b").await;
    assert_eq!(seen(&w.gateway, &b.token, "endpoint").await, 1);
    let mut tx = db::as_session(&w.gateway, &b.token).await.unwrap();
    let done = sqlx::query("UPDATE endpoint SET name = 'stolen'").execute(&mut *tx).await.unwrap();
    assert_eq!(done.rows_affected(), 0);
    drop(tx);
    exec(&w.owner, "UPDATE session SET signed_in_at = now() - interval '2 hours'").await;
    let mut tx = db::as_session(&w.gateway, &admin).await.unwrap();
    let done = sqlx::query("DELETE FROM endpoint").execute(&mut *tx).await.unwrap();
    assert_eq!(done.rows_affected(), 0);
}

#[tokio::test]
async fn upload_rules() {
    let w = world().await;
    let a = user(&w, "a").await;
    upload(&w, &a, 1).await.unwrap();
    assert_eq!(upload(&w, &a, 1).await.unwrap_err().code, Code::Conflict, "duplicate");
    exec(&w.admin, "UPDATE account SET quota_bytes = 15").await;
    assert_eq!(upload(&w, &a, 2).await.unwrap_err().code, Code::Conflict, "quota");
    exec(&w.admin, "UPDATE account SET quota_bytes = 0").await;
    assert_eq!(upload(&w, &a, 3).await.unwrap_err().code, Code::Conflict);
    // Deleting queues the stored file for removal.
    let mut tx = db::as_session(&w.api, &a.token).await.unwrap();
    sqlx::query("SELECT delete_notebook($1)").bind(a.notebook).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    let (queued,): (i64,) = sqlx::query_as("SELECT count(*) FROM file_cleanup").fetch_one(&w.worker).await.unwrap();
    assert_eq!(queued, 1);
}

#[tokio::test]
async fn a_lease_reaches_one_file_and_a_lost_lease_writes_nothing() {
    let w = world().await;
    let (a, b) = (user(&w, "a").await, user(&w, "b").await);
    let (first, job) = upload(&w, &a, 1).await.unwrap();
    let (other, _) = upload(&w, &b, 2).await.unwrap();
    let (lease, claimed) = claim(&w).await.unwrap();
    assert_eq!(claimed, job);
    let mut tx = db::as_lease(&w.worker, &lease).await.unwrap();
    let ids: Vec<(Uuid,)> = sqlx::query_as("SELECT id FROM source").fetch_all(&mut *tx).await.unwrap();
    assert_eq!(ids, [(first,)]);
    let r = sqlx::query(
        "INSERT INTO chunk (account_id, notebook_id, source_id, seq, location, body) VALUES ($1, $2, $3, 0, '{\"page\":1}', 'x')",
    )
    .bind(b.id)
    .bind(b.notebook)
    .bind(other)
    .execute(&mut *tx)
    .await;
    assert!(r.is_err(), "another file");
    drop(tx);
    // Disabling the account takes the lease away.
    sqlx::query("UPDATE account SET blocked_at = now() WHERE id = $1").bind(a.id).execute(&w.admin).await.unwrap();
    let mut tx = db::as_lease(&w.worker, &lease).await.unwrap();
    let r = sqlx::query("SELECT renew_lease()").execute(&mut *tx).await;
    assert_eq!(yournotes::error::Error::from(r.unwrap_err()).code, Code::LeaseLost);
}

#[tokio::test]
async fn jobs_are_claimed_once_retried_and_given_up_on() {
    let w = world().await;
    let a = user(&w, "a").await;
    let (source, _) = upload(&w, &a, 1).await.unwrap();
    let (one, two) = tokio::join!(claim(&w), claim(&w));
    assert!(one.is_some() != two.is_some(), "claimed exactly once");
    // Stopped workers count, and the fifth failure fails the file.
    for _ in 0..5 {
        exec(&w.owner, "UPDATE job SET lease_until = now() - interval '1 second' WHERE state = 'running'").await;
        claim(&w).await;
    }
    let (status, error): (String, Option<String>) = sqlx::query_as("SELECT status, error FROM source WHERE id = $1")
        .bind(source)
        .fetch_one(&w.owner)
        .await
        .unwrap();
    assert_eq!(status, "failed");
    assert!(error.unwrap().starts_with("This file couldn't be processed"));
    let (job_error,): (Option<String>,) =
        sqlx::query_as("SELECT error FROM job WHERE source_id = $1").bind(source).fetch_one(&w.owner).await.unwrap();
    assert!(job_error.is_some(), "the job records why it failed");
    // The same file again replaces the failed copy.
    upload(&w, &a, 1).await.unwrap();
    assert_eq!(seen(&w.api, &a.token, "source").await, 1);
}

#[tokio::test]
async fn citations_must_point_at_a_ready_file_of_the_notebook() {
    let w = world().await;
    let a = user(&w, "a").await;
    let (source, _) = upload(&w, &a, 1).await.unwrap();
    let message = an_answer(&w, &a).await;
    let cite = async |location: &str| {
        let mut tx = db::as_session(&w.api, &a.token).await.unwrap();
        let r = sqlx::query(
            "INSERT INTO citation (account_id, notebook_id, message_id, number, source_id, source_title, location)
             VALUES ($1, $2, $3, 1, $4, 'forged title', $5::jsonb)",
        )
        .bind(a.id)
        .bind(a.notebook)
        .bind(message)
        .bind(source)
        .bind(location)
        .execute(&mut *tx)
        .await;
        if r.is_ok() {
            tx.commit().await.unwrap();
        }
        r.map_err(yournotes::error::Error::from)
    };
    assert_eq!(cite(r#"{"page":1}"#).await.unwrap_err().code, Code::Conflict, "not ready yet");
    let (lease, _) = claim(&w).await.unwrap();
    make_ready(&w, &a, source, &lease).await;
    assert_eq!(cite(r#"{"page":2}"#).await.unwrap_err().code, Code::Conflict, "no such page");
    assert_eq!(cite(r#"{"slide":1}"#).await.unwrap_err().code, Code::Conflict, "not a place in this file");
    for bad in [r#"{"page":0}"#, r#"{"page":1,"slide":1}"#, r#"{"lines":[3,2]}"#, "{}"] {
        assert!(cite(bad).await.is_err(), "{bad} is not a location");
    }
    cite(r#"{"page":1}"#).await.unwrap();
    // The title is the database's, and the citation outlives the file.
    let mut tx = db::as_session(&w.api, &a.token).await.unwrap();
    sqlx::query("SELECT delete_source($1)").bind(source).execute(&mut *tx).await.unwrap();
    let (file, title): (Option<Uuid>, String) =
        sqlx::query_as("SELECT source_id, source_title FROM citation").fetch_one(&mut *tx).await.unwrap();
    assert_eq!((file, title.as_str()), (None, "f.pdf"));
}

#[tokio::test]
async fn one_file_that_will_not_delete_does_not_stop_cleanup() {
    use axum::http::{StatusCode, Uri};
    use yournotes::storage::{Account, Blobs, Queue};

    let w = world().await;
    let (stuck, fine) = (Uuid::new_v4(), Uuid::new_v4());
    exec(&w.owner, &format!("INSERT INTO file_cleanup (source_id, queued_at) VALUES ('{stuck}', now() - interval '1 hour'), ('{fine}', now())")).await;
    // A file store that refuses to delete one of the two.
    let refuse = stuck.to_string();
    let store = axum::Router::new().fallback(move |uri: Uri| {
        let code = if uri.path().contains(&refuse) { StatusCode::FORBIDDEN } else { StatusCode::ACCEPTED };
        async move { code }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, store).await });
    let account = Account::new("test", "c2VjcmV0").unwrap();
    let blobs = Blobs::new(account.clone(), &url, "files");
    let queue = Queue::new(account, &url, "jobs");

    let result = yournotes::services::maintenance::run(&w.worker, &blobs, &queue).await;
    assert!(result.is_err(), "the failure is still reported");
    let left: Vec<(Uuid,)> = sqlx::query_as("SELECT source_id FROM file_cleanup").fetch_all(&w.owner).await.unwrap();
    assert_eq!(left, vec![(stuck,)]);
}

#[tokio::test]
async fn an_upload_is_swept_when_idle_not_when_merely_old() {
    let w = world().await;
    let a = user(&w, "a").await;
    let mut tx = db::as_session(&w.api, &a.token).await.unwrap();
    let (slow,): (Uuid,) = sqlx::query_as("SELECT start_upload($1, 'slow.pdf', 'application/pdf')")
        .bind(a.notebook)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    let (stuck,): (Uuid,) = sqlx::query_as("SELECT start_upload($1, 'stuck.pdf', 'application/pdf')")
        .bind(a.notebook)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    // Both began long ago; only one is still sending.
    exec(
        &w.owner,
        "UPDATE source SET created_at = now() - interval '5 hours', touched_at = now() - interval '5 hours'",
    )
    .await;
    let mut tx = db::as_session(&w.api, &a.token).await.unwrap();
    sqlx::query("UPDATE source SET touched_at = now() WHERE id = $1").bind(slow).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    sqlx::query("SELECT sweep()").execute(&w.worker).await.unwrap();
    let left: Vec<(Uuid,)> = sqlx::query_as("SELECT id FROM source").fetch_all(&w.owner).await.unwrap();
    assert_eq!(left, [(slow,)], "{stuck} should be gone");
}

#[tokio::test]
async fn the_shared_model_limit_is_checked_and_reserved_in_the_database() {
    let w = world().await;
    let (a, b) = (user(&w, "a").await, user(&w, "b").await);
    let reserve = |token: String, tokens: i32| {
        let pool = w.gateway.clone();
        async move {
            let mut tx = db::as_session(&pool, &token).await.unwrap();
            let row: (Option<Uuid>, Option<time::OffsetDateTime>) =
                sqlx::query_as("SELECT id, retry_at FROM reserve_usage($1, 100, 1000)")
                    .bind(tokens)
                    .fetch_one(&mut *tx)
                    .await
                    .unwrap();
            tx.commit().await.unwrap();
            row
        }
    };
    assert!(reserve(a.token.clone(), 60).await.0.is_some());
    assert!(reserve(a.token.clone(), 60).await.0.is_some(), "under the limit until it is reached");
    let (id, retry_at) = reserve(a.token.clone(), 60).await;
    assert!(id.is_none() && retry_at.is_some(), "over it now, with a time to try again");
    assert!(reserve(b.token.clone(), 60).await.0.is_some(), "another person is unaffected");
    // Sent together, they cannot all pass.
    let c = user(&w, "c").await;
    let results = futures::future::join_all((0..6).map(|_| reserve(c.token.clone(), 60))).await;
    assert_eq!(results.iter().filter(|r| r.0.is_some()).count(), 2);
}

#[tokio::test]
async fn deleting_and_claiming_together_cannot_deadlock() {
    let w = world().await;
    let a = user(&w, "a").await;
    for round in 0..8u8 {
        let (source, _) = upload(&w, &a, round + 1).await.unwrap();
        let delete = async {
            let mut tx = db::as_session(&w.api, &a.token).await.unwrap();
            sqlx::query("SELECT delete_source($1)").bind(source).execute(&mut *tx).await.unwrap();
            tx.commit().await.unwrap();
        };
        let both = async { tokio::join!(delete, claim(&w)) };
        tokio::time::timeout(std::time::Duration::from_secs(20), both).await.expect("no deadlock");
    }
}

#[tokio::test]
async fn the_api_sees_a_jobs_progress_but_not_its_lease() {
    let w = world().await;
    let a = user(&w, "a").await;
    upload(&w, &a, 1).await.unwrap();
    let mut tx = db::as_session(&w.api, &a.token).await.unwrap();
    sqlx::query("SELECT parsed, chunks_total, chunks_embedded, error FROM job").fetch_all(&mut *tx).await.unwrap();
    drop(tx);
    let mut tx = db::as_session(&w.api, &a.token).await.unwrap();
    assert!(sqlx::query("SELECT lease_hash FROM job").fetch_all(&mut *tx).await.is_err());
}

/// DESIGN 17: every table, as user A against user B's rows. The tables are found, not listed, so
/// one added later without row-level security fails here.
#[tokio::test]
async fn no_table_shows_one_user_another_users_rows() {
    let w = world().await;
    let (a, b) = (user(&w, "a").await, user(&w, "b").await);
    // B owns a row in every table that has an owner.
    let (source, _) = upload(&w, &b, 1).await.unwrap();
    let (lease, _) = claim(&w).await.unwrap();
    make_ready(&w, &b, source, &lease).await;
    create_note(&w, &b, "b's").await.unwrap();
    add_link(&w, &b, "https://b.example/").await.unwrap();
    let mut tx = w.owner.begin().await.unwrap();
    exec_tx(&mut tx, "SET LOCAL session_replication_role = replica").await;
    for sql in [
        format!(
            "INSERT INTO conversation (id, account_id, notebook_id) VALUES ('{2}', '{0}', '{1}')",
            b.id, b.notebook, source
        ),
        format!(
            "INSERT INTO message (id, account_id, notebook_id, conversation_id, seq, role, body) VALUES ('{2}', '{0}', '{1}', '{2}', 0, 'user', '{{}}')",
            b.id, b.notebook, source
        ),
        format!(
            "INSERT INTO citation (account_id, notebook_id, message_id, number, source_id, source_title, location) VALUES ('{0}', '{1}', '{2}', 1, '{2}', 't', '{{\"page\":1}}')",
            b.id, b.notebook, source
        ),
        format!(
            "INSERT INTO endpoint (id, account_id, name, base_url, model, context_tokens, vision, reasoning) VALUES (gen_random_uuid(), '{0}', 'n', 'https://x', 'm', 8000, false, false)",
            b.id
        ),
        format!("INSERT INTO private_grant (account_id, host, port) VALUES ('{0}', 'h', 1)", b.id),
        format!("INSERT INTO shared_usage (account_id, tokens) VALUES ('{0}', 1)", b.id),
    ] {
        exec_tx(&mut tx, &sql).await;
    }
    tx.commit().await.unwrap();
    quiz_of(&w, &b, source).await;

    let tables: Vec<(String,)> = sqlx::query_as(
        "SELECT t.table_name FROM information_schema.tables t
         JOIN information_schema.columns c USING (table_schema, table_name)
         WHERE t.table_schema = 'public' AND t.table_type = 'BASE TABLE' AND c.column_name = 'account_id'",
    )
    .fetch_all(&w.owner)
    .await
    .unwrap();
    assert!(tables.len() >= 12, "found only {tables:?}");
    for table in ["note", "note_version", "link"] {
        assert_eq!(seen(&w.api, &b.token, table).await, 1, "B has a row in {table}");
    }
    // `session` is for the auth service alone and `user_lock` for no one: they have no policy,
    // only grants, which roles_are_held_to_their_grants checks.
    for (table,) in &tables {
        if matches!(table.as_str(), "session" | "user_lock") {
            continue;
        }
        let (secured,): (bool,) =
            sqlx::query_as("SELECT relrowsecurity FROM pg_class WHERE relname = $1 AND relkind = 'r'")
                .bind(table)
                .fetch_one(&w.owner)
                .await
                .unwrap();
        assert!(secured, "{table} has no row-level security");
    }
    for (role, pool) in
        [("api", &w.api), ("gateway", &w.gateway), ("worker", &w.worker), ("auth", &w.auth), ("admin", &w.admin)]
    {
        for (table, _) in tables.iter().map(|(t,)| (t, ())) {
            if role == "auth" && table == "session" {
                continue;
            }
            let mut tx = db::as_session(pool, &a.token).await.unwrap();
            let sql = format!("SELECT count(*) FROM {table} WHERE account_id = $1");
            // A table the role has no grant on is refused outright, which is as good.
            if let Ok((rows,)) = sqlx::query_as::<_, (i64,)>(AssertSqlSafe(sql)).bind(b.id).fetch_one(&mut *tx).await {
                assert_eq!(rows, 0, "{role} saw B's rows in {table}");
            }
        }
    }
}

#[tokio::test]
async fn a_lease_writes_progress_on_its_own_job_only() {
    let w = world().await;
    let a = user(&w, "a").await;
    upload(&w, &a, 1).await.unwrap();
    upload(&w, &a, 2).await.unwrap();
    let (lease, mine) = claim(&w).await.unwrap();
    let mut tx = db::as_lease(&w.worker, &lease).await.unwrap();
    let done = sqlx::query("UPDATE job SET parsed = true").execute(&mut *tx).await.unwrap();
    assert_eq!(done.rows_affected(), 1, "only the leased job, not the account's other one");
    let (id,): (Uuid,) = sqlx::query_as("SELECT id FROM job WHERE parsed").fetch_one(&mut *tx).await.unwrap();
    assert_eq!(id, mine);
}

fn roles() -> Vec<String> {
    setup::ROLES.iter().map(|r| (*r).to_owned()).collect()
}

async fn tables_report(w: &World) -> String {
    let find = "SELECT c.relname::text, c.relrowsecurity, c.relforcerowsecurity FROM pg_class c
         JOIN pg_namespace n ON n.oid = c.relnamespace
         WHERE n.nspname = 'public' AND c.relkind IN ('r', 'p') ORDER BY 1";
    let rows: Vec<(String, bool, bool)> = sqlx::query_as(find).fetch_all(&w.owner).await.unwrap();
    let lines: String = rows.iter().map(|(table, on, forced)| format!("{table} rls={on} forced={forced}\n")).collect();
    format!("# tables: row security on, forced for the owner\n{lines}")
}

async fn column_grants_report(w: &World) -> String {
    let find = "SELECT grantee::text, table_name::text, privilege_type::text, array_agg(column_name::text ORDER BY column_name)
         FROM information_schema.column_privileges
         WHERE table_schema = 'public' AND grantee = ANY($1)
         GROUP BY 1, 2, 3 ORDER BY 1, 2, 3";
    let rows: Vec<(String, String, String, Vec<String>)> =
        sqlx::query_as(find).bind(roles()).fetch_all(&w.owner).await.unwrap();
    let lines: String = rows.iter().map(|(r, t, p, c)| format!("{r} {t} {p} ({})\n", c.join(", "))).collect();
    format!("\n# column grants: role, table, privilege, columns\n{lines}")
}

type Policy = (String, String, String, Vec<String>, String, Option<String>, Option<String>);

async fn policies_report(w: &World) -> String {
    let find = "SELECT tablename::text, policyname::text, permissive::text, roles::text[], cmd::text, qual, with_check
         FROM pg_policies WHERE schemaname = 'public' ORDER BY 1, 2";
    let rows: Vec<Policy> = sqlx::query_as(find).fetch_all(&w.owner).await.unwrap();
    let line = |(table, name, kind, roles, command, using, check): &Policy| {
        let (using, check) = (using.clone().unwrap_or_default(), check.clone().unwrap_or_default());
        format!("{table} {name} {kind} [{}] {command} using({using}) check({check})\n", roles.join(", "))
    };
    let lines: String = rows.iter().map(line).collect();
    format!("\n# policies: table, name, kind, roles, command, using, with check\n{lines}")
}

async fn functions_report(w: &World) -> String {
    let find = "SELECT p.oid::regprocedure::text, p.prosecdef,
                COALESCE((SELECT array_agg(r ORDER BY r) FROM unnest($1::text[]) r
                          WHERE has_function_privilege(r, p.oid, 'EXECUTE')), '{}')
         FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
         WHERE n.nspname = 'public' ORDER BY 1";
    let rows: Vec<(String, bool, Vec<String>)> = sqlx::query_as(find).bind(roles()).fetch_all(&w.owner).await.unwrap();
    let lines: String = rows.iter().map(|(f, d, c)| format!("{f} definer={d} [{}]\n", c.join(", "))).collect();
    format!("\n# functions: signature, runs as its owner, roles that may call it\n{lines}")
}

/// Everything each role may touch, as text, so any change to access shows up in a diff.
async fn access_report(w: &World) -> String {
    [tables_report(w).await, column_grants_report(w).await, policies_report(w).await, functions_report(w).await]
        .concat()
}

/// The access report is checked in. A change to it is a change to who can read what, so it must show
/// in the diff of the pull request. Regenerate with `UPDATE_SNAPSHOT=1 cargo test --test database`.
#[tokio::test]
async fn access_matches_the_checked_in_report() {
    let w = world().await;
    let report = access_report(&w).await;
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/access.snap");
    if std::env::var_os("UPDATE_SNAPSHOT").is_some() {
        std::fs::write(path, &report).unwrap();
    }
    let saved = std::fs::read_to_string(path).unwrap_or_default();
    assert!(
        report == saved,
        "who can access what has changed; review the difference, then run with UPDATE_SNAPSHOT=1\n--- now ---\n{report}"
    );
}

/// Running `migrate` again on a finished database changes nothing.
#[tokio::test]
async fn migrate_can_run_twice() {
    let w = world().await;
    let before = access_report(&w).await;
    let passwords: Vec<_> = setup::ROLES.iter().map(|r| (*r, "pw".to_owned())).collect();
    setup::migrate(&w.owner, &Limits::defaults().unwrap(), &passwords).await.unwrap();
    assert!(before == access_report(&w).await, "a second migrate changed access");
}

/// A note with one passage, waiting to be read.
async fn note(w: &World, u: &User) {
    let mut tx = db::as_session(&w.api, &u.token).await.unwrap();
    sqlx::query("SELECT * FROM create_note($1, 'n', 'text', 'req')").bind(u.notebook).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
}

/// Claims a note's job and publishes it with one passage embedded by model "m".
async fn make_note_ready(w: &World, u: &User) {
    let (lease, job) = claim(w).await.unwrap();
    let (version,): (Uuid,) =
        sqlx::query_as("SELECT note_version_id FROM job WHERE id = $1").bind(job).fetch_one(&w.owner).await.unwrap();
    let mut tx = db::as_lease(&w.worker, &lease).await.unwrap();
    sqlx::query(
        "INSERT INTO chunk (account_id, notebook_id, note_version_id, seq, location, body)
         VALUES ($1, $2, $3, 0, '{\"lines\":[1,1]}', 'text')",
    )
    .bind(u.id)
    .bind(u.notebook)
    .bind(version)
    .execute(&mut *tx)
    .await
    .unwrap();
    exec_tx(&mut tx, "UPDATE chunk SET embedding = '[1,0]', embedding_model = 'm'").await;
    exec_tx(&mut tx, "SELECT ingest_publish()").await;
    tx.commit().await.unwrap();
}

async fn one_text(w: &World, sql: &str) -> String {
    sqlx::query_as::<_, (String,)>(AssertSqlSafe(sql.to_owned())).fetch_one(&w.owner).await.unwrap().0
}

const STATE: &str = "SELECT concat_ws(' ', (SELECT status FROM source), (SELECT ready FROM note_version),
    (SELECT count(*) FROM chunk WHERE embedding IS NULL),
    (SELECT string_agg(state || ':' || parsed::text || ':' || chunks_embedded, ',') FROM job))";

#[tokio::test]
async fn a_new_embedding_model_puts_files_and_notes_back_to_be_embedded_only() {
    let w = world().await;
    let a = user(&w, "a").await;
    let (source, _) = upload(&w, &a, 1).await.unwrap();
    let (lease, _) = claim(&w).await.unwrap();
    make_ready(&w, &a, source, &lease).await;
    exec(&w.owner, "UPDATE job SET parsed = true, chunks_total = 1, chunks_embedded = 1").await;
    note(&w, &a).await;
    make_note_ready(&w, &a).await;
    assert_eq!(setup::reembed(&w.owner, "m").await.unwrap(), 0, "the same model changes nothing");
    // A file whose job failed on its pictures is still searched, so it is embedded again too.
    exec(&w.owner, "UPDATE job SET state = 'failed', error = 'pictures' WHERE source_id IS NOT NULL").await;
    assert_eq!(setup::reembed(&w.owner, "new").await.unwrap(), 2);
    let state = one_text(&w, STATE).await;
    assert!(state.starts_with("processing f 2 ") && state.matches("queued:true:0").count() == 2, "{state}");
    // A job a worker holds is taken from it, so nothing more is written under the old model.
    let (lease, _) = claim(&w).await.unwrap();
    exec(&w.owner, "UPDATE chunk SET embedding = '[1,0]', embedding_model = 'm'").await;
    assert_eq!(setup::reembed(&w.owner, "new").await.unwrap(), 2);
    let mut tx = db::as_lease(&w.worker, &lease).await.unwrap();
    let held = sqlx::query("SELECT renew_lease()").execute(&mut *tx).await;
    assert_eq!(yournotes::error::Error::from(held.unwrap_err()).code, Code::LeaseLost);
}

#[tokio::test]
async fn development_starts_with_a_shared_model_and_keeps_an_admins_choice() {
    let w = world().await;
    let limits = Limits::load().unwrap();
    let vault = Vault::parse("1:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=").unwrap();
    let start = |key: Option<&str>| Start { test_url: Some("http://fake:8080/v1".into()), key: key.map(Into::into) };
    let saved = async || -> (Uuid, String, Option<Vec<u8>>, Option<i32>) {
        let sql = "SELECT id, base_url, key_cipher, key_version FROM endpoint WHERE account_id IS NULL";
        sqlx::query_as(sql).fetch_one(&w.owner).await.unwrap()
    };
    start_shared_model(&w.owner, &limits, &vault, &start(None)).await.unwrap();
    let (id, url, cipher, _) = saved().await;
    assert_eq!((url.as_str(), cipher), ("http://fake:8080/v1", None));

    // A key replaces the test provider's model, and is encrypted for that row and URL.
    start_shared_model(&w.owner, &limits, &vault, &start(Some("sk-one"))).await.unwrap();
    let (same, url, cipher, version) = saved().await;
    assert_eq!((same, &url), (id, &limits.default_model_url));
    let bound = model_key_binding(None, id, &url);
    assert_eq!(vault.decrypt(&cipher.unwrap(), version.unwrap(), &bound).unwrap(), "sk-one");

    sqlx::query("UPDATE endpoint SET base_url = 'https://models.example/v1'").execute(&w.owner).await.unwrap();
    for key in [None, Some("sk-two")] {
        start_shared_model(&w.owner, &limits, &vault, &start(key)).await.unwrap();
        assert_eq!(saved().await.1, "https://models.example/v1");
    }
}

// ---- links

/// A new link and the upload for its first copy.
async fn add_link(w: &World, u: &User, url: &str) -> yournotes::error::Result<Uuid> {
    let mut tx = db::as_session(&w.api, &u.token).await?;
    let (source,): (Uuid,) =
        sqlx::query_as("SELECT start_link($1, $2, 't')").bind(u.notebook).bind(url).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(source)
}

/// The job, if the content is new, and the copy that is now the latest.
async fn finish_link(w: &World, u: &User, source: Uuid, hash: u8) -> yournotes::error::Result<(Option<Uuid>, Uuid)> {
    let mut tx = db::as_session(&w.api, &u.token).await?;
    let done = sqlx::query_as("SELECT job_id, source_id FROM finish_link($1, 'application/pdf', $2, 10, 'req')")
        .bind(source)
        .bind(vec![hash; 32])
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(done)
}

async fn refresh(w: &World, u: &User, link: Uuid) -> yournotes::error::Result<Uuid> {
    let mut tx = db::as_session(&w.api, &u.token).await?;
    let (source,): (Uuid,) = sqlx::query_as("SELECT start_refresh($1)").bind(link).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(source)
}

async fn link_of(w: &World, source: Uuid) -> Uuid {
    let find = "SELECT link_id FROM source WHERE id = $1";
    sqlx::query_as::<_, (Uuid,)>(find).bind(source).fetch_one(&w.owner).await.unwrap().0
}

/// The next job, read and published.
async fn read_next(w: &World, u: &User, source: Uuid) {
    let (lease, _) = claim(w).await.unwrap();
    make_ready(w, u, source, &lease).await;
}

async fn chunks_of(w: &World, source: Uuid) -> i64 {
    count(w, &format!("SELECT count(*) FROM chunk WHERE source_id = '{source}'")).await
}

#[tokio::test]
async fn one_user_never_reaches_anothers_links() {
    let w = world().await;
    let (a, b) = (user(&w, "a").await, user(&w, "b").await);
    let uploading = add_link(&w, &b, "https://b.example/").await.unwrap();
    let link = link_of(&w, uploading).await;
    assert_eq!((seen(&w.api, &a.token, "link").await, seen(&w.api, &b.token, "link").await), (0, 1));
    assert_eq!(finish_link(&w, &a, uploading, 1).await.unwrap_err().code, Code::NotFound);
    finish_link(&w, &b, uploading, 1).await.unwrap();
    assert_eq!(refresh(&w, &a, link).await.unwrap_err().code, Code::NotFound);
    let gone = call(&w, &a, "SELECT delete_source($1)", uploading).await;
    assert_eq!(gone.unwrap_err().code, Code::NotFound);
    let into = User { notebook: b.notebook, token: a.token.clone(), id: a.id };
    assert_eq!(add_link(&w, &into, "https://a.example/").await.unwrap_err().code, Code::NotFound);
    assert_eq!(count(&w, "SELECT count(*) FROM link").await, 1);
    // Nobody writes a link except through the functions.
    let mut tx = db::as_session(&w.api, &b.token).await.unwrap();
    for sql in ["UPDATE link SET url = 'x'", "DELETE FROM link"] {
        assert!(sqlx::query(sql).execute(&mut *tx).await.is_err(), "{sql}");
        tx = db::as_session(&w.api, &b.token).await.unwrap();
    }
}

#[tokio::test]
async fn a_link_keeps_one_searchable_copy_and_those_that_were_cited() {
    let w = world().await;
    let a = user(&w, "a").await;
    let first = add_link(&w, &a, "https://x.example/").await.unwrap();
    let link = link_of(&w, first).await;
    assert_eq!(add_link(&w, &a, "https://x.example/").await.unwrap_err().code, Code::Conflict);
    assert_eq!(refresh(&w, &a, link).await.unwrap_err().code, Code::Conflict, "while fetching");
    assert!(finish_link(&w, &a, first, 1).await.unwrap().0.is_some());
    assert_eq!(refresh(&w, &a, link).await.unwrap_err().code, Code::Conflict, "while waiting");
    read_next(&w, &a, first).await;

    // The same content again is no new copy.
    let again = refresh(&w, &a, link).await.unwrap();
    assert_eq!(finish_link(&w, &a, again, 1).await.unwrap(), (None, first));
    assert_eq!(count(&w, "SELECT count(*) FROM source").await, 1);

    // A new copy is searched in place of the old one, once it has been read.
    let second = refresh(&w, &a, link).await.unwrap();
    finish_link(&w, &a, second, 2).await.unwrap();
    assert_eq!(chunks_of(&w, first).await, 1, "searched until the new one is ready");
    read_next(&w, &a, second).await;
    assert_eq!((chunks_of(&w, first).await, chunks_of(&w, second).await), (0, 1));
    // Content that came back is a new copy, not a duplicate; the old one is still cited.
    let message = an_answer(&w, &a).await;
    let cite = format!(
        "INSERT INTO citation (account_id, notebook_id, message_id, number, source_id, source_title, location)
         VALUES ('{}', '{}', '{message}', 1, '{first}', 't', '{{\"page\":1}}')",
        a.id, a.notebook
    );
    let mut tx = db::as_session(&w.api, &a.token).await.unwrap();
    exec_tx(&mut tx, &cite).await;
    tx.commit().await.unwrap();
    let third = refresh(&w, &a, link).await.unwrap();
    finish_link(&w, &a, third, 1).await.unwrap();
    read_next(&w, &a, third).await;

    // Old copies go some days after they were replaced, unless an answer cites them.
    let sweep = async || sqlx::query("SELECT sweep()").execute(&w.worker).await.unwrap();
    sweep().await;
    assert_eq!(count(&w, "SELECT count(*) FROM source").await, 3);
    exec(&w.owner, "UPDATE source SET created_at = created_at - interval '60 days'").await;
    sweep().await;
    let left: Vec<(Uuid,)> =
        sqlx::query_as("SELECT id FROM source ORDER BY created_at").fetch_all(&w.owner).await.unwrap();
    assert_eq!(left, [(first,), (third,)]);
}

#[tokio::test]
async fn a_link_goes_with_its_last_copy_and_a_duplicate_rule_spares_copies() {
    let w = world().await;
    let a = user(&w, "a").await;
    // A first fetch that failed leaves no link.
    let failed = add_link(&w, &a, "https://x.example/").await.unwrap();
    let mut tx = db::as_session(&w.api, &a.token).await.unwrap();
    sqlx::query("DELETE FROM source WHERE id = $1").bind(failed).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(count(&w, "SELECT count(*) FROM link").await, 0);

    // The same content as a link and as an upload, and as two links, is allowed.
    upload(&w, &a, 1).await.unwrap();
    for url in ["https://x.example/", "https://y.example/"] {
        let source = add_link(&w, &a, url).await.unwrap();
        finish_link(&w, &a, source, 1).await.unwrap();
    }
    assert_eq!(upload(&w, &a, 1).await.unwrap_err().code, Code::Conflict);
    // A copy that could not be read is replaced by the next fetch.
    let z = add_link(&w, &a, "https://z.example/").await.unwrap();
    finish_link(&w, &a, z, 9).await.unwrap();
    let link = link_of(&w, z).await;
    exec(&w.owner, &format!("UPDATE source SET status = 'failed', error = 'x' WHERE id = '{z}'")).await;
    let next = refresh(&w, &a, link).await.unwrap();
    finish_link(&w, &a, next, 9).await.unwrap();
    assert_eq!(count(&w, &format!("SELECT count(*) FROM source WHERE link_id = '{link}'")).await, 1);
    // Deleting the notebook takes the links with it.
    call(&w, &a, "SELECT delete_notebook($1)", a.notebook).await.unwrap();
    assert_eq!(count(&w, "SELECT count(*) FROM link").await, 0);
}

#[tokio::test]
async fn a_cited_heading_cut_to_the_longest_kept_is_still_found_in_its_note() {
    let w = world().await;
    let found = "SELECT in_note($1, $2, $3)";
    let cited = serde_json::json!({"heading": "abc", "paragraph": 1});
    for (body, longest, expected) in [("# abcdef", 3, true), ("abcdef\n===", 3, true), ("# abcdef", 6, false)] {
        let query = sqlx::query_as(found).bind(&cited).bind(body).bind(longest);
        let (is_in,): (bool,) = query.fetch_one(&w.owner).await.unwrap();
        assert_eq!(is_in, expected, "{body} {longest}");
    }
}

/// A new copy of a link whose text is searchable and whose picture waits: it, the picture and the lease.
async fn pictured_copy(w: &World, u: &User, source: Uuid, hash: u8) -> (Uuid, String) {
    finish_link(w, u, source, hash).await.unwrap();
    let (lease, _) = claim(w).await.unwrap();
    let picture = add_picture(w, u, source, &lease, 1).await.unwrap();
    make_searchable(w, u, source, &lease).await;
    (picture, lease)
}

#[tokio::test]
async fn a_newer_copy_ends_the_reading_of_older_ones_and_pictures_go_with_their_copies() {
    let w = world().await;
    let a = user(&w, "a").await;
    let first = add_link(&w, &a, "https://x.example/").await.unwrap();
    let link = link_of(&w, first).await;
    let (kept, old_lease) = pictured_copy(&w, &a, first, 1).await;
    let second = refresh(&w, &a, link).await.unwrap();
    let (swept, _) = pictured_copy(&w, &a, second, 2).await;

    // The newer copy's text ends the older one's job: its worker can write nothing more.
    assert_eq!((chunks_of(&w, first).await, chunks_of(&w, second).await), (0, 1));
    let left = format!("SELECT count(*) FROM picture WHERE id = '{kept}' AND state = 'unread'");
    assert_eq!(count(&w, &left).await, 1);
    let mut tx = db::as_lease(&w.worker, &old_lease).await.unwrap();
    assert!(sqlx::query("SELECT hold_lease()").execute(&mut *tx).await.is_err());
    drop(tx);

    // A quiz's citation keeps an old copy as an answer's does. The other goes, with its picture.
    quiz_of(&w, &a, first).await;
    let third = refresh(&w, &a, link).await.unwrap();
    finish_link(&w, &a, third, 3).await.unwrap();
    read_next(&w, &a, third).await;
    exec(&w.owner, "UPDATE source SET created_at = created_at - interval '60 days'").await;
    sqlx::query("SELECT sweep()").execute(&w.worker).await.unwrap();
    let queued = |id: Uuid| format!("SELECT count(*) FROM file_cleanup WHERE source_id = '{id}'");
    assert_eq!((count(&w, &queued(kept)).await, count(&w, &queued(swept)).await), (0, 1));
    let copies = "SELECT count(*) FROM source WHERE link_id IS NOT NULL";
    assert_eq!(count(&w, copies).await, 2);

    // Deleting the link takes every copy's pictures.
    call(&w, &a, "SELECT delete_source($1)", third).await.unwrap();
    assert_eq!((count(&w, &queued(kept)).await, count(&w, "SELECT count(*) FROM picture").await), (1, 0));
}

#[tokio::test]
async fn a_copy_being_embedded_again_when_a_newer_one_is_published_can_still_be_refreshed() {
    let w = world().await;
    let a = user(&w, "a").await;
    let first = add_link(&w, &a, "https://x.example/").await.unwrap();
    let link = link_of(&w, first).await;
    finish_link(&w, &a, first, 1).await.unwrap();
    read_next(&w, &a, first).await;
    let second = refresh(&w, &a, link).await.unwrap();
    finish_link(&w, &a, second, 2).await.unwrap();
    assert_eq!(setup::reembed(&w.owner, "new").await.unwrap(), 1);
    read_next(&w, &a, second).await;
    let ready = format!("SELECT count(*) FROM source WHERE id = '{first}' AND status = 'ready'");
    assert_eq!(count(&w, &ready).await, 1);
    refresh(&w, &a, link).await.unwrap();
}

/// Runs `sql` under the lease while the owner's lock is held, as a delete holds it before it locks
/// jobs. The publish must wait there, holding no lock on its job, or the two can deadlock.
async fn waits_for_its_owner(w: &World, u: &User, lease: &str, job: Uuid, sql: &'static str) {
    let mut held = w.owner.begin().await.unwrap();
    let lock = "SELECT account_id FROM user_lock WHERE account_id = $1 FOR UPDATE";
    sqlx::query(lock).bind(u.id).fetch_one(&mut *held).await.unwrap();
    let mut tx = db::as_lease(&w.worker, lease).await.unwrap();
    let publish = tokio::spawn(async move {
        exec_tx(&mut tx, sql).await;
        tx.commit().await.unwrap();
    });
    let waiting =
        "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock'";
    while count(w, waiting).await == 0 {
        assert!(!publish.is_finished(), "{sql} did not wait");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let free = "SELECT id FROM job WHERE id = $1 FOR UPDATE NOWAIT";
    sqlx::query(free).bind(job).fetch_one(&mut *held).await.expect("the job is not locked yet");
    held.commit().await.unwrap();
    publish.await.unwrap();
}

#[tokio::test]
async fn publishing_a_links_copy_locks_its_owner_before_its_job() {
    let w = world().await;
    let a = user(&w, "a").await;
    let first = add_link(&w, &a, "https://x.example/").await.unwrap();
    finish_link(&w, &a, first, 1).await.unwrap();
    let (lease, job) = claim(&w).await.unwrap();
    add_text(&w, &a, first, &lease).await;
    for sql in ["SELECT ingest_publish_text()", "SELECT ingest_publish()"] {
        waits_for_its_owner(&w, &a, &lease, job, sql).await;
    }
}

// ---- pictures and quizzes

/// The endpoints the gateway's role sees with this lease.
async fn models_for_lease(w: &World, lease: &str) -> Vec<Uuid> {
    let mut tx = db::as_lease(&w.gateway, lease).await.unwrap();
    let found: Vec<(Uuid,)> = sqlx::query_as("SELECT id FROM endpoint").fetch_all(&mut *tx).await.unwrap();
    found.into_iter().map(|(id,)| id).collect()
}

async fn add_model(w: &World, owner: Option<Uuid>) -> Uuid {
    let insert = "INSERT INTO endpoint (id, account_id, name, base_url, model, context_tokens, vision, reasoning)
        VALUES (gen_random_uuid(), $1, 'n', 'https://x', 'm', 8000, false, false) RETURNING id";
    sqlx::query_as::<_, (Uuid,)>(insert).bind(owner).fetch_one(&w.owner).await.unwrap().0
}

#[tokio::test]
async fn a_lease_reaches_only_the_model_its_job_was_queued_with() {
    let w = world().await;
    let (a, b) = (user(&w, "a").await, user(&w, "b").await);
    let shared = add_model(&w, None).await;
    let (own, spare, theirs) =
        (add_model(&w, Some(a.id)).await, add_model(&w, Some(a.id)).await, add_model(&w, Some(b.id)).await);
    exec(&w.owner, &format!("UPDATE account SET model_choice = 'own', chosen_endpoint = '{own}' WHERE email = 'a'"))
        .await;
    upload(&w, &a, 1).await.unwrap();
    upload(&w, &b, 2).await.unwrap();
    let (first, second) = (claim(&w).await.unwrap(), claim(&w).await.unwrap());
    let pinned = |job: Uuid| {
        let find = format!("SELECT endpoint_id FROM job WHERE id = '{job}'");
        let owner = w.owner.clone();
        async move { sqlx::query_as::<_, (Uuid,)>(AssertSqlSafe(find)).fetch_one(&owner).await.unwrap().0 }
    };
    for (lease, job) in [first, second] {
        let model = pinned(job).await;
        assert!(model == own || model == shared, "the choice at the time");
        assert_eq!(models_for_lease(&w, &lease).await, [model]);
    }
    assert_eq!(models_for_lease(&w, "forged").await, Vec::<Uuid>::new());
    // A session still sees the account's own models and the shared one, and never another's.
    let mut tx = db::as_session(&w.gateway, &a.token).await.unwrap();
    let mut seen: Vec<(Uuid,)> = sqlx::query_as("SELECT id FROM endpoint").fetch_all(&mut *tx).await.unwrap();
    seen.sort();
    let mut mine = vec![(own,), (spare,), (shared,)];
    mine.sort();
    assert_eq!(seen, mine);
    assert!(!seen.contains(&(theirs,)));
}

/// A published quiz of one question about a ready file, answered once. Returns the quiz.
async fn quiz_of(w: &World, u: &User, source: Uuid) -> Uuid {
    add_model(w, Some(u.id)).await;
    exec(
        &w.owner,
        "UPDATE account a SET model_choice = 'own', chosen_endpoint = e.id FROM endpoint e
        WHERE e.account_id = a.id",
    )
    .await;
    let (quiz, _) = create_quiz(w, u, &[source], &[]).await.unwrap();
    // The quiz's job is the one to claim.
    exec(&w.owner, "DELETE FROM job WHERE quiz_id IS NULL").await;
    let (lease, _) = claim(w).await.unwrap();
    publish_quiz(w, &lease, &[question("page", source)]).await;
    let mut tx = db::as_session(&w.api, &u.token).await.unwrap();
    let (attempt,): (Uuid,) =
        sqlx::query_as("INSERT INTO quiz_attempt (account_id, notebook_id, quiz_id) VALUES ($1, $2, $3) RETURNING id")
            .bind(u.id)
            .bind(u.notebook)
            .bind(quiz)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    sqlx::query(
        "INSERT INTO quiz_response (account_id, notebook_id, quiz_id, attempt_id, question_id, choice)
         SELECT account_id, notebook_id, quiz_id, $1, id, 0 FROM quiz_question WHERE quiz_id = $2",
    )
    .bind(attempt)
    .bind(quiz)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    quiz
}

async fn create_quiz(w: &World, u: &User, files: &[Uuid], notes: &[Uuid]) -> yournotes::error::Result<(Uuid, Uuid)> {
    let mut tx = db::as_session(&w.api, &u.token).await?;
    let made = sqlx::query_as("SELECT quiz_id, job_id FROM create_quiz($1, $2, $3, 3, 80, 'req')")
        .bind(u.notebook)
        .bind(files)
        .bind(notes)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(made)
}

/// A question as the worker publishes it, citing page 1 of a file or the start of a note version.
fn question(kind: &str, id: Uuid) -> serde_json::Value {
    let cited = match kind {
        "page" => serde_json::json!({"file": id, "version": null, "location": {"page": 1}}),
        _ => serde_json::json!({"file": null, "version": id, "location": {"heading": null, "paragraph": 1}}),
    };
    serde_json::json!({"text": "Q?", "options": ["a", "b"], "correct": 1, "citations": [cited]})
}

async fn publish_quiz(w: &World, lease: &str, questions: &[serde_json::Value]) {
    let mut tx = db::as_lease(&w.worker, lease).await.unwrap();
    save_questions(&mut tx, questions, 1).await;
    exec_tx(&mut tx, "SELECT quiz_publish('none passed')").await;
    tx.commit().await.unwrap();
}

async fn save_questions(tx: &mut db::Tx, questions: &[serde_json::Value], next: i32) {
    sqlx::query("SELECT quiz_save($1, $2)")
        .bind(serde_json::json!(questions))
        .bind(serde_json::json!({"next": next}))
        .execute(&mut **tx)
        .await
        .unwrap();
}

/// The bodies of the passages a quiz lease can read.
async fn passages_for(w: &World, lease: &str) -> Vec<Uuid> {
    let mut tx = db::as_lease(&w.worker, lease).await.unwrap();
    let found: Vec<(Uuid,)> = sqlx::query_as("SELECT doc FROM quiz_passages()").fetch_all(&mut *tx).await.unwrap();
    found.into_iter().map(|(doc,)| doc).collect()
}

/// A user with a chosen model, one ready file and one ready note.
async fn with_material(w: &World, name: &str, hash: u8) -> (User, Uuid, Uuid) {
    let u = user(w, name).await;
    let model = add_model(w, Some(u.id)).await;
    let choose = format!("UPDATE account SET model_choice = 'own', chosen_endpoint = '{model}' WHERE id = '{}'", u.id);
    exec(&w.owner, &choose).await;
    let (source, _) = upload(w, &u, hash).await.unwrap();
    let (lease, _) = claim(w).await.unwrap();
    make_ready(w, &u, source, &lease).await;
    let (note, _) = create_note(w, &u, "text").await.unwrap();
    let version = current(w, note).await;
    ready_note(w, &u, version).await;
    (u, source, note)
}

#[tokio::test]
async fn a_quiz_reads_a_files_own_words_and_nothing_read_from_its_pictures() {
    let w = world().await;
    let (a, file, _) = with_material(&w, "a", 1).await;
    for (seq, kind) in [(1, "transcription"), (2, "description")] {
        let insert = "INSERT INTO chunk (account_id, notebook_id, source_id, seq, location, body, kind)
            VALUES ($1, $2, $3, $4, '{\"page\":1}', $5, $5)";
        let query = sqlx::query(insert).bind(a.id).bind(a.notebook).bind(file).bind(seq).bind(kind);
        query.execute(&w.owner).await.unwrap();
    }
    create_quiz(&w, &a, &[file], &[]).await.unwrap();
    let (lease, _) = claim(&w).await.unwrap();
    let mut tx = db::as_lease(&w.worker, &lease).await.unwrap();
    let found: Vec<(String,)> = sqlx::query_as("SELECT body FROM quiz_passages()").fetch_all(&mut *tx).await.unwrap();
    assert_eq!(found, [("text".to_owned(),)]);
}

#[tokio::test]
async fn a_quiz_is_only_of_its_owners_ready_material() {
    let w = world().await;
    let (a, file, note) = with_material(&w, "a", 1).await;
    let (b, b_file, b_note) = with_material(&w, "b", 2).await;
    for (files, notes) in
        [(vec![b_file], vec![]), (vec![], vec![b_note]), (vec![file, b_file], vec![]), (vec![], vec![])]
    {
        assert_eq!(create_quiz(&w, &a, &files, &notes).await.unwrap_err().code, Code::Invalid);
    }
    let into_b = User { id: a.id, token: a.token.clone(), notebook: b.notebook };
    assert_eq!(create_quiz(&w, &into_b, &[file], &[]).await.unwrap_err().code, Code::NotFound);
    let (waiting, _) = upload(&w, &a, 3).await.unwrap();
    assert_eq!(create_quiz(&w, &a, &[waiting], &[]).await.unwrap_err().code, Code::Invalid);
    exec(&w.owner, &format!("DELETE FROM source WHERE id = '{waiting}'")).await;
    let (quiz, _) = create_quiz(&w, &b, &[b_file], &[b_note]).await.unwrap();
    assert_eq!(call(&w, &a, "SELECT delete_quiz($1)", quiz).await.unwrap_err().code, Code::NotFound);
    assert_eq!(count(&w, "SELECT count(*) FROM quiz").await, 1, "a refused quiz leaves nothing");

    // Without a chosen model there is no quiz.
    exec(&w.owner, "UPDATE account SET model_choice = 'shared', chosen_endpoint = NULL WHERE email = 'a'").await;
    assert_eq!(create_quiz(&w, &a, &[file], &[note]).await.unwrap_err().code, Code::Conflict);
    call(&w, &b, "SELECT delete_quiz($1)", quiz).await.unwrap();
    assert_eq!(count(&w, "SELECT count(*) FROM job WHERE quiz_id IS NOT NULL").await, 0);
}

#[tokio::test]
async fn a_quiz_lease_reads_its_own_material_and_publishes_only_what_it_can_cite() {
    let w = world().await;
    let (a, file, note) = with_material(&w, "a", 1).await;
    let (_, b_file, _) = with_material(&w, "b", 2).await;
    let version = current(&w, note).await;
    let (quiz, job) = create_quiz(&w, &a, &[file], &[note]).await.unwrap();
    let (lease, claimed) = claim(&w).await.unwrap();
    assert_eq!(claimed, job);
    assert_eq!(passages_for(&w, &lease).await, [file, version]);
    assert_eq!(passages_for(&w, "forged").await, Vec::<Uuid>::new());
    // Nothing else is opened to the lease.
    let mut tx = db::as_lease(&w.worker, &lease).await.unwrap();
    let (chunks,): (i64,) = sqlx::query_as("SELECT count(*) FROM chunk").fetch_one(&mut *tx).await.unwrap();
    assert_eq!(chunks, 0);
    assert!(sqlx::query("SELECT * FROM quiz_question").execute(&mut *tx).await.is_err());
    drop(tx);
    let mut nowhere = question("page", file);
    nowhere["citations"][0]["location"] = serde_json::json!({"page": 9});
    let questions = [question("page", b_file), nowhere, question("page", file), question("note", version)];
    publish_quiz(&w, &lease, &questions).await;
    let numbers = "SELECT string_agg(number::text, ',' ORDER BY number) FROM quiz_question";
    assert_eq!(one_text(&w, numbers).await, "1,2", "another's file and a place the file lacks are left out");
    let titles = "SELECT string_agg(source_title, ',' ORDER BY source_title) FROM quiz_citation";
    assert_eq!(one_text(&w, titles).await, "f.pdf,t");
    let state = "SELECT q.status || ':' || j.state FROM quiz q JOIN job j ON j.quiz_id = q.id";
    assert_eq!(one_text(&w, state).await, "ready:done");

    // A version a question cites is kept when the note moves on.
    save_note(&w, &a, note, "two").await.unwrap();
    exec(&w.owner, "UPDATE note_version SET created_at = now() - interval '90 days'").await;
    sqlx::query("SELECT sweep()").execute(&w.worker).await.unwrap();
    assert_eq!(count(&w, &format!("SELECT count(*) FROM note_version WHERE id = '{version}'")).await, 1);
    // Deleting the material keeps the question and the citation's name.
    call(&w, &a, "SELECT delete_source($1)", file).await.unwrap();
    call(&w, &a, "SELECT delete_note($1)", note).await.unwrap();
    let left = "SELECT count(*) FROM quiz_citation WHERE source_id IS NULL AND note_version_id IS NULL";
    assert_eq!(count(&w, left).await, 2);
    call(&w, &a, "SELECT delete_notebook($1)", a.notebook).await.unwrap();
    assert_eq!(count(&w, &format!("SELECT count(*) FROM quiz WHERE id = '{quiz}'")).await, 0);
}

#[tokio::test]
async fn a_quiz_keeps_what_was_saved_and_is_finished_with_it_when_its_job_fails() {
    let w = world().await;
    let (a, file, note) = with_material(&w, "a", 1).await;
    let (b, b_file, _) = with_material(&w, "b", 2).await;
    create_quiz(&w, &a, &[file], &[]).await.unwrap();
    assert_eq!(create_quiz(&w, &a, &[], &[note]).await.unwrap_err().code, Code::Conflict, "one at a time");
    // Another account is not held up by it.
    create_quiz(&w, &b, &[b_file], &[]).await.unwrap();
    call(&w, &b, "SELECT delete_notebook($1)", b.notebook).await.unwrap();

    let (lease, _) = claim(&w).await.unwrap();
    let mut tx = db::as_lease(&w.worker, &lease).await.unwrap();
    save_questions(&mut tx, &[question("page", file)], 1).await;
    let state = "SELECT requested || ',' || (progress->>'next') FROM quiz_state()";
    let (seen,): (String,) = sqlx::query_as(state).fetch_one(&mut *tx).await.unwrap();
    assert_eq!(seen, "3,1");
    let asked: Vec<(String,)> = sqlx::query_as("SELECT quiz_asked()").fetch_all(&mut *tx).await.unwrap();
    assert_eq!(asked, [("Q?".to_owned(),)]);
    tx.commit().await.unwrap();
    // The draft holds a key, so the browser's role cannot read where it is kept.
    let mut tx = db::as_session(&w.api, &a.token).await.unwrap();
    assert!(sqlx::query("SELECT quiz_progress FROM job").execute(&mut *tx).await.is_err());
    drop(tx);
    for hidden in ["SELECT count(*) FROM quiz_state()", "SELECT count(*) FROM quiz_asked() a"] {
        let mut tx = db::as_lease(&w.worker, "forged").await.unwrap();
        let (found,): (i64,) = sqlx::query_as(hidden).fetch_one(&mut *tx).await.unwrap();
        assert_eq!(found, 0, "{hidden}");
    }

    exec(&w.owner, "UPDATE job SET failures = 4 WHERE quiz_id IS NOT NULL").await;
    let mut tx = db::as_lease(&w.worker, &lease).await.unwrap();
    exec_tx(&mut tx, "SELECT release_job('failed')").await;
    tx.commit().await.unwrap();
    let left = "SELECT status || ':' || coalesce(error, '-') FROM quiz";
    assert_eq!(one_text(&w, left).await, "ready:-");
    create_quiz(&w, &a, &[file], &[]).await.expect("the one before is finished");
}

#[tokio::test]
async fn quizzes_are_claimed_apart_from_files_and_wait_until_a_limit_frees() {
    let w = world().await;
    let (a, file, _) = with_material(&w, "a", 1).await;
    let (_, quiz_job) = create_quiz(&w, &a, &[file], &[]).await.unwrap();
    upload(&w, &a, 3).await.unwrap();
    let of = |quizzes: bool| {
        let claim = sqlx::query_as("SELECT lease, job_id FROM claim_job($1)").bind(quizzes);
        async { claim.fetch_optional(&w.worker).await.unwrap() as Option<(String, Uuid)> }
    };
    let (_, other) = of(false).await.expect("the upload");
    assert_ne!(other, quiz_job);
    assert!(of(false).await.is_none(), "the quiz is not the file loop's");
    let (lease, claimed) = of(true).await.expect("the quiz");
    assert_eq!(claimed, quiz_job);

    let mut tx = db::as_lease(&w.worker, &lease).await.unwrap();
    exec_tx(&mut tx, "SELECT release_until(now() + interval '3 hours', 36000)").await;
    tx.commit().await.unwrap();
    let held = "SELECT state || ':' || waits || ':' || failures || ':' || (run_after > now() + interval '2 hours')
                FROM job WHERE quiz_id IS NOT NULL";
    assert_eq!(one_text(&w, held).await, "queued:1:0:true");
    // A limit that frees up after the quiz's deadline is waited for only until the deadline.
    exec(&w.owner, "UPDATE job SET run_after = now() WHERE quiz_id IS NOT NULL").await;
    let (lease, _) = of(true).await.expect("the quiz again");
    let mut tx = db::as_lease(&w.worker, &lease).await.unwrap();
    exec_tx(&mut tx, "SELECT release_until(now() + interval '24 hours', 3600)").await;
    tx.commit().await.unwrap();
    let capped =
        "SELECT (j.run_after = q.created_at + interval '1 hour')::text FROM job j JOIN quiz q ON q.id = j.quiz_id";
    assert_eq!(one_text(&w, capped).await, "true");
}

#[tokio::test]
async fn a_quiz_with_nothing_to_publish_or_no_worker_left_fails_in_words() {
    let w = world().await;
    let (a, file, _) = with_material(&w, "a", 1).await;
    create_quiz(&w, &a, &[file], &[]).await.unwrap();
    let (lease, _) = claim(&w).await.unwrap();
    publish_quiz(&w, &lease, &[]).await;
    let error = "SELECT status || ': ' || error FROM quiz";
    assert_eq!(one_text(&w, error).await, "failed: none passed");
    exec(&w.owner, "DELETE FROM quiz").await;
    create_quiz(&w, &a, &[file], &[]).await.unwrap();
    exec(&w.owner, "UPDATE job SET failures = 4 WHERE quiz_id IS NOT NULL").await;
    let (lease, _) = claim(&w).await.unwrap();
    let mut tx = db::as_lease(&w.worker, &lease).await.unwrap();
    exec_tx(&mut tx, "SELECT release_job('failed')").await;
    tx.commit().await.unwrap();
    assert!(one_text(&w, error).await.starts_with("failed: This quiz couldn't be made"));
}

/// Records a picture as the worker holding `lease` does.
async fn add_picture(w: &World, u: &User, source: Uuid, lease: &str, unit: i32) -> yournotes::error::Result<Uuid> {
    let mut tx = db::as_lease(&w.worker, lease).await?;
    let picture = Uuid::new_v4();
    let insert = "INSERT INTO picture (id, account_id, notebook_id, source_id, unit, location, media_type, size_bytes)
        VALUES ($1, $2, $3, $4, $5, jsonb_build_object('page', $5), 'image/png', 1)";
    let query = sqlx::query(insert).bind(picture).bind(u.id).bind(u.notebook).bind(source).bind(unit);
    query.execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(picture)
}

async fn cite_picture(w: &World, u: &User, source: Uuid, picture: Option<Uuid>) -> yournotes::error::Result<()> {
    let message = an_answer(w, u).await;
    let mut tx = db::as_session(&w.api, &u.token).await?;
    let insert = "INSERT INTO citation
        (account_id, notebook_id, message_id, number, source_id, source_title, location, picture_id)
        VALUES ($1, $2, $3, 1, $4, '', '{\"page\":1}', $5)";
    let query = sqlx::query(insert).bind(u.id).bind(u.notebook).bind(message).bind(source).bind(picture);
    query.execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn only_a_live_lease_queues_pictures_and_not_for_removal_at_once() {
    let w = world().await;
    let a = user(&w, "a").await;
    upload(&w, &a, 1).await.unwrap();
    let (lease, _) = claim(&w).await.unwrap();
    let queue = async |lease: &str| {
        let mut tx = db::as_lease(&w.worker, lease).await.unwrap();
        let call = sqlx::query("SELECT queue_pictures($1, 60)").bind(vec![Uuid::new_v4()]);
        let done = call.execute(&mut *tx).await;
        tx.commit().await.ok();
        done.is_ok()
    };
    assert!(!queue("forged").await);
    assert!(queue(&lease).await);
    assert_eq!(count(&w, "SELECT count(*) FROM file_cleanup WHERE queued_at > now()").await, 1);
    assert_eq!(count(&w, "SELECT count(*) FROM file_cleanup").await, 1);
}

#[tokio::test]
async fn a_picture_is_its_owners_alone_and_only_its_own_file_cites_it() {
    let w = world().await;
    let (a, b) = (user(&w, "a").await, user(&w, "b").await);
    let (file, _) = upload(&w, &a, 1).await.unwrap();
    let (lease, _) = claim(&w).await.unwrap();
    let picture = add_picture(&w, &a, file, &lease, 1).await.unwrap();
    assert_eq!((seen(&w.api, &a.token, "picture").await, seen(&w.api, &b.token, "picture").await), (1, 0));
    // A lease records pictures of its own file only, whoever's name it gives.
    let (other, _) = upload(&w, &b, 2).await.unwrap();
    assert!(add_picture(&w, &b, other, &lease, 1).await.is_err());
    assert!(add_picture(&w, &a, other, &lease, 2).await.is_err());
    make_ready(&w, &a, file, &lease).await;
    // Another person's job, and the owner's next one, see none of this file's pictures.
    let (theirs, _) = claim(&w).await.unwrap();
    let (second, _) = upload(&w, &a, 3).await.unwrap();
    let (next, _) = claim(&w).await.unwrap();
    for other_lease in [&theirs, &next] {
        let mut tx = db::as_lease(&w.worker, other_lease).await.unwrap();
        let pictures: Vec<(Uuid,)> = sqlx::query_as("SELECT id FROM picture").fetch_all(&mut *tx).await.unwrap();
        assert!(pictures.is_empty());
    }

    cite_picture(&w, &a, file, Some(picture)).await.unwrap();
    // Ready, and citable without the picture: so it is the picture that is refused.
    make_ready(&w, &b, other, &theirs).await;
    cite_picture(&w, &b, other, None).await.unwrap();
    assert!(cite_picture(&w, &b, other, Some(picture)).await.is_err(), "another person's picture");
    make_ready(&w, &a, second, &next).await;
    cite_picture(&w, &a, second, None).await.unwrap();
    assert!(cite_picture(&w, &a, second, Some(picture)).await.is_err(), "another file's picture");

    // However it goes, its stored bytes are queued for removal, and the citation forgets it.
    call(&w, &a, "SELECT delete_source($1)", file).await.unwrap();
    let queued = format!("SELECT count(*) FROM file_cleanup WHERE source_id = '{picture}'");
    assert_eq!(count(&w, &queued).await, 1);
    assert_eq!(count(&w, "SELECT count(*) FROM citation WHERE picture_id IS NOT NULL").await, 0);
}
