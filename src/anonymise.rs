//! Account deletion by anonymisation: the person goes, their plays stay.

use crate::apps::random_hex;
use crate::state::AppState;

/// Strip everything that identifies the user, in one transaction, then drop
/// what the caches and the now-playing state still hold. Plays and loves
/// are left alone. An account that is already anonymised is left as it is.
pub async fn anonymise(state: &AppState, user_id: i64) -> anyhow::Result<()> {
    let now = state.clock.now();
    let mut tx = state.db.begin().await?;
    let row: Option<(Option<chrono::DateTime<chrono::Utc>>,)> =
        sqlx::query_as("SELECT deleted_at FROM users WHERE id = $1 FOR UPDATE")
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await?;
    match row {
        None => anyhow::bail!("no user {user_id}"),
        Some((Some(_),)) => return Ok(()),
        Some((None,)) => {}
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
    Ok(())
}
