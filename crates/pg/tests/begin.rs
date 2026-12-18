use yn_contracts::Error;
use yn_contracts::secret::{LeaseToken, SessionToken};
use yn_pg::testing::{Role, TestDb};

#[tokio::test]
async fn credentials_scope_the_transaction() {
    let db = TestDb::new().await;
    let (a, b) = (db.user().await, db.user().await);
    let mine = db.notebook(&a).await;
    let source = db.source(&a, mine, "queued").await;
    db.notebook(&b).await;

    let api = db.pool(Role::Api).await;
    let mut tx = yn_pg::begin_session(&api, &a.session).await.unwrap();
    let seen: Vec<uuid::Uuid> = sqlx::query_scalar("SELECT id FROM notebook")
        .fetch_all(&mut *tx)
        .await
        .unwrap();
    assert_eq!(seen, vec![mine.0]);
    tx.commit().await.unwrap();

    for bad in ["", "forged"] {
        assert_eq!(
            yn_pg::begin_session(&api, &SessionToken::new(bad)).await.err(),
            Some(Error::Unauthenticated)
        );
    }

    db.ingest_job(&a, mine, source, None).await;
    let lease = db.claim().await;
    let worker = db.pool(Role::Worker).await;
    yn_pg::begin_fenced(&worker, &lease)
        .await
        .unwrap()
        .commit()
        .await
        .unwrap();
    assert_eq!(
        yn_pg::begin_lease(&worker, &LeaseToken::new("forged")).await.err(),
        Some(Error::LeaseLost)
    );
}
