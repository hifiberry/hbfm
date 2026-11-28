//! Export of a user's history as JSON and CSV, streamed from the database.
//!
//! A spawned task fetches rows and sends encoded chunks through a bounded
//! channel; the response body is the receiving end. A database error
//! mid-stream ends the body with an error so the download is visibly broken
//! rather than silently truncated.

use axum::body::Body;
use bytes::Bytes;
use chrono::{DateTime, SecondsFormat, Utc};
use futures_util::TryStreamExt;
use serde_json::{json, Value};
use sqlx::PgPool;
use std::borrow::Cow;
use std::io;
use tokio::sync::mpsc::{self, Sender};
use tokio_stream::wrappers::ReceiverStream;

const CHUNK_ROWS: usize = 500;
const CHANNEL_CAPACITY: usize = 16;

type Chunk = Result<Bytes, io::Error>;

type PlayRow = (
    DateTime<Utc>,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<i32>,
    Option<i32>,
    Option<String>,
    String,
    bool,
);

const PLAYS_SQL: &str = "SELECT s.played_at, s.artist, s.track, s.album, s.album_artist,
        s.track_number, s.duration_secs, s.mbid, s.source,
        EXISTS (SELECT 1 FROM loves l WHERE l.user_id = s.user_id
                AND l.artist_norm = s.artist_norm AND l.track_norm = s.track_norm)
     FROM scrobbles s WHERE s.user_id = $1
     ORDER BY s.played_at ASC, s.id ASC";

const LOVES_SQL: &str = "SELECT artist, track, loved_at FROM loves
     WHERE user_id = $1 ORDER BY loved_at ASC, artist_norm, track_norm";

pub fn rfc3339(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// One CSV field per RFC 4180, with a leading `'` when a spreadsheet could
/// read the text as a formula.
pub fn csv_field(s: &str) -> Cow<'_, str> {
    let guard = s.starts_with(['=', '+', '-', '@', '\t', '\r']);
    let quote = s.contains(['"', ',', '\r', '\n']);
    if !guard && !quote {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len() + 3);
    if quote {
        out.push('"');
    }
    if guard {
        out.push('\'');
    }
    for c in s.chars() {
        if c == '"' && quote {
            out.push('"');
        }
        out.push(c);
    }
    if quote {
        out.push('"');
    }
    Cow::Owned(out)
}

fn log_error(e: &sqlx::Error) {
    tracing::warn!("export stopped on a database error: {e}");
}

fn body_from(
    producer: impl FnOnce(Sender<Chunk>) -> futures_util::future::BoxFuture<'static, ()>
        + Send
        + 'static,
) -> Body {
    let (tx, rx) = mpsc::channel(CHANNEL_CAPACITY);
    tokio::spawn(producer(tx));
    Body::from_stream(ReceiverStream::new(rx))
}

async fn fail(tx: &Sender<Chunk>, e: &sqlx::Error) {
    log_error(e);
    let _ = tx.send(Err(io::Error::other("export failed"))).await;
}

pub fn csv_body(pool: PgPool, user_id: i64) -> Body {
    body_from(move |tx| Box::pin(csv_task(pool, user_id, tx)))
}

async fn csv_task(pool: PgPool, user_id: i64, tx: Sender<Chunk>) {
    let header = "played_at,artist,track,album,album_artist,track_number,duration_secs,mbid,source,loved\r\n";
    if tx.send(Ok(Bytes::from(header))).await.is_err() {
        return;
    }
    let mut rows = sqlx::query_as::<_, PlayRow>(PLAYS_SQL)
        .bind(user_id)
        .fetch(&pool);
    let mut buf = String::new();
    let mut n = 0;
    loop {
        match rows.try_next().await {
            Ok(Some(r)) => {
                let opt = |v: &Option<String>| v.as_deref().map(|s| csv_field(s).into_owned());
                let num = |v: Option<i32>| v.map(|n| n.to_string()).unwrap_or_default();
                let fields = [
                    rfc3339(r.0),
                    csv_field(&r.1).into_owned(),
                    csv_field(&r.2).into_owned(),
                    opt(&r.3).unwrap_or_default(),
                    opt(&r.4).unwrap_or_default(),
                    num(r.5),
                    num(r.6),
                    opt(&r.7).unwrap_or_default(),
                    csv_field(&r.8).into_owned(),
                    r.9.to_string(),
                ];
                buf.push_str(&fields.join(","));
                buf.push_str("\r\n");
                n += 1;
                if n >= CHUNK_ROWS {
                    n = 0;
                    if tx
                        .send(Ok(Bytes::from(std::mem::take(&mut buf))))
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
            }
            Ok(None) => break,
            Err(e) => return fail(&tx, &e).await,
        }
    }
    if !buf.is_empty() {
        let _ = tx.send(Ok(Bytes::from(buf))).await;
    }
}

pub fn json_body(pool: PgPool, user_id: i64, username: String, exported_at: DateTime<Utc>) -> Body {
    body_from(move |tx| Box::pin(json_task(pool, user_id, username, exported_at, tx)))
}

fn js(v: Value) -> String {
    v.to_string()
}

async fn json_task(
    pool: PgPool,
    user_id: i64,
    username: String,
    exported_at: DateTime<Utc>,
    tx: Sender<Chunk>,
) {
    let head = format!(
        "{{\"username\":{},\"exported_at\":{},\"scrobbles\":[",
        js(json!(username)),
        js(json!(rfc3339(exported_at)))
    );
    if tx.send(Ok(Bytes::from(head))).await.is_err() {
        return;
    }
    {
        let mut rows = sqlx::query_as::<_, PlayRow>(PLAYS_SQL)
            .bind(user_id)
            .fetch(&pool);
        let mut buf = String::new();
        let (mut n, mut first) = (0, true);
        loop {
            match rows.try_next().await {
                Ok(Some(r)) => {
                    if !first {
                        buf.push(',');
                    }
                    first = false;
                    buf.push_str(&js(json!({
                        "played_at": rfc3339(r.0),
                        "artist": r.1,
                        "track": r.2,
                        "album": r.3,
                        "album_artist": r.4,
                        "track_number": r.5,
                        "duration_secs": r.6,
                        "mbid": r.7,
                        "source": r.8,
                    })));
                    n += 1;
                    if n >= CHUNK_ROWS {
                        n = 0;
                        if tx
                            .send(Ok(Bytes::from(std::mem::take(&mut buf))))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                }
                Ok(None) => break,
                Err(e) => return fail(&tx, &e).await,
            }
        }
        buf.push_str("],\"loves\":[");
        if tx.send(Ok(Bytes::from(buf))).await.is_err() {
            return;
        }
    }
    let mut rows = sqlx::query_as::<_, (String, String, DateTime<Utc>)>(LOVES_SQL)
        .bind(user_id)
        .fetch(&pool);
    let mut buf = String::new();
    let (mut n, mut first) = (0, true);
    loop {
        match rows.try_next().await {
            Ok(Some((artist, track, at))) => {
                if !first {
                    buf.push(',');
                }
                first = false;
                buf.push_str(&js(
                    json!({"artist": artist, "track": track, "loved_at": rfc3339(at)}),
                ));
                n += 1;
                if n >= CHUNK_ROWS {
                    n = 0;
                    if tx
                        .send(Ok(Bytes::from(std::mem::take(&mut buf))))
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
            }
            Ok(None) => break,
            Err(e) => return fail(&tx, &e).await,
        }
    }
    buf.push_str("]}");
    let _ = tx.send(Ok(Bytes::from(buf))).await;
}

#[cfg(test)]
mod tests {
    use super::csv_field;

    #[test]
    fn csv_field_cases() {
        assert_eq!(csv_field("plain"), "plain");
        assert_eq!(csv_field("Say \"Hi\", Bob"), "\"Say \"\"Hi\"\", Bob\"");
        assert_eq!(csv_field("=SUM(A1)"), "'=SUM(A1)");
        assert_eq!(csv_field("+1"), "'+1");
        assert_eq!(csv_field("-1"), "'-1");
        assert_eq!(csv_field("@x"), "'@x");
        assert_eq!(csv_field("\tx"), "'\tx");
        assert_eq!(csv_field("a\nb"), "\"a\nb\"");
        assert_eq!(csv_field("a\r\nb"), "\"a\r\nb\"");
        assert_eq!(csv_field("=a,b"), "\"'=a,b\"");
        assert_eq!(csv_field(""), "");
    }
}
