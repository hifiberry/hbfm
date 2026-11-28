//! Account deletion by anonymisation: the person goes, their plays stay.

use chrono::{DateTime, Utc};

use crate::apps::random_hex;
use crate::state::AppState;

/// Strip everything that identifies the user, in one transaction, then drop
/// what the caches and the now-playing state still hold. Plays and loves
/// are left alone. An account that is already anonymised is left as it is.
pub async fn anonymise(state: &AppState, user_id: i64) -> anyhow::Result<()> {
    anonymise_checked(state, user_id, None).await.map(|_| ())
}

/// Anonymise an account whose provider account is gone, but only if, read
/// again under the row lock, it is still marked missing and its deletion
/// notice was sent at or before `notified_by`. A login since the daily
/// lookups clears those marks, and then nothing happens. Returns whether the
/// account was anonymised.
pub async fn anonymise_after_grace(
    state: &AppState,
    user_id: i64,
    notified_by: DateTime<Utc>,
) -> anyhow::Result<bool> {
    anonymise_checked(state, user_id, Some(notified_by)).await
}

type Marks = (
    Option<DateTime<Utc>>,
    Option<DateTime<Utc>>,
    Option<DateTime<Utc>>,
);

async fn anonymise_checked(
    state: &AppState,
    user_id: i64,
    notified_by: Option<DateTime<Utc>>,
) -> anyhow::Result<bool> {
    let now = state.clock.now();
    let mut tx = state.db.begin().await?;
    // Lock order: the import job first, then the user. An import page write
    // locks its job row and then, inserting scrobbles and loves, takes a key
    // share lock on the user row through the foreign key. Locking the user
    // first here would deadlock against it.
    sqlx::query("SELECT id FROM import_jobs WHERE user_id = $1 FOR UPDATE")
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    let row: Option<Marks> = sqlx::query_as(
        "SELECT deleted_at, missing_since, deletion_notice_sent_at FROM users
         WHERE id = $1 FOR UPDATE",
    )
    .bind(user_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((deleted_at, missing_since, notice)) = row else {
        anyhow::bail!("no user {user_id}");
    };
    if deleted_at.is_some() {
        return Ok(false);
    }
    if let Some(cutoff) = notified_by {
        let due = missing_since.is_some() && notice.is_some_and(|sent| sent <= cutoff);
        if !due {
            return Ok(false);
        }
    }
    sqlx::query(
        "UPDATE users SET provider_user_id = NULL, email = NULL, display_name = NULL,
                          username = $2, deleted_at = $3
         WHERE id = $1",
    )
    .bind(user_id)
    .bind(format!("deleted-{}", random_hex()))
    .bind(now)
    .execute(&mut *tx)
    .await?;
    for sql in [
        "DELETE FROM api_sessions WHERE user_id = $1",
        "DELETE FROM web_sessions WHERE user_id = $1",
        "DELETE FROM auth_tokens WHERE user_id = $1",
    ] {
        sqlx::query(sql).bind(user_id).execute(&mut *tx).await?;
    }
    sqlx::query(
        "UPDATE import_jobs SET status = 'cancelled', lastfm_username = NULL,
                                retry_at = NULL, updated_at = $2
         WHERE user_id = $1",
    )
    .bind(user_id)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    state.caches.forget_user_sessions(user_id).await;
    state.caches.forget_history_head(user_id).await;
    state.now_playing.clear(user_id).await;
    Ok(true)
}
