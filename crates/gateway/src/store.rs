//! What the gateway asks of the database: queries and the reading of rows, no decisions. Every call
//! but `settle_usage` is made in a transaction opened for one caller, and nothing is kept unless it
//! is committed.

use std::future::Future;
use time::OffsetDateTime;
use uuid::Uuid;
use yn_core::caller::Caller;
use yn_core::db::Tx;
use yn_core::error::Result;

#[derive(sqlx::FromRow, Clone)]
pub struct Endpoint {
    pub id: Uuid,
    /// None for the shared model.
    pub account_id: Option<Uuid>,
    pub name: String,
    pub base_url: String,
    pub model: String,
    pub context_tokens: i32,
    pub vision: bool,
    pub reasoning: bool,
    pub key_cipher: Option<Vec<u8>>,
    pub key_version: Option<i32>,
    pub revision: i32,
}

pub trait Store: Send + Sync + 'static {
    type Tx: StoreTx;

    /// A transaction that states this caller's secret, for the database to check.
    fn begin(&self, caller: &Caller) -> impl Future<Output = Result<Self::Tx>> + Send;

    /// Corrects a reservation to what was spent. Under no caller, and in no transaction of theirs.
    fn settle_usage(&self, reservation: Uuid, tokens: i32) -> impl Future<Output = Result<()>> + Send;
}

/// One open transaction. Dropping it undoes what it wrote.
pub trait StoreTx: Send {
    /// The account the caller's secret stands for, if it is live.
    fn current_account(&mut self) -> impl Future<Output = Result<Option<Uuid>>> + Send;

    fn is_recent_admin(&mut self) -> impl Future<Output = Result<bool>> + Send;

    /// Every model the caller may see, oldest first.
    fn endpoints(&mut self) -> impl Future<Output = Result<Vec<Endpoint>>> + Send;

    fn endpoint(&mut self, id: Uuid) -> impl Future<Output = Result<Endpoint>> + Send;

    fn own_endpoint(&mut self, id: Uuid, owner: Uuid) -> impl Future<Output = Result<Option<Endpoint>>> + Send;

    fn shared_endpoint(&mut self) -> impl Future<Output = Result<Option<Endpoint>>> + Send;

    /// The model a choice names: the shared one for `shared`, otherwise the one with this id.
    fn chosen_endpoint(
        &mut self,
        choice: &str,
        id: Option<Uuid>,
    ) -> impl Future<Output = Result<Option<Endpoint>>> + Send;

    /// The model the leased job was queued with.
    fn pinned_endpoint(&mut self) -> impl Future<Output = Result<Option<Endpoint>>> + Send;

    fn own_endpoint_count(&mut self, owner: Uuid) -> impl Future<Output = Result<i64>> + Send;

    /// An account's `model_choice` and the own model chosen, if any.
    fn model_choice(&mut self, account: Uuid) -> impl Future<Output = Result<(String, Option<Uuid>)>> + Send;

    fn set_model_choice(
        &mut self,
        account: Uuid,
        choice: &str,
        endpoint: Option<Uuid>,
    ) -> impl Future<Output = Result<()>> + Send;

    /// Whether the operator allowed this private address, for this owner (None: the shared model).
    fn has_private_grant(
        &mut self,
        owner: Option<Uuid>,
        host: &str,
        port: i32,
    ) -> impl Future<Output = Result<bool>> + Send;

    /// Writes a new model. Gives how many rows were written.
    fn insert_endpoint(&mut self, row: &Endpoint) -> impl Future<Output = Result<u64>> + Send;

    /// Changes a model that is still at `row.revision`. Gives how many rows were changed.
    fn update_endpoint(&mut self, row: &Endpoint) -> impl Future<Output = Result<u64>> + Send;

    /// Removes an own model. Gives how many rows were removed.
    fn delete_endpoint(&mut self, id: Uuid, owner: Uuid) -> impl Future<Output = Result<u64>> + Send;

    /// When the shared model's limits free up, if one has been reached.
    fn usage_free_at(
        &mut self,
        per_5h: i64,
        per_day: i64,
    ) -> impl Future<Output = Result<Option<OffsetDateTime>>> + Send;

    /// Records `tokens` against the limits, unless one is reached: the record's id, or when to
    /// try again.
    fn reserve_usage(
        &mut self,
        tokens: i32,
        per_5h: i64,
        per_day: i64,
    ) -> impl Future<Output = Result<(Option<Uuid>, Option<OffsetDateTime>)>> + Send;

    fn commit(self) -> impl Future<Output = Result<()>> + Send;
}

#[derive(Clone)]
pub struct PgStore(pub sqlx::PgPool);

const COLUMNS: &str =
    "id, account_id, name, base_url, model, context_tokens, vision, reasoning, key_cipher, key_version, revision";

const UPDATE_ENDPOINT: &str =
    "UPDATE endpoint SET name = $3, base_url = $4, model = $5, context_tokens = $6, vision = $7,
    reasoning = $11, key_cipher = $8, key_version = $9, revision = revision + 1
    WHERE id = $1 AND account_id IS NOT DISTINCT FROM $2 AND revision = $10";
const INSERT_ENDPOINT: &str = "INSERT INTO endpoint (id, account_id, name, base_url, model, context_tokens, vision,
    reasoning, key_cipher, key_version) SELECT $1, $2, $3, $4, $5, $6, $7, $11, $8, $9 WHERE $10 IS NOT NULL";

fn select(rest: &str) -> sqlx::AssertSqlSafe<String> {
    sqlx::AssertSqlSafe(format!("SELECT {COLUMNS} FROM endpoint {rest}"))
}

impl Store for PgStore {
    type Tx = Tx;

    async fn begin(&self, caller: &Caller) -> Result<Tx> {
        caller.begin(&self.0).await
    }

    async fn settle_usage(&self, reservation: Uuid, tokens: i32) -> Result<()> {
        sqlx::query("SELECT settle_usage($1, $2)").bind(reservation).bind(tokens).execute(&self.0).await?;
        Ok(())
    }
}

/// Both writes of a model take the same values in the same places.
async fn write(tx: &mut Tx, sql: &'static str, row: &Endpoint) -> Result<u64> {
    let query = sqlx::query(sql).bind(row.id).bind(row.account_id).bind(&row.name).bind(&row.base_url);
    let query = query.bind(&row.model).bind(row.context_tokens).bind(row.vision).bind(&row.key_cipher);
    let query = query.bind(row.key_version).bind(row.revision).bind(row.reasoning);
    Ok(query.execute(&mut **tx).await?.rows_affected())
}

impl StoreTx for Tx {
    async fn current_account(&mut self) -> Result<Option<Uuid>> {
        let (id,): (Option<Uuid>,) = sqlx::query_as("SELECT current_account()").fetch_one(&mut **self).await?;
        Ok(id)
    }

    async fn is_recent_admin(&mut self) -> Result<bool> {
        let (admin,): (bool,) = sqlx::query_as("SELECT is_recent_admin()").fetch_one(&mut **self).await?;
        Ok(admin)
    }

    async fn endpoints(&mut self) -> Result<Vec<Endpoint>> {
        Ok(sqlx::query_as(select("ORDER BY created_at")).fetch_all(&mut **self).await?)
    }

    async fn endpoint(&mut self, id: Uuid) -> Result<Endpoint> {
        Ok(sqlx::query_as(select("WHERE id = $1")).bind(id).fetch_one(&mut **self).await?)
    }

    async fn own_endpoint(&mut self, id: Uuid, owner: Uuid) -> Result<Option<Endpoint>> {
        let query = sqlx::query_as(select("WHERE id = $1 AND account_id = $2")).bind(id).bind(owner);
        Ok(query.fetch_optional(&mut **self).await?)
    }

    async fn shared_endpoint(&mut self) -> Result<Option<Endpoint>> {
        Ok(sqlx::query_as(select("WHERE account_id IS NULL")).fetch_optional(&mut **self).await?)
    }

    async fn chosen_endpoint(&mut self, choice: &str, id: Option<Uuid>) -> Result<Option<Endpoint>> {
        let sql = select("WHERE CASE WHEN $1 = 'shared' THEN account_id IS NULL ELSE id = $2 END");
        Ok(sqlx::query_as(sql).bind(choice).bind(id).fetch_optional(&mut **self).await?)
    }

    async fn pinned_endpoint(&mut self) -> Result<Option<Endpoint>> {
        Ok(sqlx::query_as(select("WHERE id = (live_lease()).endpoint_id")).fetch_optional(&mut **self).await?)
    }

    async fn own_endpoint_count(&mut self, owner: Uuid) -> Result<i64> {
        let count = "SELECT count(*) FROM endpoint WHERE account_id = $1";
        let (count,): (i64,) = sqlx::query_as(count).bind(owner).fetch_one(&mut **self).await?;
        Ok(count)
    }

    async fn model_choice(&mut self, account: Uuid) -> Result<(String, Option<Uuid>)> {
        let choice = "SELECT model_choice, chosen_endpoint FROM account WHERE id = $1";
        Ok(sqlx::query_as(choice).bind(account).fetch_one(&mut **self).await?)
    }

    async fn set_model_choice(&mut self, account: Uuid, choice: &str, endpoint: Option<Uuid>) -> Result<()> {
        sqlx::query("UPDATE account SET model_choice = $2, chosen_endpoint = $3 WHERE id = $1")
            .bind(account)
            .bind(choice)
            .bind(endpoint)
            .execute(&mut **self)
            .await?;
        Ok(())
    }

    async fn has_private_grant(&mut self, owner: Option<Uuid>, host: &str, port: i32) -> Result<bool> {
        let (found,): (bool,) = sqlx::query_as(
            "SELECT EXISTS (SELECT 1 FROM private_grant
             WHERE account_id IS NOT DISTINCT FROM $1 AND host = $2 AND port = $3)",
        )
        .bind(owner)
        .bind(host)
        .bind(port)
        .fetch_one(&mut **self)
        .await?;
        Ok(found)
    }

    async fn insert_endpoint(&mut self, row: &Endpoint) -> Result<u64> {
        write(self, INSERT_ENDPOINT, row).await
    }

    async fn update_endpoint(&mut self, row: &Endpoint) -> Result<u64> {
        write(self, UPDATE_ENDPOINT, row).await
    }

    async fn delete_endpoint(&mut self, id: Uuid, owner: Uuid) -> Result<u64> {
        let query = sqlx::query("DELETE FROM endpoint WHERE id = $1 AND account_id = $2").bind(id).bind(owner);
        Ok(query.execute(&mut **self).await?.rows_affected())
    }

    async fn usage_free_at(&mut self, per_5h: i64, per_day: i64) -> Result<Option<OffsetDateTime>> {
        let query = sqlx::query_as("SELECT usage_free_at($1, $2)").bind(per_5h).bind(per_day);
        let (at,): (Option<OffsetDateTime>,) = query.fetch_one(&mut **self).await?;
        Ok(at)
    }

    async fn reserve_usage(
        &mut self,
        tokens: i32,
        per_5h: i64,
        per_day: i64,
    ) -> Result<(Option<Uuid>, Option<OffsetDateTime>)> {
        let query = sqlx::query_as("SELECT id, retry_at FROM reserve_usage($1, $2, $3)");
        Ok(query.bind(tokens).bind(per_5h).bind(per_day).fetch_one(&mut **self).await?)
    }

    async fn commit(self) -> Result<()> {
        Ok(Tx::commit(self).await?)
    }
}
