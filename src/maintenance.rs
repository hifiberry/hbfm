//! The daily job: follow the hifiberry.com accounts, then sweep expired rows.

use std::time::Duration;

use chrono::{DateTime, Utc};
use tokio_util::sync::CancellationToken;

use crate::state::AppState;

const GRACE_DAYS: i64 = 30;
const BATCH: i64 = 500;
const NOTICE_SUBJECT: &str = "Your hbfm listening history will be anonymised";

/// What one run did, as counts only.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Summary {
    pub checked: usize,
    pub gone: usize,
    pub anonymised: usize,
    pub errors: usize,
}

#[derive(sqlx::FromRow)]
struct Row {
    id: i64,
    provider_user_id: i64,
    email: Option<String>,
    missing_since: Option<DateTime<Utc>>,
    deletion_notice_sent_at: Option<DateTime<Utc>>,
}

/// Run once at start, then every 24 hours until `shutdown` is cancelled.
pub async fn run_daily(state: AppState, shutdown: CancellationToken) {
    loop {
        match daily(&state).await {
            Ok(s) => tracing::info!(
                checked = s.checked,
                gone = s.gone,
                anonymised = s.anonymised,
                errors = s.errors,
                "daily maintenance finished"
            ),
            Err(e) => tracing::error!("daily maintenance failed: {e:#}"),
        }
        tokio::select! {
            _ = shutdown.cancelled() => return,
            _ = tokio::time::sleep(Duration::from_secs(24 * 3600)) => {}
        }
    }
}

pub async fn daily(state: &AppState) -> anyhow::Result<Summary> {
    let mut summary = Summary::default();
    if state.config.login_user_url.is_some() {
        follow_accounts(state, &mut summary).await?;
    }
    let now = state.clock.now();
    sqlx::query("DELETE FROM auth_tokens WHERE created_at < $1")
        .bind(now - chrono::Duration::minutes(60))
        .execute(&state.db)
        .await?;
    sqlx::query("DELETE FROM web_sessions WHERE expires_at < $1")
        .bind(now)
        .execute(&state.db)
        .await?;
    // Leftovers of a request that raced a deletion.
    for sql in [
        "DELETE FROM api_sessions WHERE user_id IN (SELECT id FROM users WHERE deleted_at IS NOT NULL)",
        "DELETE FROM web_sessions WHERE user_id IN (SELECT id FROM users WHERE deleted_at IS NOT NULL)",
        "DELETE FROM auth_tokens WHERE user_id IN (SELECT id FROM users WHERE deleted_at IS NOT NULL)",
    ] {
        sqlx::query(sql).execute(&state.db).await?;
    }
    Ok(summary)
}

async fn follow_accounts(state: &AppState, summary: &mut Summary) -> anyhow::Result<()> {
    let mut last_id = 0i64;
    loop {
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT id, provider_user_id, email, missing_since, deletion_notice_sent_at
             FROM users
             WHERE deleted_at IS NULL AND provider_user_id IS NOT NULL AND id > $1
             ORDER BY id LIMIT $2",
        )
        .bind(last_id)
        .bind(BATCH)
        .fetch_all(&state.db)
        .await?;
        let Some(last) = rows.last() else {
            return Ok(());
        };
        last_id = last.id;
        for row in rows {
            if let Err(e) = follow_one(state, &row, summary).await {
                summary.errors += 1;
                tracing::warn!(user = row.id, "following account failed: {e:#}");
            }
        }
    }
}

async fn follow_one(state: &AppState, row: &Row, summary: &mut Summary) -> anyhow::Result<()> {
    let exists = match state.login.user_exists(row.provider_user_id).await {
        Ok(v) => v,
        Err(_) => {
            summary.errors += 1;
            tracing::warn!(
                user = row.id,
                "login provider could not say if the account exists"
            );
            return Ok(());
        }
    };
    summary.checked += 1;
    let now = state.clock.now();
    if exists {
        if row.missing_since.is_some() || row.deletion_notice_sent_at.is_some() {
            sqlx::query(
                "UPDATE users SET missing_since = NULL, deletion_notice_sent_at = NULL
                 WHERE id = $1",
            )
            .bind(row.id)
            .execute(&state.db)
            .await?;
        }
        return Ok(());
    }
    summary.gone += 1;
    match row.missing_since {
        None => {
            sqlx::query("UPDATE users SET missing_since = $2 WHERE id = $1")
                .bind(row.id)
                .bind(now)
                .execute(&state.db)
                .await?;
            sqlx::query("DELETE FROM api_sessions WHERE user_id = $1")
                .bind(row.id)
                .execute(&state.db)
                .await?;
            sqlx::query("DELETE FROM web_sessions WHERE user_id = $1")
                .bind(row.id)
                .execute(&state.db)
                .await?;
            state.caches.forget_user_sessions(row.id).await;
            send_notice(state, row, now).await;
        }
        Some(since) if since <= now - chrono::Duration::days(GRACE_DAYS) => {
            crate::anonymise::anonymise(state, row.id).await?;
            summary.anonymised += 1;
        }
        Some(since) => {
            if row.deletion_notice_sent_at.is_none() {
                send_notice(state, row, since).await;
            }
        }
    }
    Ok(())
}

/// Try to send the notice; a failure is logged by user id only and leaves
/// `deletion_notice_sent_at` unset so the next run tries again.
async fn send_notice(state: &AppState, row: &Row, missing_since: DateTime<Utc>) {
    let (Some(mailer), Some(email)) = (&state.mailer, row.email.as_deref()) else {
        return;
    };
    let date = (missing_since + chrono::Duration::days(GRACE_DAYS)).format("%Y-%m-%d");
    let body = format!(
        "The hifiberry.com account this hbfm account belongs to no longer exists. \
Your connected devices have been disconnected. On {date} your hbfm account will be \
anonymised: your plays are kept without anything that identifies you. If this is a \
mistake, contact HiFiBerry support before then."
    );
    if mailer.send(email, NOTICE_SUBJECT, &body).await.is_err() {
        tracing::warn!(user = row.id, "sending the deletion notice failed");
        return;
    }
    if let Err(e) = sqlx::query("UPDATE users SET deletion_notice_sent_at = $2 WHERE id = $1")
        .bind(row.id)
        .bind(state.clock.now())
        .execute(&state.db)
        .await
    {
        tracing::warn!(user = row.id, "recording the deletion notice failed: {e}");
    }
}
