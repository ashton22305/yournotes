//! DESIGN 17: a lease against another source, notebook or endpoint; stale-worker writes.
//! The database fences every worker write; nothing relies on the worker remembering to.

mod common;

use common::*;
use std::time::Duration;
use yn_contracts::Error;
use yn_pg::testing::{Role, TestDb};

#[tokio::test]
async fn a_lease_reaches_only_its_own_source() {
    let db = TestDb::new().await;
    let a = db.user().await;
    let n1 = db.notebook(&a).await;
    let n2 = db.notebook(&a).await;
    let mine = db.source(&a, n1, "queued").await;
    let sibling = db.source(&a, n1, "ready").await;
    let elsewhere = db.source(&a, n2, "ready").await;
    db.chunk(&a, n1, mine, 0, "leased").await;
    db.chunk(&a, n1, sibling, 0, "same notebook").await;
    db.chunk(&a, n2, elsewhere, 0, "other notebook").await;
    db.conversation(&a, n1, None).await;
    let pinned = db.endpoint(&a).await;
    db.endpoint(&a).await;
    let job = db.ingest_job(&a, n1, mine, Some(pinned)).await;
    let lease = db.claim().await;
    let l = lease.expose();
    let worker = db.pool(Role::Worker).await;

    assert_eq!(
        rows(&worker, "", l, "SELECT body FROM chunk").await,
        Ok(vec!["leased".into()])
    );
    assert_eq!(
        rows(&worker, "", l, "SELECT id FROM source").await,
        Ok(vec![mine.0.to_string()])
    );
    assert_eq!(
        rows(&worker, "", l, "SELECT DISTINCT source_id FROM source_blob").await,
        Ok(vec![mine.0.to_string()])
    );
    assert_eq!(
        rows(&worker, "", l, "SELECT id FROM job").await,
        Ok(vec![job.0.to_string()])
    );

    // Writes to the sibling find nothing or are refused.
    let (u, nb, sib) = (q(a.id.0), q(n1.0), q(sibling.0));
    assert_eq!(
        run(&worker, "", l, &format!("DELETE FROM chunk WHERE source_id = {sib}")).await,
        Ok(0)
    );
    assert_eq!(
        run(&worker, "", l, &format!("UPDATE source SET pages = 9 WHERE id = {sib}")).await,
        Ok(0)
    );
    assert_eq!(
        run(&worker, "", l, &format!("INSERT INTO chunk (user_id, notebook_id, source_id, seq, locator, body) VALUES ({u}, {nb}, {sib}, 5, '{{}}', 'x')")).await,
        Err("42501".into())
    );

    // Through the gateway, the lease reaches the pinned endpoint and the user's grants only.
    sqlx::query("INSERT INTO private_endpoint_grant VALUES ($1, 'host.docker.internal', 11434)")
        .bind(a.id.0)
        .execute(&db.admin)
        .await
        .unwrap();
    let gateway = db.pool(Role::Gateway).await;
    assert_eq!(
        rows(&gateway, "", l, "SELECT id FROM endpoint").await,
        Ok(vec![pinned.0.to_string()])
    );
    assert_eq!(
        rows(&gateway, "", l, "SELECT host FROM private_endpoint_grant").await,
        Ok(vec!["host.docker.internal".into()])
    );
    // The api never accepts a lease.
    let api = db.pool(Role::Api).await;
    assert_eq!(rows(&api, "", l, "SELECT id FROM source").await, Ok(vec![]));
}

#[tokio::test]
async fn ingest_moves_the_source_through_its_states() {
    let db = TestDb::new().await;
    let a = db.user().await;
    let n = db.notebook(&a).await;
    let s = db.source(&a, n, "queued").await;
    let job = db.ingest_job(&a, n, s, None).await;
    let lease = db.claim().await;
    let worker = db.pool(Role::Worker).await;

    let mut tx = yn_pg::begin_lease(&worker, &lease).await.unwrap();
    sqlx::query("SELECT ingest_start()").execute(&mut *tx).await.unwrap();
    sqlx::query(
        "INSERT INTO segment (user_id, notebook_id, source_id, seq, locator, method, producer, body)
         VALUES ($1, $2, $3, 0, '{\"page\":1}', 'text', 'test', 'Cells')",
    )
    .bind(a.id.0)
    .bind(n.0)
    .bind(s.0)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query("INSERT INTO chunk (user_id, notebook_id, source_id, seq, locator, body) VALUES ($1, $2, $3, 0, '{\"page\":1}', 'Cells')")
        .bind(a.id.0)
        .bind(n.0)
        .bind(s.0)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("UPDATE source SET pages = 1, flagged_pages = 0")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(db.status(s).await.0, "processing");

    // Not every chunk embedded yet.
    let mut tx = yn_pg::begin_lease(&worker, &lease).await.unwrap();
    let err = sqlx::query("SELECT ingest_publish()")
        .execute(&mut *tx)
        .await
        .unwrap_err();
    assert_eq!(yn_pg::lease_db_error(err), Error::Conflict(yn_pg::NOT_INGESTED.into()));
    drop(tx);

    let mut tx = yn_pg::begin_lease(&worker, &lease).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE chunk SET embedding = {VECTOR}, embedding_model = 'test'"
    )))
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query("SELECT ingest_publish()").execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(db.status(s).await, ("ready".into(), None));
    assert_eq!(db.job_state(job).await.0, "done");
    // Finished: the lease is dead.
    assert_eq!(yn_pg::begin_lease(&worker, &lease).await.err(), Some(Error::LeaseLost));
}

#[tokio::test]
async fn ingest_fail_fails_both_with_the_students_words() {
    let db = TestDb::new().await;
    let a = db.user().await;
    let n = db.notebook(&a).await;
    let s = db.source(&a, n, "queued").await;
    let job = db.ingest_job(&a, n, s, None).await;
    let lease = db.claim().await;
    let worker = db.pool(Role::Worker).await;
    let mut tx = yn_pg::begin_lease(&worker, &lease).await.unwrap();
    sqlx::query("SELECT ingest_fail('This PDF is password protected.')")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        db.status(s).await,
        ("failed".into(), Some("This PDF is password protected.".into()))
    );
    assert_eq!(db.job_state(job).await.0, "failed");
}

#[tokio::test]
async fn a_stale_worker_cannot_write() {
    let db = TestDb::new().await;
    let a = db.user().await;
    let n = db.notebook(&a).await;
    let s = db.source(&a, n, "queued").await;
    db.ingest_job(&a, n, s, None).await;
    let old = db.claim().await;
    let worker = db.pool(Role::Worker).await;
    let insert = format!(
        "INSERT INTO chunk (user_id, notebook_id, source_id, seq, locator, body) VALUES ({}, {}, {}, 0, '{{}}', 'x')",
        q(a.id.0),
        q(n.0),
        q(s.0)
    );

    // Began while live, then the job was cancelled: the next write is refused.
    let mut tx = yn_pg::begin_lease(&worker, &old).await.unwrap();
    let api = db.pool(Role::Api).await;
    let job: uuid::Uuid = sqlx::query_scalar("SELECT id FROM job")
        .fetch_one(&db.admin)
        .await
        .unwrap();
    let mut cancel = yn_pg::begin_session(&api, &a.session).await.unwrap();
    sqlx::query("SELECT cancel_job($1)")
        .bind(job)
        .execute(&mut *cancel)
        .await
        .unwrap();
    cancel.commit().await.unwrap();
    let err = sqlx::query(sqlx::AssertSqlSafe(insert.clone()))
        .execute(&mut *tx)
        .await
        .unwrap_err();
    assert_eq!(yn_pg::lease_db_error(err), Error::LeaseLost);
    assert_eq!(db.status(s).await, ("failed".into(), Some("Cancelled.".into())));

    // Expired and reclaimed: the old token reaches nothing.
    let s2 = db.source(&a, n, "queued").await;
    db.ingest_job(&a, n, s2, None).await;
    let first = db.claim().await;
    db.expire_leases().await;
    let _second = db.claim().await;
    assert_eq!(yn_pg::begin_lease(&worker, &first).await.err(), Some(Error::LeaseLost));
    assert_eq!(
        run(
            &worker,
            "",
            first.expose(),
            &insert.replace(&s.0.to_string(), &s2.0.to_string())
        )
        .await,
        Err("YN001".into())
    );
}

#[tokio::test]
async fn a_live_writer_holds_off_cancel_and_reclaim() {
    let db = TestDb::new().await;
    let a = db.user().await;
    let n = db.notebook(&a).await;
    let s = db.source(&a, n, "queued").await;
    let job = db.ingest_job(&a, n, s, None).await;
    let lease = db.claim().await;
    let worker = db.pool(Role::Worker).await;
    sqlx::query("UPDATE job SET lease_until = now() + interval '1 second'")
        .execute(&db.admin)
        .await
        .unwrap();

    let mut tx = yn_pg::begin_lease(&worker, &lease).await.unwrap();
    sqlx::query("UPDATE source SET pages = 3")
        .execute(&mut *tx)
        .await
        .unwrap();

    // Expired while writing: not reclaimable while the writer holds the job.
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert!(db.try_claim().await.is_none());

    let api = db.pool(Role::Api).await;
    let session = a.session.clone();
    let cancel = tokio::spawn(async move {
        let mut tx = yn_pg::begin_session(&api, &session).await.unwrap();
        sqlx::query("SELECT cancel_job($1)")
            .bind(job.0)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!cancel.is_finished(), "cancel must wait for the writer");
    tx.commit().await.unwrap();
    cancel.await.unwrap();
    assert_eq!(db.job_state(job).await.0, "cancelled");
}

#[tokio::test]
async fn a_deleted_source_ends_its_lease() {
    let db = TestDb::new().await;
    let a = db.user().await;
    let n = db.notebook(&a).await;
    let s = db.source(&a, n, "queued").await;
    db.ingest_job(&a, n, s, None).await;
    let lease = db.claim().await;
    let api = db.pool(Role::Api).await;
    let mut tx = yn_pg::begin_session(&api, &a.session).await.unwrap();
    sqlx::query("SELECT delete_source($1)")
        .bind(s.0)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let worker = db.pool(Role::Worker).await;
    assert_eq!(yn_pg::begin_lease(&worker, &lease).await.err(), Some(Error::LeaseLost));
    assert_eq!(
        run(&worker, "", lease.expose(), "SELECT ingest_start()").await,
        Err("YN001".into())
    );
}
