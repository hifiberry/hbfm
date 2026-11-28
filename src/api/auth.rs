//! `auth.getToken`, `auth.getSession`, `auth.getMobileSession`.

use chrono::{DateTime, Duration, Utc};
use sqlx::PgPool;

use super::response::{ApiError, Node};
use super::{db_error, Call, MethodResult};
use crate::apps::random_hex;
use crate::state::{AppState, Clock};
use crate::users::{self, User};

/// How long an auth token stays valid.
pub const TOKEN_LIFETIME_MINUTES: i64 = 60;

#[derive(Debug, PartialEq, Eq)]
pub enum ApproveError {
    Unknown,
    Expired,
    Db,
}

/// Approve a token for a user (the web approval page). Approval is recorded
/// by setting `auth_tokens.user_id`; a token already approved by another user
/// cannot be taken over and counts as unknown.
pub async fn approve_token(
    db: &PgPool,
    clock: &dyn Clock,
    token: &str,
    user_id: i64,
) -> Result<(), ApproveError> {
    let created: Option<(DateTime<Utc>,)> =
        sqlx::query_as("SELECT created_at FROM auth_tokens WHERE token = $1")
            .bind(token)
            .fetch_optional(db)
            .await
            .map_err(|_| ApproveError::Db)?;
    let Some((created_at,)) = created else {
        return Err(ApproveError::Unknown);
    };
    if clock.now() - created_at > Duration::minutes(TOKEN_LIFETIME_MINUTES) {
        return Err(ApproveError::Expired);
    }
    let r = sqlx::query(
        "UPDATE auth_tokens SET user_id = $2
         WHERE token = $1 AND (user_id IS NULL OR user_id = $2)",
    )
    .bind(token)
    .bind(user_id)
    .execute(db)
    .await
    .map_err(|_| ApproveError::Db)?;
    if r.rows_affected() == 0 {
        return Err(ApproveError::Unknown);
    }
    Ok(())
}

/// Create an API session; returns the 32 hex character session key.
pub async fn create_session(
    db: &PgPool,
    user_id: i64,
    application_id: i64,
    now: DateTime<Utc>,
) -> Result<String, sqlx::Error> {
    insert_session(db, user_id, application_id, now).await
}

async fn insert_session<'e, E>(
    exec: E,
    user_id: i64,
    application_id: i64,
    now: DateTime<Utc>,
) -> Result<String, sqlx::Error>
where
    E: sqlx::Executor<'e, Database = sqlx::Postgres>,
{
    let key = random_hex();
    sqlx::query(
        "INSERT INTO api_sessions (session_key, user_id, application_id, created_at)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(&key)
    .bind(user_id)
    .bind(application_id)
    .bind(now)
    .execute(exec)
    .await?;
    Ok(key)
}

/// Resolve a session key to its user and record the use. An unknown key, one
/// whose user is deleted, or one issued to a different application than
/// `application_id` is error 9; a database failure is error 8.
/// Cached for ten minutes; `last_used_at` is written at most once a minute
/// per key (the first use after start always writes).
pub async fn session_user(
    state: &AppState,
    sk: &str,
    application_id: i64,
) -> Result<User, ApiError> {
    let now = state.clock.now();
    let caches = &state.caches;
    if let Some((user, owner)) = caches.api_session(sk).await {
        if owner != application_id {
            return Err(ApiError::new(9));
        }
        if caches.last_used_due(sk, now).await {
            let r = sqlx::query("UPDATE api_sessions SET last_used_at = $2 WHERE session_key = $1")
                .bind(sk)
                .bind(now)
                .execute(&state.db)
                .await
                .map_err(db_error)?;
            if r.rows_affected() == 0 {
                // Revoked behind the cache's back.
                caches.forget_api_session(sk).await;
                return Err(ApiError::new(9));
            }
        }
        return Ok(user);
    }
    let ticket = caches.ticket();
    let user: Option<User> = sqlx::query_as(
        "UPDATE api_sessions s SET last_used_at = $2
         FROM users u
         WHERE s.session_key = $1 AND s.application_id = $3
           AND u.id = s.user_id AND u.deleted_at IS NULL
         RETURNING u.id, u.username, u.email, u.display_name",
    )
    .bind(sk)
    .bind(now)
    .bind(application_id)
    .fetch_optional(&state.db)
    .await
    .map_err(db_error)?;
    let user = user.ok_or_else(|| ApiError::new(9))?;
    caches.last_used_due(sk, now).await;
    caches
        .put_api_session(ticket, sk, user.clone(), application_id)
        .await;
    Ok(user)
}

fn session_node(username: &str, key: &str) -> Node {
    Node::elem(
        "session",
        vec![
            Node::text("name", username),
            Node::text("key", key),
            Node::int("subscriber", 0),
        ],
    )
}

pub async fn get_token(call: &Call<'_>) -> MethodResult {
    let token = random_hex();
    sqlx::query("INSERT INTO auth_tokens (token, application_id, created_at) VALUES ($1, $2, $3)")
        .bind(&token)
        .bind(call.app.id)
        .bind(call.state.clock.now())
        .execute(&call.state.db)
        .await
        .map_err(db_error)?;
    Ok(Node::text("token", token))
}

pub async fn get_session(call: &Call<'_>) -> MethodResult {
    let token = call.params.require("token")?;
    let now = call.state.clock.now();
    let mut tx = call.state.db.begin().await.map_err(db_error)?;
    // Lock the row so a concurrent exchange of the same token waits, then
    // finds it gone.
    let row: Option<(Option<i64>, DateTime<Utc>)> = sqlx::query_as(
        "SELECT user_id, created_at FROM auth_tokens
         WHERE token = $1 AND application_id = $2 FOR UPDATE",
    )
    .bind(token)
    .bind(call.app.id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db_error)?;
    let Some((user_id, created_at)) = row else {
        return Err(ApiError::new(4));
    };
    let Some(user_id) = user_id else {
        return Err(ApiError::new(14));
    };
    if now - created_at > Duration::minutes(TOKEN_LIFETIME_MINUTES) {
        return Err(ApiError::new(15));
    }
    let Some(user) = users::by_id(&mut *tx, user_id).await.map_err(db_error)? else {
        return Err(ApiError::new(4));
    };
    sqlx::query("DELETE FROM auth_tokens WHERE token = $1")
        .bind(token)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;
    let key = insert_session(&mut *tx, user.id, call.app.id, now)
        .await
        .map_err(db_error)?;
    tx.commit().await.map_err(db_error)?;
    Ok(session_node(&user.username, &key))
}

pub async fn get_mobile_session(call: &Call<'_>) -> MethodResult {
    let name = call.params.require("username")?;
    let password = call.params.require("password")?;
    let state = call.state;
    if !state
        .limits
        .check_login(call.ip, name, state.clock.now())
        .await
    {
        return Err(ApiError::with_message(29, "Rate limit exceeded"));
    }
    let provider_error = |e: users::AuthError| {
        tracing::warn!("could not check a login: {e}");
        ApiError::new(8)
    };
    let found = users::authenticate(&state.db, &*state.login, name, password)
        .await
        .map_err(provider_error)?;
    let Some(provider_user) = found else {
        return Err(ApiError::new(4));
    };
    let user = users::find_or_create(&state.db, &provider_user, name)
        .await
        .map_err(|e| {
            tracing::warn!("could not find or create user: {e}");
            ApiError::new(8)
        })?;
    let key = create_session(&state.db, user.id, call.app.id, state.clock.now())
        .await
        .map_err(db_error)?;
    Ok(session_node(&user.username, &key))
}
