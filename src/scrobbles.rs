//! Storing scrobbles.

use chrono::{DateTime, Duration, Utc};
use sqlx::{PgConnection, PgPool};

use crate::normalise::normalise;

#[derive(Debug, Clone)]
pub struct NewScrobble {
    pub played_at: DateTime<Utc>,
    pub artist: String,
    pub track: String,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub track_number: Option<i32>,
    pub duration_secs: Option<i32>,
    pub mbid: Option<String>,
    pub chosen_by_user: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Api,
    Import,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Accept,
    Ignore(u8),
}

/// Check a scrobble; the age limits apply to live submissions only.
pub fn validate(s: &NewScrobble, now: DateTime<Utc>, source: Source) -> Verdict {
    if s.artist.trim().is_empty() {
        return Verdict::Ignore(1);
    }
    if s.track.trim().is_empty() {
        return Verdict::Ignore(2);
    }
    if source == Source::Api {
        if s.played_at < now - Duration::days(14) {
            return Verdict::Ignore(3);
        }
        if s.played_at > now + Duration::minutes(10) {
            return Verdict::Ignore(4);
        }
    }
    Verdict::Accept
}

const INSERT_API: &str = "INSERT INTO scrobbles
       (user_id, played_at, artist, track, album, album_artist, track_number,
        duration_secs, mbid, chosen_by_user, source, application_id,
        artist_norm, track_norm)
     VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)
     ON CONFLICT (user_id, played_at, artist_norm, track_norm) DO NOTHING";

/// Imports additionally skip a play the user already sent directly: an
/// `api` row within 5 minutes either side (inclusive) with the same
/// normalised names or the same MusicBrainz id. The range on
/// (user_id, played_at) is served by the `scrobbles_history` index.
const INSERT_IMPORT: &str = "INSERT INTO scrobbles
       (user_id, played_at, artist, track, album, album_artist, track_number,
        duration_secs, mbid, chosen_by_user, source, application_id,
        artist_norm, track_norm)
     SELECT $1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14
     WHERE NOT EXISTS (
       SELECT 1 FROM scrobbles o
       WHERE o.user_id = $1
         AND o.played_at BETWEEN $2 - interval '5 minutes' AND $2 + interval '5 minutes'
         AND o.source = 'api'
         AND ((o.artist_norm = $13 AND o.track_norm = $14)
              OR (o.mbid IS NOT NULL AND o.mbid = $9)))
     ON CONFLICT (user_id, played_at, artist_norm, track_norm) DO NOTHING";

/// Insert on a connection (or inside a transaction); `true` if a row was
/// inserted, `false` if the dedup key already existed (or, for an import,
/// the play overlaps an `api` scrobble).
pub async fn store_in(
    conn: &mut PgConnection,
    user_id: i64,
    app_id: Option<i64>,
    source: Source,
    s: &NewScrobble,
) -> anyhow::Result<bool> {
    let (sql, source) = match source {
        Source::Api => (INSERT_API, "api"),
        Source::Import => (INSERT_IMPORT, "import"),
    };
    let r = sqlx::query(sql)
        .bind(user_id)
        .bind(s.played_at)
        .bind(&s.artist)
        .bind(&s.track)
        .bind(&s.album)
        .bind(&s.album_artist)
        .bind(s.track_number)
        .bind(s.duration_secs)
        .bind(&s.mbid)
        .bind(s.chosen_by_user)
        .bind(source)
        .bind(app_id)
        .bind(normalise(&s.artist))
        .bind(normalise(&s.track))
        .execute(conn)
        .await?;
    Ok(r.rows_affected() == 1)
}

pub async fn store(
    db: &PgPool,
    user_id: i64,
    app_id: Option<i64>,
    source: Source,
    s: &NewScrobble,
) -> anyhow::Result<bool> {
    let mut conn = db.acquire().await?;
    store_in(&mut conn, user_id, app_id, source, s).await
}

/// Mark a track as loved (keyed on the normalised names). Loving again
/// keeps the single row and refreshes `loved_at` and the display names.
pub async fn love(
    db: &PgPool,
    user_id: i64,
    artist: &str,
    track: &str,
    now: DateTime<Utc>,
) -> anyhow::Result<()> {
    let mut conn = db.acquire().await?;
    love_in(&mut conn, user_id, artist, track, now).await
}

/// `love` on a connection (or inside a transaction).
pub async fn love_in(
    conn: &mut PgConnection,
    user_id: i64,
    artist: &str,
    track: &str,
    loved_at: DateTime<Utc>,
) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO loves (user_id, artist_norm, track_norm, artist, track, loved_at)
         VALUES ($1,$2,$3,$4,$5,$6)
         ON CONFLICT (user_id, artist_norm, track_norm)
         DO UPDATE SET artist = EXCLUDED.artist, track = EXCLUDED.track,
                       loved_at = EXCLUDED.loved_at",
    )
    .bind(user_id)
    .bind(normalise(artist))
    .bind(normalise(track))
    .bind(artist)
    .bind(track)
    .bind(loved_at)
    .execute(conn)
    .await?;
    Ok(())
}

/// Remove a love; a track that is not loved is not an error.
pub async fn unlove(db: &PgPool, user_id: i64, artist: &str, track: &str) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM loves WHERE user_id = $1 AND artist_norm = $2 AND track_norm = $3")
        .bind(user_id)
        .bind(normalise(artist))
        .bind(normalise(track))
        .execute(db)
        .await?;
    Ok(())
}

pub async fn is_loved(
    db: &PgPool,
    user_id: i64,
    artist: &str,
    track: &str,
) -> anyhow::Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM loves
                        WHERE user_id = $1 AND artist_norm = $2 AND track_norm = $3)",
    )
    .bind(user_id)
    .bind(normalise(artist))
    .bind(normalise(track))
    .fetch_one(db)
    .await?)
}

/// Display names (artist, track) of a track the user loved, if they did.
pub async fn loved_names(
    db: &PgPool,
    user_id: i64,
    artist_norm: &str,
    track_norm: &str,
) -> Result<Option<(String, String)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT artist, track FROM loves
         WHERE user_id = $1 AND artist_norm = $2 AND track_norm = $3",
    )
    .bind(user_id)
    .bind(artist_norm)
    .bind(track_norm)
    .fetch_optional(db)
    .await
}

/// Listener and play counts across hbfm. Scrobbles of anonymised and
/// deleted accounts keep counting; only the per-user figure is specific.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    pub listeners: i64,
    pub playcount: i64,
    pub user_playcount: Option<i64>,
}

/// Counts for one track.
pub async fn track_counts(
    db: &PgPool,
    artist_norm: &str,
    track_norm: &str,
    user: Option<i64>,
) -> Result<Counts, sqlx::Error> {
    let (listeners, playcount, mine): (i64, i64, i64) = sqlx::query_as(
        "SELECT COUNT(DISTINCT user_id), COUNT(*),
                COUNT(*) FILTER (WHERE user_id = $3)
         FROM scrobbles WHERE artist_norm = $1 AND track_norm = $2",
    )
    .bind(artist_norm)
    .bind(track_norm)
    .bind(user)
    .fetch_one(db)
    .await?;
    Ok(Counts {
        listeners,
        playcount,
        user_playcount: user.map(|_| mine),
    })
}

pub async fn artist_counts(
    db: &PgPool,
    artist_norm: &str,
    user: Option<i64>,
) -> Result<Counts, sqlx::Error> {
    let (listeners, playcount, mine): (i64, i64, i64) = sqlx::query_as(
        "SELECT COUNT(DISTINCT user_id), COUNT(*),
                COUNT(*) FILTER (WHERE user_id = $2)
         FROM scrobbles WHERE artist_norm = $1",
    )
    .bind(artist_norm)
    .bind(user)
    .fetch_one(db)
    .await?;
    Ok(Counts {
        listeners,
        playcount,
        user_playcount: user.map(|_| mine),
    })
}

/// Display names of a track as most recently scrobbled (artist, track).
pub async fn latest_track_names(
    db: &PgPool,
    artist_norm: &str,
    track_norm: &str,
) -> Result<Option<(String, String)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT artist, track FROM scrobbles
         WHERE artist_norm = $1 AND track_norm = $2
         ORDER BY played_at DESC, id DESC LIMIT 1",
    )
    .bind(artist_norm)
    .bind(track_norm)
    .fetch_optional(db)
    .await
}

/// Display name of an artist as most recently scrobbled.
pub async fn latest_artist_name(
    db: &PgPool,
    artist_norm: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT artist FROM scrobbles WHERE artist_norm = $1
         ORDER BY played_at DESC, id DESC LIMIT 1",
    )
    .bind(artist_norm)
    .fetch_optional(db)
    .await
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct HistoryRow {
    pub id: i64,
    pub played_at: DateTime<Utc>,
    pub artist: String,
    pub track: String,
    pub album: Option<String>,
    pub loved: bool,
}

/// Escape `\`, `%` and `_` so the text matches literally in an ILIKE
/// pattern that uses `\` as its escape character.
fn escape_like(q: &str) -> String {
    let mut out = String::with_capacity(q.len());
    for c in q.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// One user's plays, newest first. `before` is the `(played_at, id)` of the
/// last row already seen (keyset paging); `q` is a case-insensitive
/// substring match over artist, track and album.
pub async fn history(
    db: &PgPool,
    user_id: i64,
    before: Option<(DateTime<Utc>, i64)>,
    q: Option<&str>,
    limit: i64,
) -> Result<Vec<HistoryRow>, sqlx::Error> {
    // The search expression is the one the trigram index is built on.
    let mut sql = String::from(
        "SELECT s.id, s.played_at, s.artist, s.track, s.album,
                (l.user_id IS NOT NULL) AS loved
         FROM scrobbles s
         LEFT JOIN loves l ON l.user_id = s.user_id
                          AND l.artist_norm = s.artist_norm
                          AND l.track_norm = s.track_norm
         WHERE s.user_id = $1",
    );
    // Optional clauses take the next free placeholder numbers, after
    // $1 (user) and $2 (limit).
    // Only fixed text and placeholder numbers are formatted in; user input
    // is always bound.
    let mut next = 3;
    if before.is_some() {
        sql.push_str(&format!(
            " AND (s.played_at, s.id) < (${}, ${})",
            next,
            next + 1
        ));
        next += 2;
    }
    if q.is_some() {
        sql.push_str(&format!(
            " AND (s.artist || ' ' || s.track || ' ' || coalesce(s.album, '')) ILIKE ${next} ESCAPE '\\'"
        ));
    }
    sql.push_str(" ORDER BY s.played_at DESC, s.id DESC LIMIT $2");
    let mut query = sqlx::query_as::<_, HistoryRow>(sqlx::AssertSqlSafe(sql))
        .bind(user_id)
        .bind(limit);
    if let Some((at, id)) = before {
        query = query.bind(at).bind(id);
    }
    if let Some(q) = q {
        query = query.bind(format!("%{}%", escape_like(q)));
    }
    query.fetch_all(db).await
}

/// The first page of a user's history (no search, no cursor), cached until
/// that user's next stored scrobble, love or unlove (`Caches::forget_history_head`).
/// Now playing is not part of it.
pub async fn history_head(
    db: &PgPool,
    caches: &crate::cache::Caches,
    user_id: i64,
    limit: i64,
) -> Result<std::sync::Arc<Vec<HistoryRow>>, sqlx::Error> {
    if let Some(rows) = caches.history_head(user_id).await {
        if rows.len() as i64 <= limit {
            return Ok(rows);
        }
    }
    let ticket = caches.ticket();
    let rows = history(db, user_id, None, None, limit).await?;
    caches.put_history_head(ticket, user_id, rows.clone()).await;
    Ok(std::sync::Arc::new(rows))
}
