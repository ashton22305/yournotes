//! Uploads in short transactions: an `uploading` source nothing treats as a file, finalised
//! atomically with the duplicate rule and the quota, and swept when abandoned.

mod common;

use sqlx::PgPool;
use uuid::Uuid;
use yn_contracts::Error;
use yn_contracts::ids::NotebookId;
use yn_pg::testing::{Role, TestDb, TestUser};

async fn start(api: &PgPool, user: &TestUser, notebook: NotebookId) -> Result<Uuid, Error> {
    let mut tx = yn_pg::begin_session(api, &user.session).await?;
    let id = sqlx::query_scalar("SELECT start_upload($1, 'Lecture 5', 'application/pdf')")
        .bind(notebook.0)
        .fetch_one(&mut *tx)
        .await
        .map_err(yn_pg::db_error)?;
    tx.commit().await.map_err(yn_pg::db_error)?;
    Ok(id)
}

async fn append(
    api: &PgPool,
    user: &TestUser,
    notebook: NotebookId,
    source: Uuid,
    seq: i32,
    data: &[u8],
) -> Result<(), Error> {
    let mut tx = yn_pg::begin_session(api, &user.session).await?;
    sqlx::query("INSERT INTO source_blob VALUES ($1, $2, $3, $4, $5)")
        .bind(user.id.0)
        .bind(notebook.0)
        .bind(source)
        .bind(seq)
        .bind(data)
        .execute(&mut *tx)
        .await
        .map_err(yn_pg::db_error)?;
    tx.commit().await.map_err(yn_pg::db_error)
}

async fn finish(api: &PgPool, user: &TestUser, source: Uuid, sha: &[u8; 32]) -> Result<Uuid, Error> {
    let mut tx = yn_pg::begin_session(api, &user.session).await?;
    let job = sqlx::query_scalar("SELECT finish_upload($1, $2)")
        .bind(source)
        .bind(&sha[..])
        .fetch_one(&mut *tx)
        .await
        .map_err(yn_pg::db_error)?;
    tx.commit().await.map_err(yn_pg::db_error)?;
    Ok(job)
}

async fn upload(
    api: &PgPool,
    user: &TestUser,
    notebook: NotebookId,
    data: &[u8],
    sha: &[u8; 32],
) -> Result<Uuid, Error> {
    let source = start(api, user, notebook).await?;
    append(api, user, notebook, source, 0, data).await?;
    let finished = finish(api, user, source, sha).await;
    if finished.is_err() {
        // As SourceStore::create_source does: a refused upload is deleted.
        let mut tx = yn_pg::begin_session(api, &user.session).await?;
        sqlx::query("SELECT delete_source($1)")
            .bind(source)
            .execute(&mut *tx)
            .await
            .map_err(yn_pg::db_error)?;
        tx.commit().await.map_err(yn_pg::db_error)?;
    }
    finished
}

#[tokio::test]
async fn an_upload_becomes_a_queued_source_with_a_job() {
    let db = TestDb::new().await;
    let a = db.user().await;
    let n = db.notebook(&a).await;
    let api = db.pool(Role::Api).await;
    let source = start(&api, &a, n).await.unwrap();
    append(&api, &a, n, source, 0, b"%PDF-").await.unwrap();

    // Nothing treats an upload as a file: a lease cannot reach it, and it has no job.
    let jobs: i64 = sqlx::query_scalar("SELECT count(*) FROM job")
        .fetch_one(&db.admin)
        .await
        .unwrap();
    assert_eq!(jobs, 0);

    append(&api, &a, n, source, 1, b"1.7 rest").await.unwrap();
    let job = finish(&api, &a, source, &[7; 32]).await.unwrap();
    let (status, size, job_source): (String, i64, Uuid) = sqlx::query_as(
        "SELECT s.status, s.size_bytes, j.source_id FROM source s JOIN job j ON j.source_id = s.id WHERE j.id = $1",
    )
    .bind(job)
    .fetch_one(&db.admin)
    .await
    .unwrap();
    assert_eq!((status.as_str(), size, job_source), ("queued", 13, source));

    // Finished: no more parts, no second finish.
    assert_eq!(append(&api, &a, n, source, 2, b"x").await, Err(Error::NotFound));
    assert_eq!(finish(&api, &a, source, &[7; 32]).await, Err(Error::NotFound));
}

#[tokio::test]
async fn upload_limits() {
    let db = TestDb::new().await;
    let a = db.user().await;
    let n = db.notebook(&a).await;
    let api = db.pool(Role::Api).await;

    let empty = start(&api, &a, n).await.unwrap();
    assert_eq!(
        finish(&api, &a, empty, &[1; 32]).await,
        Err(Error::Invalid(yn_pg::EMPTY_FILE.into()))
    );

    let big = start(&api, &a, n).await.unwrap();
    assert_eq!(
        start(&api, &a, n).await,
        Err(Error::Conflict(yn_pg::TOO_MANY_UPLOADS.into())),
        "two unfinished uploads at most"
    );
    sqlx::query("UPDATE source SET size_bytes = 104857600 - 4 WHERE id = $1")
        .bind(big)
        .execute(&db.admin)
        .await
        .unwrap();
    append(&api, &a, n, big, 0, b"1234").await.unwrap();
    assert_eq!(append(&api, &a, n, big, 1, b"5").await, Err(Error::TooLarge));

    // Parts must be contiguous.
    let mut tx = yn_pg::begin_session(&api, &a.session).await.unwrap();
    sqlx::query("SELECT delete_source($1)")
        .bind(empty)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let gappy = start(&api, &a, n).await.unwrap();
    append(&api, &a, n, gappy, 0, b"a").await.unwrap();
    append(&api, &a, n, gappy, 2, b"c").await.unwrap();
    assert!(matches!(
        finish(&api, &a, gappy, &[2; 32]).await,
        Err(Error::Internal(_))
    ));
}

#[tokio::test]
async fn duplicates_are_refused_and_failed_copies_replaced() {
    let db = TestDb::new().await;
    let a = db.user().await;
    let n = db.notebook(&a).await;
    let other = db.notebook(&a).await;
    let api = db.pool(Role::Api).await;

    let first = upload(&api, &a, n, b"same", &[9; 32]).await.unwrap();
    assert_eq!(
        upload(&api, &a, n, b"same", &[9; 32]).await,
        Err(Error::Conflict(yn_pg::DUPLICATE_FILE.into()))
    );
    // Another notebook is fine, and so is another user (no cross-user oracle).
    upload(&api, &a, other, b"same", &[9; 32]).await.unwrap();
    let b = db.user().await;
    let nb = db.notebook(&b).await;
    upload(&api, &b, nb, b"same", &[9; 32]).await.unwrap();

    // Cancelled: the next upload of the same file replaces it.
    let mut tx = yn_pg::begin_session(&api, &a.session).await.unwrap();
    sqlx::query("SELECT cancel_job($1)")
        .bind(first)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    upload(&api, &a, n, b"same", &[9; 32]).await.unwrap();
    let copies: Vec<String> = sqlx::query_scalar("SELECT status FROM source WHERE notebook_id = $1")
        .bind(n.0)
        .fetch_all(&db.admin)
        .await
        .unwrap();
    assert_eq!(copies, vec!["queued".to_string()]);
}

#[tokio::test]
async fn quota_holds_under_concurrent_uploads() {
    let db = TestDb::new().await;
    let a = db.user().await;
    let n = db.notebook(&a).await;
    sqlx::query("UPDATE account SET quota_bytes = 10 WHERE id = $1")
        .bind(a.id.0)
        .execute(&db.admin)
        .await
        .unwrap();
    let api = db.pool_of(Role::Api, 8).await;
    let s1 = start(&api, &a, n).await.unwrap();
    let s2 = start(&api, &a, n).await.unwrap();
    append(&api, &a, n, s1, 0, b"123456").await.unwrap();
    append(&api, &a, n, s2, 0, b"abcdef").await.unwrap();
    let (r1, r2) = tokio::join!(finish(&api, &a, s1, &[1; 32]), finish(&api, &a, s2, &[2; 32]));
    let over = Error::Conflict(yn_pg::OVER_QUOTA.into());
    assert!(
        (r1.is_ok() && r2 == Err(over.clone())) || (r2.is_ok() && r1 == Err(over.clone())),
        "{r1:?} {r2:?}"
    );
    // At quota, a new upload does not even start.
    sqlx::query("UPDATE account SET quota_bytes = 6 WHERE id = $1")
        .bind(a.id.0)
        .execute(&db.admin)
        .await
        .unwrap();
    let mut tx = yn_pg::begin_session(&api, &a.session).await.unwrap();
    let left: Uuid = sqlx::query_scalar("SELECT id FROM source WHERE status = 'uploading'")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    sqlx::query("SELECT delete_source($1)")
        .bind(left)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(start(&api, &a, n).await, Err(over));
}

#[tokio::test]
async fn abandoned_uploads_are_swept() {
    let db = TestDb::new().await;
    let a = db.user().await;
    let n = db.notebook(&a).await;
    let api = db.pool(Role::Api).await;
    let stale = start(&api, &a, n).await.unwrap();
    let fresh = start(&api, &a, n).await.unwrap();
    append(&api, &a, n, stale, 0, b"x").await.unwrap();
    sqlx::query("UPDATE source SET touched_at = now() - interval '61 minutes' WHERE id = $1")
        .bind(stale)
        .execute(&db.admin)
        .await
        .unwrap();
    let worker = db.pool(Role::Worker).await;
    let swept: i64 = sqlx::query_scalar("SELECT sweep_uploads()")
        .fetch_one(&worker)
        .await
        .unwrap();
    assert_eq!(swept, 1);
    let left: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM source")
        .fetch_all(&db.admin)
        .await
        .unwrap();
    assert_eq!(left, vec![fresh]);
    let blobs: i64 = sqlx::query_scalar("SELECT count(*) FROM source_blob")
        .fetch_one(&db.admin)
        .await
        .unwrap();
    assert_eq!(blobs, 0);
}
