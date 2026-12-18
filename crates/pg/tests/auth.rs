//! Account invariants the database keeps whatever the caller: a login racing a password change
//! creates no session, and disabling or changing a password ends every session.

use std::time::Duration;
use yn_pg::testing::{Role, TestDb};

async fn sessions(db: &TestDb, user: uuid::Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM session WHERE user_id = $1")
        .bind(user)
        .fetch_one(&db.admin)
        .await
        .unwrap()
}

/// AuthStore::create_session: lock the account, compare the hash login verified, then insert.
async fn login(tx: &mut sqlx::PgConnection, login: &str, expected: &str) -> bool {
    let (id, hash, disabled): (uuid::Uuid, String, bool) =
        sqlx::query_as("SELECT id, password_hash, disabled FROM account WHERE login = $1 FOR UPDATE")
            .bind(login)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    if hash != expected || disabled {
        return false;
    }
    sqlx::query("INSERT INTO session VALUES (sha256(gen_random_uuid()::text::bytea), $1, now() + interval '1 day')")
        .bind(id)
        .execute(&mut *tx)
        .await
        .unwrap();
    true
}

#[tokio::test]
async fn a_login_racing_a_password_change_creates_no_session() {
    let db = TestDb::new().await;
    let a = db.user().await;
    let name: String = sqlx::query_scalar("SELECT login FROM account WHERE id = $1")
        .bind(a.id.0)
        .fetch_one(&db.admin)
        .await
        .unwrap();
    let auth = db.pool_of(Role::Auth, 4).await;

    for login_first in [true, false] {
        sqlx::query("UPDATE account SET password_hash = 'old' WHERE id = $1")
            .bind(a.id.0)
            .execute(&db.admin)
            .await
            .unwrap();
        let mut signing_in = auth.begin().await.unwrap();
        let mut changing = auth.begin().await.unwrap();
        if login_first {
            assert!(login(&mut signing_in, &name, "old").await);
            let who = name.clone();
            let change = tokio::spawn(async move {
                sqlx::query("UPDATE account SET password_hash = 'new' WHERE login = $1")
                    .bind(who)
                    .execute(&mut *changing)
                    .await
                    .unwrap();
                changing.commit().await.unwrap();
            });
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert!(!change.is_finished(), "the change waits for the login's lock");
            signing_in.commit().await.unwrap();
            change.await.unwrap();
        } else {
            sqlx::query("UPDATE account SET password_hash = 'new' WHERE id = $1")
                .bind(a.id.0)
                .execute(&mut *changing)
                .await
                .unwrap();
            let who = name.clone();
            let sign_in = tokio::spawn(async move {
                let created = login(&mut signing_in, &who, "old").await;
                signing_in.commit().await.unwrap();
                created
            });
            tokio::time::sleep(Duration::from_millis(200)).await;
            changing.commit().await.unwrap();
            assert!(!sign_in.await.unwrap(), "the login sees the new hash");
        }
        assert_eq!(sessions(&db, a.id.0).await, 0, "login_first = {login_first}");
    }
}

#[tokio::test]
async fn disabling_or_changing_the_password_ends_every_session() {
    let db = TestDb::new().await;
    let a = db.user().await;
    db.session(a.id).await;
    assert_eq!(sessions(&db, a.id.0).await, 2);
    let auth = db.pool(Role::Auth).await;
    sqlx::query("UPDATE account SET password_hash = 'changed' WHERE id = $1")
        .bind(a.id.0)
        .execute(&auth)
        .await
        .unwrap();
    assert_eq!(sessions(&db, a.id.0).await, 0);

    db.session(a.id).await;
    sqlx::query("UPDATE account SET disabled = true WHERE id = $1")
        .bind(a.id.0)
        .execute(&db.admin)
        .await
        .unwrap();
    assert_eq!(sessions(&db, a.id.0).await, 0);
}

#[tokio::test]
async fn invites_and_resets_are_consumed_by_auth() {
    let db = TestDb::new().await;
    let a = db.user().await;
    sqlx::query("INSERT INTO invite VALUES (sha256('i'), now() + interval '1 day')")
        .execute(&db.admin)
        .await
        .unwrap();
    sqlx::query("INSERT INTO password_reset VALUES (sha256('r'), $1, now() + interval '1 hour')")
        .bind(a.id.0)
        .execute(&db.admin)
        .await
        .unwrap();
    let auth = db.pool(Role::Auth).await;
    let mut tx = auth.begin().await.unwrap();
    for sql in [
        "UPDATE invite SET used_at = now() WHERE token_hash = sha256('i') AND used_at IS NULL AND expires_at > now()",
        "UPDATE password_reset SET used_at = now() WHERE token_hash = sha256('r') AND used_at IS NULL AND expires_at > now()",
    ] {
        assert_eq!(sqlx::query(sql).execute(&mut *tx).await.unwrap().rows_affected(), 1);
    }
    sqlx::query("INSERT INTO account (login, password_hash) VALUES ('new.student', 'h')")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let locks: i64 = sqlx::query_scalar("SELECT count(*) FROM user_lock")
        .fetch_one(&db.admin)
        .await
        .unwrap();
    assert_eq!(locks, 2, "every account gets its user_lock row");
}
