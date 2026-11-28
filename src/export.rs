//! Export of a user's history as JSON and CSV, streamed from the database.
//!
//! A spawned task fetches rows and sends encoded chunks through a bounded
//! channel; the response body is the receiving end. A database error
//! mid-stream ends the body with an error so the download is visibly broken
//! rather than silently truncated.
//!
//! Each export holds a pooled database connection for as long as the
//! download runs, so [`ExportSlots`] caps how many run at once: globally and
//! one per user. The slot is held by the spawned task and freed when the
//! task ends, which is also when the client goes away (the next send fails).

use axum::body::Body;
use bytes::Bytes;
use chrono::{DateTime, SecondsFormat, Utc};
use futures_util::{Stream, TryStreamExt};
use serde_json::{json, Value};
use sqlx::PgPool;
use std::borrow::Cow;
use std::collections::HashSet;
use std::io;
use std::sync::{Arc, Mutex};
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

/// Exports running at the same time, across all users.
pub const MAX_EXPORTS: usize = 2;

/// The users with an export running; at most `max` at once, one each.
#[derive(Clone)]
pub struct ExportSlots {
    running: Arc<Mutex<HashSet<i64>>>,
    max: usize,
}

impl Default for ExportSlots {
    fn default() -> Self {
        ExportSlots::new(MAX_EXPORTS)
    }
}

impl ExportSlots {
    pub fn new(max: usize) -> ExportSlots {
        ExportSlots {
            running: Arc::default(),
            max,
        }
    }

    /// A slot for `user_id`, or `None` when this user already has an export
    /// running or all slots are taken.
    pub fn try_acquire(&self, user_id: i64) -> Option<ExportPermit> {
        let mut running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        if running.len() >= self.max || !running.insert(user_id) {
            return None;
        }
        Some(ExportPermit {
            slots: self.clone(),
            user_id,
        })
    }
}

/// A taken export slot; dropping it frees the slot.
pub struct ExportPermit {
    slots: ExportSlots,
    user_id: i64,
}

impl Drop for ExportPermit {
    fn drop(&mut self) {
        let mut running = self.slots.running.lock().unwrap_or_else(|e| e.into_inner());
        running.remove(&self.user_id);
    }
}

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

/// Spawn `producer` and stream what it sends. `permit` is held by the task
/// until the producer is done (finished, failed, or the receiver went away)
/// and dropped before the channel closes, so a client that has read the
/// whole body can start the next export at once.
fn body_from<P: Send + 'static>(
    permit: P,
    producer: impl FnOnce(Sender<Chunk>) -> futures_util::future::BoxFuture<'static, ()>
        + Send
        + 'static,
) -> Body {
    let (tx, rx) = mpsc::channel(CHANNEL_CAPACITY);
    tokio::spawn(async move {
        producer(tx.clone()).await;
        drop(permit);
        drop(tx);
    });
    Body::from_stream(ReceiverStream::new(rx))
}

async fn fail(tx: &Sender<Chunk>, e: &sqlx::Error) {
    log_error(e);
    let _ = tx.send(Err(io::Error::other("export failed"))).await;
}

/// Encode rows into chunks of up to `CHUNK_ROWS` rows and send them. `encode`
/// gets the row and whether it is the first one of this list. On a database
/// error the error is logged, the body is ended with an error and `Err` is
/// returned; `Err` is also returned when the receiver has gone away.
async fn pump<R>(
    mut rows: impl Stream<Item = Result<R, sqlx::Error>> + Unpin,
    encode: impl Fn(&R, bool) -> String,
    tx: &Sender<Chunk>,
) -> Result<(), ()> {
    let mut buf = String::new();
    let (mut n, mut first) = (0, true);
    loop {
        match rows.try_next().await {
            Ok(Some(r)) => {
                buf.push_str(&encode(&r, first));
                first = false;
                n += 1;
                if n >= CHUNK_ROWS {
                    n = 0;
                    let chunk = Bytes::from(std::mem::take(&mut buf));
                    tx.send(Ok(chunk)).await.map_err(|_| ())?;
                }
            }
            Ok(None) => break,
            Err(e) => {
                fail(tx, &e).await;
                return Err(());
            }
        }
    }
    if !buf.is_empty() {
        tx.send(Ok(Bytes::from(buf))).await.map_err(|_| ())?;
    }
    Ok(())
}

async fn send_text(tx: &Sender<Chunk>, s: String) -> Result<(), ()> {
    tx.send(Ok(Bytes::from(s))).await.map_err(|_| ())
}

pub fn csv_body(permit: ExportPermit, pool: PgPool, user_id: i64) -> Body {
    body_from(permit, move |tx| {
        Box::pin(async move {
            let _ = csv_task(pool, user_id, &tx).await;
        })
    })
}

async fn csv_task(pool: PgPool, user_id: i64, tx: &Sender<Chunk>) -> Result<(), ()> {
    send_text(
        tx,
        "played_at,artist,track,album,album_artist,track_number,duration_secs,mbid,source,loved\r\n"
            .into(),
    )
    .await?;
    let rows = sqlx::query_as::<_, PlayRow>(PLAYS_SQL)
        .bind(user_id)
        .fetch(&pool);
    pump(
        rows,
        |r, _| {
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
            fields.join(",") + "\r\n"
        },
        tx,
    )
    .await
}

pub fn json_body(
    permit: ExportPermit,
    pool: PgPool,
    user_id: i64,
    username: String,
    exported_at: DateTime<Utc>,
) -> Body {
    body_from(permit, move |tx| {
        Box::pin(async move {
            let _ = json_task(pool, user_id, username, exported_at, &tx).await;
        })
    })
}

fn js(v: Value) -> String {
    v.to_string()
}

fn sep(first: bool) -> &'static str {
    if first {
        ""
    } else {
        ","
    }
}

async fn json_task(
    pool: PgPool,
    user_id: i64,
    username: String,
    exported_at: DateTime<Utc>,
    tx: &Sender<Chunk>,
) -> Result<(), ()> {
    send_text(
        tx,
        format!(
            "{{\"username\":{},\"exported_at\":{},\"scrobbles\":[",
            js(json!(username)),
            js(json!(rfc3339(exported_at)))
        ),
    )
    .await?;
    let plays = sqlx::query_as::<_, PlayRow>(PLAYS_SQL)
        .bind(user_id)
        .fetch(&pool);
    pump(
        plays,
        |r, first| {
            let v = json!({
                "played_at": rfc3339(r.0),
                "artist": r.1,
                "track": r.2,
                "album": r.3,
                "album_artist": r.4,
                "track_number": r.5,
                "duration_secs": r.6,
                "mbid": r.7,
                "source": r.8,
            });
            format!("{}{v}", sep(first))
        },
        tx,
    )
    .await?;
    send_text(tx, "],\"loves\":[".into()).await?;
    let loves = sqlx::query_as::<_, (String, String, DateTime<Utc>)>(LOVES_SQL)
        .bind(user_id)
        .fetch(&pool);
    pump(
        loves,
        |(artist, track, at), first| {
            let v = json!({"artist": artist, "track": track, "loved_at": rfc3339(*at)});
            format!("{}{v}", sep(first))
        },
        tx,
    )
    .await?;
    send_text(tx, "]}".into()).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::stream;
    use http_body_util::BodyExt;

    async fn collect_pumped(items: Vec<Result<u32, sqlx::Error>>) -> Result<Bytes, axum::Error> {
        let body = body_from((), move |tx| {
            Box::pin(async move {
                let _ = pump(stream::iter(items), |n, _| format!("{n}\n"), &tx).await;
            })
        });
        body.collect().await.map(|c| c.to_bytes())
    }

    #[tokio::test]
    async fn pump_sends_all_rows() {
        let items = (0..1200).map(Ok).collect();
        let out = collect_pumped(items).await.unwrap();
        assert_eq!(out.iter().filter(|b| **b == b'\n').count(), 1200);
    }

    #[tokio::test]
    async fn error_after_first_chunk_breaks_the_body() {
        let mut items: Vec<_> = (0..CHUNK_ROWS as u32 + 10).map(Ok).collect();
        items.push(Err(sqlx::Error::PoolClosed));
        assert!(collect_pumped(items).await.is_err());
    }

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
