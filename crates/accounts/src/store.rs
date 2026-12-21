//! What the auth and admin services ask of Postgres: the queries, and the reading of their rows.

use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;
use yn_core::db::{self, Tx};
use yn_core::error::Result;

/// The signed-in account a session belongs to.
pub struct Me {
    pub id: Uuid,
    pub email: String,
    pub is_admin: bool,
}

pub trait AuthStore: Send + Sync {
    /// Makes or updates the local record of an identity. Returns its id, and whether it is
    /// disabled or deleted.
    fn upsert_account(&self, oid: &str, email: &str) -> impl Future<Output = Result<(Uuid, bool)>> + Send;

    fn insert_session(
        &self,
        token_hash: Vec<u8>,
        account: Uuid,
        is_admin: bool,
        seconds: u64,
    ) -> impl Future<Output = Result<()>> + Send;

    /// The account of this session, if the database holds it to be live.
    fn me(&self, token: &str) -> impl Future<Output = Result<Option<Me>>> + Send;

    fn delete_session(&self, token_hash: Vec<u8>) -> impl Future<Output = Result<()>> + Send;
}

/// The first sign-in creates the local record. A disabled or deleted account gets no session at all.
const UPSERT_ACCOUNT: &str = "INSERT INTO account (entra_oid, email) VALUES ($1, $2)
    ON CONFLICT (entra_oid) DO UPDATE SET email = excluded.email
    RETURNING id, blocked_at IS NOT NULL OR deleted_at IS NOT NULL";

const INSERT_SESSION: &str = "INSERT INTO session (token_hash, account_id, is_admin, expires_at)
    VALUES ($1, $2, $3, now() + make_interval(secs => $4))";

impl AuthStore for PgPool {
    async fn upsert_account(&self, oid: &str, email: &str) -> Result<(Uuid, bool)> {
        Ok(sqlx::query_as(UPSERT_ACCOUNT).bind(oid).bind(email).fetch_one(self).await?)
    }

    async fn insert_session(&self, token_hash: Vec<u8>, account: Uuid, is_admin: bool, seconds: u64) -> Result<()> {
        let query = sqlx::query(INSERT_SESSION).bind(token_hash).bind(account).bind(is_admin).bind(seconds as f64);
        query.execute(self).await?;
        Ok(())
    }

    async fn me(&self, token: &str) -> Result<Option<Me>> {
        let mut tx = db::as_session(self, token).await?;
        let found: Option<(Uuid, String, bool)> = sqlx::query_as(
            "SELECT a.id, a.email, s.is_admin
             FROM live_session() s JOIN account a ON a.id = s.account_id",
        )
        .fetch_optional(&mut *tx)
        .await?;
        Ok(found.map(|(id, email, is_admin)| Me { id, email, is_admin }))
    }

    async fn delete_session(&self, token_hash: Vec<u8>) -> Result<()> {
        sqlx::query("DELETE FROM session WHERE token_hash = $1").bind(token_hash).execute(self).await?;
        Ok(())
    }
}

/// One account as the admin dashboard shows it.
#[derive(Clone, Serialize, sqlx::FromRow)]
pub struct Account {
    pub id: Uuid,
    pub email: String,
    pub status: String,
    pub storage_used: i64,
    pub storage_limit: i64,
}

pub trait AdminStore: Send + Sync {
    type Tx: AdminTx;

    /// Opens a transaction that states this session.
    fn begin(&self, token: &str) -> impl Future<Output = Result<Self::Tx>> + Send;
}

/// The admin service's open transaction. Dropped without `commit`, it changes nothing.
pub trait AdminTx: Send {
    /// The account of the session, and whether it is an admin's and signed in recently.
    fn caller(&mut self) -> impl Future<Output = Result<(Option<Uuid>, bool)>> + Send;

    /// Every account that is not deleted.
    fn accounts(&mut self) -> impl Future<Output = Result<Vec<Account>>> + Send;

    /// One account that is not deleted.
    fn account(&mut self, id: Uuid) -> impl Future<Output = Result<Account>> + Send;

    /// The identity provider's id of an account that is not deleted.
    fn object_id(&mut self, id: Uuid) -> impl Future<Output = Result<Option<String>>> + Send;

    fn add_account(&mut self, oid: &str, email: &str) -> impl Future<Output = Result<Uuid>> + Send;

    fn set_quota(&mut self, id: Uuid, bytes: i64) -> impl Future<Output = Result<()>> + Send;

    fn set_enabled(&mut self, id: Uuid, enabled: bool) -> impl Future<Output = Result<()>> + Send;

    fn mark_deleted(&mut self, id: Uuid) -> impl Future<Output = Result<()>> + Send;

    fn audit(&mut self, admin: Uuid, action: &str, target: Uuid) -> impl Future<Output = Result<()>> + Send;

    fn commit(self) -> impl Future<Output = Result<()>> + Send;
}

impl AdminStore for PgPool {
    type Tx = Tx;

    async fn begin(&self, token: &str) -> Result<Tx> {
        db::as_session(self, token).await
    }
}

const ROWS: &str = "SELECT a.id, a.email,
    CASE WHEN a.blocked_at IS NULL THEN 'active' ELSE 'disabled' END AS status,
    coalesce(u.bytes, 0) AS storage_used,
    coalesce(a.quota_bytes, s.default_quota_bytes) AS storage_limit
  FROM account a CROSS JOIN settings s LEFT JOIN storage_used() u ON u.account_id = a.id
  WHERE a.deleted_at IS NULL AND ($1::uuid IS NULL OR a.id = $1) ORDER BY a.email";

const SET_BLOCKED: &str = "UPDATE account SET blocked_at = CASE WHEN $2 THEN NULL ELSE now() END WHERE id = $1";

impl AdminTx for Tx {
    async fn caller(&mut self) -> Result<(Option<Uuid>, bool)> {
        Ok(sqlx::query_as("SELECT current_account(), is_recent_admin()").fetch_one(&mut **self).await?)
    }

    async fn accounts(&mut self) -> Result<Vec<Account>> {
        Ok(sqlx::query_as(ROWS).bind(None::<Uuid>).fetch_all(&mut **self).await?)
    }

    async fn account(&mut self, id: Uuid) -> Result<Account> {
        Ok(sqlx::query_as(ROWS).bind(Some(id)).fetch_one(&mut **self).await?)
    }

    async fn object_id(&mut self, id: Uuid) -> Result<Option<String>> {
        let find = "SELECT entra_oid FROM account WHERE id = $1 AND deleted_at IS NULL";
        let found: Option<(String,)> = sqlx::query_as(find).bind(id).fetch_optional(&mut **self).await?;
        Ok(found.map(|(oid,)| oid))
    }

    async fn add_account(&mut self, oid: &str, email: &str) -> Result<Uuid> {
        let insert = "INSERT INTO account (entra_oid, email) VALUES ($1, $2) RETURNING id";
        let (id,): (Uuid,) = sqlx::query_as(insert).bind(oid).bind(email).fetch_one(&mut **self).await?;
        Ok(id)
    }

    async fn set_quota(&mut self, id: Uuid, bytes: i64) -> Result<()> {
        let update = "UPDATE account SET quota_bytes = $2 WHERE id = $1";
        sqlx::query(update).bind(id).bind(bytes).execute(&mut **self).await?;
        Ok(())
    }

    async fn set_enabled(&mut self, id: Uuid, enabled: bool) -> Result<()> {
        sqlx::query(SET_BLOCKED).bind(id).bind(enabled).execute(&mut **self).await?;
        Ok(())
    }

    async fn mark_deleted(&mut self, id: Uuid) -> Result<()> {
        sqlx::query("UPDATE account SET deleted_at = now() WHERE id = $1").bind(id).execute(&mut **self).await?;
        Ok(())
    }

    async fn audit(&mut self, admin: Uuid, action: &str, target: Uuid) -> Result<()> {
        sqlx::query("INSERT INTO audit (admin_id, action, target_id) VALUES ($1, $2, $3)")
            .bind(admin)
            .bind(action)
            .bind(target)
            .execute(&mut **self)
            .await?;
        Ok(())
    }

    async fn commit(self) -> Result<()> {
        Ok(sqlx::Transaction::commit(self).await?)
    }
}
