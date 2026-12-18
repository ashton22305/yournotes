//! DESIGN 17: racing claims. Plus the retry rules: failures count toward a limit, waiting for an
//! offline dependency never does, shutdown counts nothing.

mod common;

use common::*;
use yn_contracts::Error;
use yn_contracts::secret::LeaseToken;
use yn_pg::testing::{Role, TestDb, TestUser};

async fn queued(
    db: &TestDb,
    user: &TestUser,
    n: usize,
) -> Vec<(yn_contracts::ids::SourceId, yn_contracts::ids::JobId)> {
    let notebook = db.notebook(user).await;
    let mut out = vec![];
    for _ in 0..n {
        let s = db.source(user, notebook, "queued").await;
        out.push((s, db.ingest_job(user, notebook, s, None).await));
    }
    out
}

async fn release(db: &TestDb, lease: &LeaseToken, why: &str) {
    let worker = db.pool(Role::Worker).await;
    let mut tx = yn_pg::begin_lease(&worker, lease).await.unwrap();
    sqlx::query("SELECT release_job($1)")
        .bind(why)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

async fn make_due(db: &TestDb) {
    sqlx::query("UPDATE job SET run_after = now() WHERE state = 'queued'")
        .execute(&db.admin)
        .await
        .unwrap();
}

#[tokio::test]
async fn at_most_two_running_per_user_and_fair_between_users() {
    let db = TestDb::new().await;
    let (a, b) = (db.user().await, db.user().await);
    let a_jobs = queued(&db, &a, 3).await;
    let b_jobs = queued(&db, &b, 1).await;
    for _ in 0..3 {
        db.claim().await;
    }
    assert!(db.try_claim().await.is_none(), "A's third job waits");
    assert_eq!(
        db.job_state(b_jobs[0].1).await.0,
        "running",
        "B is not starved by A's backlog"
    );
    assert_eq!(db.job_state(a_jobs[2].1).await.0, "queued");
}

#[tokio::test]
async fn concurrent_claims_respect_the_limit() {
    let db = TestDb::new().await;
    let a = db.user().await;
    queued(&db, &a, 6).await;
    let worker = db.pool_of(Role::Worker, 8).await;
    let claims: Vec<_> = (0..8)
        .map(|_| {
            let pool = worker.clone();
            tokio::spawn(async move {
                sqlx::query_scalar::<_, String>("SELECT lease FROM claim_job()")
                    .fetch_optional(&pool)
                    .await
                    .unwrap()
            })
        })
        .collect();
    let mut granted = 0;
    for claim in claims {
        granted += claim.await.unwrap().is_some() as usize;
    }
    let running: i64 = sqlx::query_scalar("SELECT count(*) FROM job WHERE state = 'running'")
        .fetch_one(&db.admin)
        .await
        .unwrap();
    assert_eq!((granted, running), (2, 2));
}

#[tokio::test]
async fn waiting_backs_off_and_never_fails() {
    let db = TestDb::new().await;
    let a = db.user().await;
    let jobs = queued(&db, &a, 1).await;
    for round in 0..8 {
        let lease = db.claim().await;
        release(&db, &lease, "waiting").await;
        assert!(db.try_claim().await.is_none(), "backing off after round {round}");
        make_due(&db).await;
    }
    assert_eq!(db.job_state(jobs[0].1).await, ("queued".into(), 0, 8));
    let delay: f64 = sqlx::query_scalar::<_, f64>(
        "SELECT extract(epoch FROM job_backoff(w))::float8 FROM (VALUES (0), (1), (6), (100)) v(w)",
    )
    .fetch_all(&db.admin)
    .await
    .unwrap()
    .into_iter()
    .sum();
    assert_eq!(delay, 5.0 + 10.0 + 300.0 + 300.0, "mirrors limits::backoff");
}

#[tokio::test]
async fn failures_count_to_five_then_fail_the_source() {
    let db = TestDb::new().await;
    let a = db.user().await;
    let jobs = queued(&db, &a, 1).await;
    let (source, job) = jobs[0];
    for n in 1..=4 {
        let lease = db.claim().await;
        release(&db, &lease, "failed").await;
        assert_eq!(db.job_state(job).await, ("queued".into(), n, 0));
        make_due(&db).await;
    }
    let lease = db.claim().await;
    release(&db, &lease, "failed").await;
    assert_eq!(db.job_state(job).await, ("failed".into(), 5, 0));
    let (status, error) = db.status(source).await;
    assert_eq!(status, "failed");
    assert_eq!(
        error.as_deref(),
        Some("This file couldn't be processed. Try uploading it again.")
    );
    assert!(db.try_claim().await.is_none());
}

#[tokio::test]
async fn a_stopped_worker_counts_as_a_failure() {
    let db = TestDb::new().await;
    let a = db.user().await;
    let jobs = queued(&db, &a, 1).await;
    let (source, job) = jobs[0];
    db.claim().await;
    for n in 1..=4 {
        db.expire_leases().await;
        db.claim().await;
        assert_eq!(db.job_state(job).await, ("running".into(), n, 0));
    }
    db.expire_leases().await;
    assert!(db.try_claim().await.is_none());
    assert_eq!(db.job_state(job).await, ("failed".into(), 5, 0));
    assert_eq!(db.status(source).await.0, "failed");
}

#[tokio::test]
async fn shutdown_releases_for_immediate_claim_counting_nothing() {
    let db = TestDb::new().await;
    let a = db.user().await;
    let jobs = queued(&db, &a, 1).await;
    for _ in 0..10 {
        let lease = db.claim().await;
        release(&db, &lease, "shutdown").await;
    }
    assert_eq!(db.job_state(jobs[0].1).await, ("queued".into(), 0, 0));
}

#[tokio::test]
async fn renew_extends_only_a_live_lease() {
    let db = TestDb::new().await;
    let a = db.user().await;
    queued(&db, &a, 1).await;
    let lease = db.claim().await;
    let worker = db.pool(Role::Worker).await;
    assert!(run(&worker, "", lease.expose(), "SELECT renew_lease()").await.is_ok());
    db.expire_leases().await;
    assert_eq!(yn_pg::begin_lease(&worker, &lease).await.err(), Some(Error::LeaseLost));
    assert_eq!(
        run(&worker, "", lease.expose(), "SELECT renew_lease()").await,
        Err("YN001".into())
    );
}

#[tokio::test]
async fn disabled_accounts_are_not_claimed() {
    let db = TestDb::new().await;
    let a = db.user().await;
    queued(&db, &a, 2).await;
    let lease = db.claim().await;
    sqlx::query("UPDATE account SET disabled = true WHERE id = $1")
        .bind(a.id.0)
        .execute(&db.admin)
        .await
        .unwrap();
    assert!(db.try_claim().await.is_none());
    let worker = db.pool(Role::Worker).await;
    assert_eq!(yn_pg::begin_lease(&worker, &lease).await.err(), Some(Error::LeaseLost));
}

#[tokio::test]
async fn the_claim_path_is_indexed() {
    let db = TestDb::new().await;
    let mut conn = db.admin.acquire().await.unwrap();
    sqlx::query("SET enable_seqscan = off")
        .execute(&mut *conn)
        .await
        .unwrap();
    for filter in [
        "state = 'queued' AND run_after <= now()",
        "state = 'running' AND lease_until <= now()",
    ] {
        let plan: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "EXPLAIN SELECT id FROM job WHERE {filter}"
        )))
        .fetch_all(&mut *conn)
        .await
        .unwrap();
        let plan = plan.join("\n");
        assert!(plan.contains("Index") && !plan.contains("Seq Scan"), "{filter}: {plan}");
    }
}

#[tokio::test]
async fn the_schema_mirrors_the_limits() {
    use yn_contracts::limits;
    let db = TestDb::new().await;
    for waits in 0..20u32 {
        let secs: f64 = sqlx::query_scalar("SELECT extract(epoch FROM job_backoff($1))::float8")
            .bind(waits as i32)
            .fetch_one(&db.admin)
            .await
            .unwrap();
        assert_eq!(secs, limits::backoff(waits).as_secs_f64(), "backoff({waits})");
    }
    let a = db.user().await;
    let quota: i64 = sqlx::query_scalar("SELECT quota_bytes FROM account WHERE id = $1")
        .bind(a.id.0)
        .fetch_one(&db.admin)
        .await
        .unwrap();
    assert_eq!(quota as u64, limits::DEFAULT_QUOTA_BYTES);
    let source =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../migrations/0001_tables.sql")).unwrap();
    let blob = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../migrations/0002_isolation.sql"
    ))
    .unwrap();
    let queue =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../migrations/0004_queue.sql")).unwrap();
    assert!(source.contains(&format!("BETWEEN 0 AND {}", limits::MAX_FILE_BYTES)));
    assert!(source.contains(&format!("BETWEEN 1 AND {}", limits::BLOB_PART_BYTES)));
    assert!(blob.contains(&format!("<= {}", limits::MAX_FILE_BYTES)));
    assert!(queue.contains(&format!(">= {}", limits::UPLOADS_PER_USER)));
    assert!(queue.contains(&format!("failures + 1 >= {}", limits::MAX_JOB_FAILURES)));
    assert!(queue.contains(&format!("interval '{} s'", limits::LEASE_TTL.as_secs())));
    assert!(queue.contains(&format!(
        "interval '{} hour'",
        limits::UPLOAD_ABANDONED_AFTER.as_secs() / 3600
    )));
    assert!(queue.contains(&format!(">= {}", limits::JOBS_PER_USER)));
}
