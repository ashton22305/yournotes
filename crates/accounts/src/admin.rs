//! The admin dashboard: accounts and storage limits. It never sees content.

use crate::oidc::Directory;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, patch};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use std::sync::Arc;
use uuid::Uuid;
use yn_core::db::{self, Tx};
use yn_core::error::{Error, Result};
use yn_core::web::{Body, Session};

pub struct Admin {
    pub db: PgPool,
    pub email_chars: usize,
    pub password_chars: usize,
    pub directory: Directory,
}

pub fn router(state: Arc<Admin>) -> Router {
    Router::new()
        .route("/api/admin/accounts", get(list).post(add))
        .route("/api/admin/accounts/{id}", patch(change).delete(remove))
        .with_state(state)
}

/// The admin's own account id, or an error: an admin role and a sign-in from the last hour.
async fn admin(app: &Admin, token: &str) -> Result<(Tx, Uuid)> {
    let mut tx = db::as_session(&app.db, token).await?;
    let (id, recent): (Option<Uuid>, bool) =
        sqlx::query_as("SELECT current_account(), is_recent_admin()").fetch_one(&mut *tx).await?;
    let id = id.ok_or_else(Error::unauthenticated)?;
    yn_core::log::set_account(id);
    if !recent {
        return Err(Error::forbidden("Sign out and in again to use the admin dashboard."));
    }
    Ok((tx, id))
}

#[derive(Serialize, sqlx::FromRow)]
struct Row {
    id: Uuid,
    email: String,
    status: String,
    storage_used: i64,
    storage_limit: i64,
}

const ROWS: &str = "SELECT a.id, a.email,
    CASE WHEN a.blocked_at IS NULL THEN 'active' ELSE 'disabled' END AS status,
    coalesce(u.bytes, 0) AS storage_used,
    coalesce(a.quota_bytes, s.default_quota_bytes) AS storage_limit
  FROM account a CROSS JOIN settings s LEFT JOIN storage_used() u ON u.account_id = a.id
  WHERE a.deleted_at IS NULL AND ($1::uuid IS NULL OR a.id = $1) ORDER BY a.email";

async fn list(State(app): State<Arc<Admin>>, Session(token): Session) -> Result<Json<Vec<Row>>> {
    let (mut tx, _) = admin(&app, &token).await?;
    let rows = sqlx::query_as(ROWS).bind(None::<Uuid>).fetch_all(&mut *tx).await?;
    Ok(Json(rows))
}

async fn audit(tx: &mut Tx, admin: Uuid, action: &str, target: Uuid) -> Result<()> {
    sqlx::query("INSERT INTO audit (admin_id, action, target_id) VALUES ($1, $2, $3)")
        .bind(admin)
        .bind(action)
        .bind(target)
        .execute(&mut **tx)
        .await?;
    yn_core::log::info("admin_action", serde_json::json!({"account_id": admin, "action": action, "target_id": target}));
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewAccount {
    email: String,
}

fn temporary_password(chars: usize) -> Result<String> {
    // Upper, lower, digit and symbol, as Entra requires, then 96 random bits.
    Ok(format!("Aa1-{}", yn_core::web::new_token()?.chars().take(chars).collect::<String>()))
}

fn looks_like_email(email: &str, max: usize) -> bool {
    let named = email.split_once('@').is_some_and(|(name, domain)| !name.is_empty() && domain.contains('.'));
    email.len() <= max && named && !email.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn clean_email(email: &str, max: usize) -> Result<String> {
    let email = email.trim().to_lowercase();
    looks_like_email(&email, max).then_some(email).ok_or_else(|| Error::invalid("Enter an email address."))
}

async fn save_account(tx: &mut Tx, oid: &str, email: &str) -> Result<Uuid> {
    let insert = "INSERT INTO account (entra_oid, email) VALUES ($1, $2) RETURNING id";
    let (id,): (Uuid,) = sqlx::query_as(insert).bind(oid).bind(email).fetch_one(&mut **tx).await?;
    Ok(id)
}

async fn create(app: &Admin, tx: &mut Tx, email: &str, password: &str) -> Result<Uuid> {
    let oid = app.directory.create(email, password).await?;
    let saved = save_account(tx, &oid, email).await;
    if saved.is_err() {
        // Do not leave an account nobody knows the password of.
        app.directory.delete(&oid).await.ok();
    }
    saved
}

async fn add(
    State(app): State<Arc<Admin>>,
    Session(token): Session,
    Body(new): Body<NewAccount>,
) -> Result<(StatusCode, Json<serde_json::Value>)> {
    let email = clean_email(&new.email, app.email_chars)?;
    let (mut tx, me) = admin(&app, &token).await?;
    let password = temporary_password(app.password_chars)?;
    let id = create(&app, &mut tx, &email, &password).await?;
    audit(&mut tx, me, "add", id).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(serde_json::json!({"id": id, "email": email, "temporary_password": password}))))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    enabled: Option<bool>,
    storage_limit: Option<i64>,
}

/// The account being changed, and the admin changing it.
struct Target {
    admin: Uuid,
    id: Uuid,
    oid: String,
}

async fn target(tx: &mut Tx, admin: Uuid, id: Uuid) -> Result<Target> {
    let find = "SELECT entra_oid FROM account WHERE id = $1 AND deleted_at IS NULL";
    let found: Option<(String,)> = sqlx::query_as(find).bind(id).fetch_optional(&mut **tx).await?;
    Ok(Target { admin, id, oid: found.ok_or_else(Error::not_found)?.0 })
}

fn not_yourself(me: Uuid, id: Uuid) -> Result<()> {
    if me == id {
        return Err(Error::conflict("You can't disable or delete your own account."));
    }
    Ok(())
}

async fn set_limit(tx: &mut Tx, who: &Target, limit: i64) -> Result<()> {
    if limit < 0 {
        return Err(Error::invalid("A storage limit can't be negative."));
    }
    sqlx::query("UPDATE account SET quota_bytes = $2 WHERE id = $1")
        .bind(who.id)
        .bind(limit)
        .execute(&mut **tx)
        .await?;
    audit(tx, who.admin, "storage_limit", who.id).await
}

const SET_BLOCKED: &str = "UPDATE account SET blocked_at = CASE WHEN $2 THEN NULL ELSE now() END WHERE id = $1";

async fn set_enabled(app: &Admin, tx: &mut Tx, who: &Target, enabled: bool) -> Result<()> {
    if !enabled {
        not_yourself(who.admin, who.id)?;
    }
    app.directory.set_enabled(&who.oid, enabled).await?;
    sqlx::query(SET_BLOCKED).bind(who.id).bind(enabled).execute(&mut **tx).await?;
    audit(tx, who.admin, if enabled { "enable" } else { "disable" }, who.id).await
}

async fn change(
    State(app): State<Arc<Admin>>,
    Session(token): Session,
    Path(id): Path<Uuid>,
    Body(change): Body<Change>,
) -> Result<Json<Row>> {
    let (mut tx, me) = admin(&app, &token).await?;
    let who = target(&mut tx, me, id).await?;
    if let Some(limit) = change.storage_limit {
        set_limit(&mut tx, &who, limit).await?;
    }
    if let Some(enabled) = change.enabled {
        set_enabled(&app, &mut tx, &who, enabled).await?;
    }
    let row = sqlx::query_as(ROWS).bind(Some(id)).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(row))
}

async fn remove(State(app): State<Arc<Admin>>, Session(token): Session, Path(id): Path<Uuid>) -> Result<StatusCode> {
    let (mut tx, me) = admin(&app, &token).await?;
    not_yourself(me, id)?;
    let who = target(&mut tx, me, id).await?;
    app.directory.delete(&who.oid).await?;
    // Sessions and leases end now; the data is removed 30 days later.
    sqlx::query("UPDATE account SET deleted_at = now() WHERE id = $1").bind(id).execute(&mut *tx).await?;
    audit(&mut tx, me, "delete", id).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_email_address_is_trimmed_lowercased_and_checked() {
        assert_eq!(clean_email("  Ann@Example.COM ", 20).unwrap(), "ann@example.com");
        assert!(clean_email("ann@example.com", 15).is_ok(), "exactly the longest allowed");
        assert!(clean_email("ann@example.com", 14).is_err(), "one character too long");
        for bad in ["ann.example.com", "@example.com", "ann@example", "a nn@example.com", "a\tnn@example.com", ""] {
            assert!(clean_email(bad, 100).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_temporary_password_has_the_required_kinds_of_character_and_is_never_repeated() {
        let one = temporary_password(24).unwrap();
        assert_eq!(one.len(), 4 + 24);
        assert!(one.starts_with("Aa1-"));
        assert!(one.chars().skip(4).all(|c| c.is_ascii_hexdigit()));
        assert_ne!(one, temporary_password(24).unwrap());
    }
}
