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

/// Insert on a connection (or inside a transaction); `true` if a row was
/// inserted, `false` if the dedup key already existed.
pub async fn store_in(
    conn: &mut PgConnection,
    user_id: i64,
    app_id: Option<i64>,
    source: Source,
    s: &NewScrobble,
) -> anyhow::Result<bool> {
    let source = match source {
        Source::Api => "api",
        Source::Import => "import",
    };
    let r = sqlx::query(
        "INSERT INTO scrobbles
           (user_id, played_at, artist, track, album, album_artist, track_number,
            duration_secs, mbid, chosen_by_user, source, application_id,
            artist_norm, track_norm)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)
         ON CONFLICT (user_id, played_at, artist_norm, track_norm) DO NOTHING",
    )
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
