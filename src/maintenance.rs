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
    /// Gone accounts not already known to be missing.
    pub new_gone: usize,
    pub anonymised: usize,
    pub errors: usize,
    /// Gone accounts that have not been told (no mailer, no email, or the
    /// send failed); they are never anonymised automatically.
    pub unnotified: usize,
    /// Too many accounts looked gone at once; none of them was acted on.
    pub refused: bool,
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
        let mut s = Summary::default();
        let result = daily_with(&state, &mut s).await;
        tracing::info!(
            checked = s.checked,
            gone = s.gone,
            new_gone = s.new_gone,
            anonymised = s.anonymised,
            errors = s.errors,
            unnotified = s.unnotified,
            refused = s.refused,
            "daily maintenance counts"
        );
        if let Err(e) = result {
            tracing::error!("daily maintenance failed: {e:#}");
        }
        tokio::select! {
            _ = shutdown.cancelled() => return,
            _ = tokio::time::sleep(Duration::from_secs(24 * 3600)) => {}
        }
    }
}

pub async fn daily(state: &AppState) -> anyhow::Result<Summary> {
    let mut summary = Summary::default();
    daily_with(state, &mut summary).await?;
    Ok(summary)
}

/// Like `daily`, but the counts survive an error.
pub async fn daily_with(state: &AppState, summary: &mut Summary) -> anyhow::Result<()> {
    let mut failure = None;
    if state.config.login_user_url.is_some() {
        if let Err(e) = follow_accounts(state, summary).await {
            tracing::error!("following accounts failed: {e:#}");
            failure = Some(e);
        }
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
    match failure {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// Two passes: look everyone up first, then act. If far too many accounts
/// look gone, the provider is probably wrong and nobody is acted on.
async fn follow_accounts(state: &AppState, summary: &mut Summary) -> anyhow::Result<()> {
    // (row, exists); only rows that need an action are kept.
    let mut pending: Vec<(Row, bool)> = Vec::new();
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
        let Some(last) = rows.last() else { break };
        last_id = last.id;
        for row in rows {
            match state.login.user_exists(row.provider_user_id).await {
                Err(_) => {
                    summary.errors += 1;
                    tracing::warn!(
                        user = row.id,
                        "login provider could not say if the account exists"
                    );
                }
                Ok(true) => {
                    summary.checked += 1;
                    if row.missing_since.is_some() || row.deletion_notice_sent_at.is_some() {
                        pending.push((row, true));
                    }
                }
                Ok(false) => {
                    summary.checked += 1;
                    summary.gone += 1;
                    if row.missing_since.is_none() {
                        summary.new_gone += 1;
                    }
                    pending.push((row, false));
                }
            }
        }
    }
    let refused = summary.new_gone > 5 && summary.new_gone > summary.checked / 50;
    if refused {
        summary.refused = true;
        tracing::error!(
            new_gone = summary.new_gone,
            checked = summary.checked,
            "too many accounts look gone; acting on none of them"
        );
    }
    let mut failure = None;
    for (row, exists) in pending {
        let result = if exists {
            clear_missing(state, &row).await
        } else if refused {
            Ok(())
        } else {
            handle_gone(state, &row, summary).await
        };
        if let Err(e) = result {
            summary.errors += 1;
            tracing::warn!(user = row.id, "following account failed: {e:#}");
            failure = Some(e);
        }
    }
    if summary.unnotified > 0 {
        tracing::warn!(
            unnotified = summary.unnotified,
            "gone accounts could not be notified and are not anonymised"
        );
    }
    failure.map_or(Ok(()), Err)
}

async fn clear_missing(state: &AppState, row: &Row) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE users SET missing_since = NULL, deletion_notice_sent_at = NULL WHERE id = $1",
    )
    .bind(row.id)
    .execute(&state.db)
    .await?;
    Ok(())
}

async fn handle_gone(state: &AppState, row: &Row, summary: &mut Summary) -> anyhow::Result<()> {
    let now = state.clock.now();
    let mut notified = row.deletion_notice_sent_at.is_some();
    if row.missing_since.is_none() {
        let mut tx = state.db.begin().await?;
        sqlx::query("UPDATE users SET missing_since = $2 WHERE id = $1")
            .bind(row.id)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        for sql in [
            "DELETE FROM api_sessions WHERE user_id = $1",
            "DELETE FROM web_sessions WHERE user_id = $1",
            "DELETE FROM auth_tokens WHERE user_id = $1",
        ] {
            sqlx::query(sql).bind(row.id).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        state.caches.forget_user_sessions(row.id).await;
    }
    match row.deletion_notice_sent_at {
        Some(sent) if sent <= now - chrono::Duration::days(GRACE_DAYS) => {
            // `row` was read before the lookups; the account is read again
            // under lock, since a login meanwhile calls the deletion off.
            let cutoff = now - chrono::Duration::days(GRACE_DAYS);
            if crate::anonymise::anonymise_after_grace(state, row.id, cutoff).await? {
                summary.anonymised += 1;
            }
        }
        Some(_) => {}
        None => notified = send_notice(state, row, now).await,
    }
    if !notified {
        summary.unnotified += 1;
    }
    Ok(())
}

/// Try to send the notice; a failure is logged by user id only and leaves
/// `deletion_notice_sent_at` unset so the next run tries again. The
/// anonymisation date is `now` plus the grace period.
async fn send_notice(state: &AppState, row: &Row, now: DateTime<Utc>) -> bool {
    let (Some(mailer), Some(email)) = (&state.mailer, row.email.as_deref()) else {
        return false;
    };
    let date = (now + chrono::Duration::days(GRACE_DAYS)).format("%Y-%m-%d");
    let body = format!(
        "The hifiberry.com account this hbfm account belongs to no longer exists. \
Your connected devices have been disconnected. On {date} your hbfm account will be \
anonymised: your plays are kept without anything that identifies you. If this is a \
mistake, contact HiFiBerry support before then."
    );
    if mailer.send(email, NOTICE_SUBJECT, &body).await.is_err() {
        tracing::warn!(user = row.id, "sending the deletion notice failed");
        return false;
    }
    if let Err(e) = sqlx::query("UPDATE users SET deletion_notice_sent_at = $2 WHERE id = $1")
        .bind(row.id)
        .bind(now)
        .execute(&state.db)
        .await
    {
        tracing::warn!(user = row.id, "recording the deletion notice failed: {e}");
        return false;
    }
    true
}
