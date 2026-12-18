//! A fresh migrated database per test, plus seed rows. Run through `scripts/dev dbtest`.

use crate::{BOOTSTRAP, MIGRATIONS};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, PgPool};
use std::str::FromStr;
use uuid::Uuid;
use yn_contracts::ids::*;
use yn_contracts::secret::{LeaseToken, SessionToken};

#[derive(Clone, Copy, Debug)]
pub enum Role {
    Auth,
    Api,
    Worker,
    Gateway,
}

pub struct TestDb {
    /// Superuser. For seeding and assertions only, never for the code under test.
    pub admin: PgPool,
    options: PgConnectOptions,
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
        for role in ["auth", "api", "worker", "gateway"] {
            sqlx::query(AssertSqlSafe(format!("ALTER ROLE {role} PASSWORD 'test'")))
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

        let options = root.database(&name);
        let admin = PgPoolOptions::new()
            .max_connections(3)
            .connect_with(options.clone())
            .await
            .unwrap();
        let mut setup = admin.begin().await.unwrap();
        sqlx::raw_sql(BOOTSTRAP).execute(&mut *setup).await.unwrap();
        setup.commit().await.unwrap();
        MIGRATIONS.run(&admin).await.unwrap();
        Self { admin, options }
    }

    /// The pool to give the code under test.
    pub async fn pool(&self, role: Role) -> PgPool {
        let name = match role {
            Role::Auth => "auth",
            Role::Api => "api",
            Role::Worker => "worker",
            Role::Gateway => "gateway",
        };
        PgPoolOptions::new()
            .max_connections(4)
            .connect_with(self.options.clone().username(name).password("test"))
            .await
            .unwrap()
    }

    pub async fn user(&self) -> TestUser {
        let id = UserId::new();
        let session = SessionToken::new(Uuid::new_v4().to_string());
        sqlx::query("INSERT INTO account (id, login, password_hash) VALUES ($1, $2, 'not-a-hash')")
            .bind(id.0)
            .bind(id.to_string())
            .execute(&self.admin)
            .await
            .unwrap();
        sqlx::query("INSERT INTO session VALUES (sha256(convert_to($1, 'UTF8')), $2, now() + interval '1 day')")
            .bind(session.expose())
            .bind(id.0)
            .execute(&self.admin)
            .await
            .unwrap();
        TestUser { id, session }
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

    /// `status` is one of queued, processing, ready, failed. Has a one-part blob.
    pub async fn source(&self, user: &TestUser, notebook: NotebookId, status: &str) -> SourceId {
        let id = SourceId::new();
        sqlx::query(
            "INSERT INTO source (id, user_id, notebook_id, title, media_type, sha256, status)
             VALUES ($1, $2, $3, 'Lecture 4', 'application/pdf', sha256(convert_to($1::text, 'UTF8')), $4)",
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

    pub async fn ingest_job(
        &self,
        user: &TestUser,
        notebook: NotebookId,
        source: SourceId,
        endpoint: Option<EndpointId>,
    ) -> JobId {
        let id = JobId::new();
        sqlx::query(
            "INSERT INTO job (id, user_id, notebook_id, endpoint_id, kind, payload)
             VALUES ($1, $2, $3, $4, 'ingest', jsonb_build_object('source_id', $5))",
        )
        .bind(id.0)
        .bind(user.id.0)
        .bind(notebook.0)
        .bind(endpoint.map(|e| e.0))
        .bind(source.0)
        .execute(&self.admin)
        .await
        .unwrap();
        id
    }

    /// Claims the next eligible job the way a worker does.
    pub async fn claim(&self) -> LeaseToken {
        let token: Option<String> = sqlx::query_scalar("SELECT claim_job()")
            .fetch_one(&self.pool(Role::Worker).await)
            .await
            .unwrap();
        LeaseToken::new(token.expect("no job to claim"))
    }
}
