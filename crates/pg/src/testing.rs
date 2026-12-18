//! A fresh migrated database per test, plus seed rows. Run through `scripts/dev dbtest`.
//! The database is dropped when the [`TestDb`] is.

use crate::{BOOTSTRAP, MIGRATIONS, Tx};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool};
use std::str::FromStr;
use uuid::Uuid;
use yn_contracts::ids::*;
use yn_contracts::secret::{LeaseToken, SessionToken};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Auth,
    Api,
    Worker,
    Gateway,
}

impl Role {
    pub const ALL: [Role; 4] = [Role::Auth, Role::Api, Role::Worker, Role::Gateway];

    pub fn name(self) -> &'static str {
        match self {
            Role::Auth => "auth",
            Role::Api => "api",
            Role::Worker => "worker",
            Role::Gateway => "gateway",
        }
    }
}

pub struct TestDb {
    /// Superuser. For seeding and assertions only, never for the code under test.
    pub admin: PgPool,
    options: PgConnectOptions,
    root: PgConnectOptions,
    name: String,
}

#[derive(Clone, Debug)]
pub struct TestUser {
    pub id: UserId,
    pub session: SessionToken,
}

impl TestDb {
    pub async fn new() -> Self {
        let url = std::env::var("YN_TEST_DATABASE_URL").expect("run with: scripts/dev dbtest test ...");
        let root = PgConnectOptions::from_str(&url).unwrap();
        let server = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(root.clone())
            .await
            .unwrap();
        let name = format!("t_{}", Uuid::new_v4().simple());

        // Roles belong to the server, so parallel tests must create them one at a time.
        let mut setup = server.begin().await.unwrap();
        sqlx::query("SELECT pg_advisory_xact_lock(7201)")
            .execute(&mut *setup)
            .await
            .unwrap();
        sqlx::raw_sql(BOOTSTRAP).execute(&mut *setup).await.unwrap();
        for role in Role::ALL {
            sqlx::query(AssertSqlSafe(format!("ALTER ROLE {} PASSWORD 'test'", role.name())))
                .execute(&mut *setup)
                .await
                .unwrap();
        }
        setup.commit().await.unwrap();
        sqlx::query(AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .execute(&server)
            .await
            .unwrap();
        server.close().await;

        let options = root.clone().database(&name);
        let admin = PgPoolOptions::new()
            .max_connections(3)
            .connect_with(options.clone())
            .await
            .unwrap();
        let mut setup = admin.begin().await.unwrap();
        sqlx::raw_sql(BOOTSTRAP).execute(&mut *setup).await.unwrap();
        setup.commit().await.unwrap();
        MIGRATIONS.run(&admin).await.unwrap();
        Self {
            admin,
            options,
            root,
            name,
        }
    }

    /// The pool to give the code under test.
    pub async fn pool(&self, role: Role) -> PgPool {
        self.pool_of(role, 4).await
    }

    pub async fn pool_of(&self, role: Role, size: u32) -> PgPool {
        PgPoolOptions::new()
            .max_connections(size)
            .connect_with(self.options.clone().username(role.name()).password("test"))
            .await
            .unwrap()
    }

    pub async fn user(&self) -> TestUser {
        let id = UserId::new();
        sqlx::query("INSERT INTO account (id, login, password_hash) VALUES ($1, $2, 'not-a-hash')")
            .bind(id.0)
            .bind(format!("u{}", id.0.simple()))
            .execute(&self.admin)
            .await
            .unwrap();
        TestUser {
            id,
            session: self.session(id).await,
        }
    }

    /// Another live session for the account.
    pub async fn session(&self, user: UserId) -> SessionToken {
        let session = SessionToken::new(Uuid::new_v4().simple().to_string());
        sqlx::query("INSERT INTO session VALUES (sha256(convert_to($1, 'UTF8')), $2, now() + interval '1 day')")
            .bind(session.expose())
            .bind(user.0)
            .execute(&self.admin)
            .await
            .unwrap();
        session
    }

    pub async fn notebook(&self, user: &TestUser) -> NotebookId {
        let id = NotebookId::new();
        sqlx::query("INSERT INTO notebook (id, user_id, name) VALUES ($1, $2, 'Biology')")
            .bind(id.0)
            .bind(user.id.0)
            .execute(&self.admin)
            .await
            .unwrap();
        id
    }

    /// `status` is one of queued, processing, ready, failed. Has a one-part blob of 9 bytes.
    pub async fn source(&self, user: &TestUser, notebook: NotebookId, status: &str) -> SourceId {
        let id = SourceId::new();
        sqlx::query(
            "INSERT INTO source (id, user_id, notebook_id, title, media_type, size_bytes, sha256, status, error)
             VALUES ($1, $2, $3, 'Lecture 4', 'application/pdf', 9, sha256(convert_to($1::text, 'UTF8')), $4,
                     CASE WHEN $4 = 'failed' THEN 'Cancelled.' END)",
        )
        .bind(id.0)
        .bind(user.id.0)
        .bind(notebook.0)
        .bind(status)
        .execute(&self.admin)
        .await
        .unwrap();
        sqlx::query("INSERT INTO source_blob VALUES ($1, $2, $3, 0, convert_to('%PDF-test', 'UTF8'))")
            .bind(user.id.0)
            .bind(notebook.0)
            .bind(id.0)
            .execute(&self.admin)
            .await
            .unwrap();
        id
    }

    /// On page `seq + 1`, without an embedding.
    pub async fn chunk(
        &self,
        user: &TestUser,
        notebook: NotebookId,
        source: SourceId,
        seq: i32,
        text: &str,
    ) -> ChunkId {
        let id = ChunkId::new();
        sqlx::query(
            "INSERT INTO chunk (id, user_id, notebook_id, source_id, seq, locator, body)
             VALUES ($1, $2, $3, $4, $5, jsonb_build_object('page', $5 + 1), $6)",
        )
        .bind(id.0)
        .bind(user.id.0)
        .bind(notebook.0)
        .bind(source.0)
        .bind(seq)
        .bind(text)
        .execute(&self.admin)
        .await
        .unwrap();
        id
    }

    pub async fn endpoint(&self, user: &TestUser) -> EndpointId {
        let id = EndpointId::new();
        sqlx::query(
            "INSERT INTO endpoint (id, user_id, name, base_url, model, context_tokens)
             VALUES ($1, $2, 'Mine', 'https://model.example/v1', 'test-model', 8192)",
        )
        .bind(id.0)
        .bind(user.id.0)
        .execute(&self.admin)
        .await
        .unwrap();
        id
    }

    pub async fn conversation(
        &self,
        user: &TestUser,
        notebook: NotebookId,
        sources: Option<&[SourceId]>,
    ) -> ConversationId {
        let id = ConversationId::new();
        let sources: Option<Vec<Uuid>> = sources.map(|s| s.iter().map(|s| s.0).collect());
        sqlx::query("INSERT INTO conversation (id, user_id, notebook_id, source_ids) VALUES ($1, $2, $3, $4)")
            .bind(id.0)
            .bind(user.id.0)
            .bind(notebook.0)
            .bind(sources)
            .execute(&self.admin)
            .await
            .unwrap();
        id
    }

    pub async fn ingest_job(
        &self,
        user: &TestUser,
        notebook: NotebookId,
        source: SourceId,
        endpoint: Option<EndpointId>,
    ) -> JobId {
        let id = JobId::new();
        sqlx::query(
            "INSERT INTO job (id, user_id, notebook_id, source_id, endpoint_id, kind)
             VALUES ($1, $2, $3, $4, $5, 'ingest')",
        )
        .bind(id.0)
        .bind(user.id.0)
        .bind(notebook.0)
        .bind(source.0)
        .bind(endpoint.map(|e| e.0))
        .execute(&self.admin)
        .await
        .unwrap();
        id
    }

    /// Claims the next eligible job the way a worker does.
    pub async fn try_claim(&self) -> Option<LeaseToken> {
        let worker = self.pool_of(Role::Worker, 1).await;
        let token: Option<String> = sqlx::query_scalar("SELECT lease FROM claim_job()")
            .fetch_optional(&worker)
            .await
            .unwrap();
        worker.close().await;
        token.map(LeaseToken::new)
    }

    pub async fn claim(&self) -> LeaseToken {
        self.try_claim().await.expect("no job to claim")
    }

    /// Expires every running lease, as if its worker had stopped.
    pub async fn expire_leases(&self) {
        sqlx::query("UPDATE job SET lease_until = now() - interval '1 second' WHERE state = 'running'")
            .execute(&self.admin)
            .await
            .unwrap();
    }

    pub async fn status(&self, source: SourceId) -> (String, Option<String>) {
        sqlx::query_as("SELECT status, error FROM source WHERE id = $1")
            .bind(source.0)
            .fetch_one(&self.admin)
            .await
            .unwrap()
    }

    pub async fn job_state(&self, job: JobId) -> (String, i32, i32) {
        sqlx::query_as("SELECT state, failures, waits FROM job WHERE id = $1")
            .bind(job.0)
            .fetch_one(&self.admin)
            .await
            .unwrap()
    }
}

/// A transaction with these settings and no liveness check, for probing what the database
/// itself allows. Code under test uses [`crate::begin`].
pub async fn raw_tx(pool: &PgPool, session: &str, lease: &str) -> Tx {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('app.session', $1, true), set_config('app.lease', $2, true)")
        .bind(session)
        .bind(lease)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

impl Drop for TestDb {
    fn drop(&mut self) {
        let root = self.root.clone();
        let name = self.name.clone();
        // Drop runs inside the test's runtime, which cannot be blocked on: use a thread of its own.
        let _ = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async move {
                if let Ok(mut conn) = PgConnection::connect_with(&root).await {
                    let _ = sqlx::query(AssertSqlSafe(format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)")))
                        .execute(&mut conn)
                        .await;
                    let _ = conn.close().await;
                }
            });
        })
        .join();
    }
}
