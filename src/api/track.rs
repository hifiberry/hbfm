//! `track.*` methods.

use chrono::{DateTime, Utc};

use super::auth::session_user;
use super::response::{ApiError, Node};
use super::{Call, MethodResult, Params};
use crate::scrobbles::{self, NewScrobble, Source, Verdict};

/// Most scrobbles accepted in one request.
const MAX_BATCH: usize = 50;

fn invalid(msg: &str) -> ApiError {
    ApiError::with_message(6, format!("Invalid parameters - {msg}"))
}

/// One submitted entry: the scrobble and the timestamp as submitted.
struct Entry {
    scrobble: NewScrobble,
    timestamp: i64,
}

/// The value of `name` (single form) or `name[i]` (batch form), without
/// NULs, trimmed.
fn field(p: &Params, name: &str, idx: Option<usize>) -> Option<String> {
    let v = match idx {
        None => p.get(name),
        Some(i) => p.get(&format!("{name}[{i}]")),
    };
    // PostgreSQL text cannot hold U+0000, so drop it before anything else.
    v.map(|v| v.replace('\0', "").trim().to_string())
}

const FIELDS: &[&str] = &[
    "artist",
    "track",
    "timestamp",
    "album",
    "albumArtist",
    "trackNumber",
    "duration",
    "mbid",
    "chosenByUser",
];

/// Which entries the request carries: `[None]` for the single form,
/// `[Some(0), …]` for the batch form.
fn entry_indices(p: &Params) -> Result<Vec<Option<usize>>, ApiError> {
    let mut single = false;
    let mut indices = std::collections::BTreeSet::new();
    for (k, _) in p.iter() {
        if FIELDS.contains(&k) {
            single = true;
        } else if let Some((name, rest)) = k.split_once('[') {
            if !FIELDS.contains(&name) {
                continue;
            }
            let idx = rest
                .strip_suffix(']')
                .filter(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|d| d.parse::<usize>().ok())
                .filter(|i| *i < MAX_BATCH)
                .ok_or_else(|| invalid("batch index out of range"))?;
            indices.insert(idx);
        }
    }
    match (single, indices.len()) {
        (true, 0) => Ok(vec![None]),
        (false, 0) => Err(invalid("no scrobbles submitted")),
        (true, _) => Err(invalid("single and batch forms cannot be mixed")),
        (false, n) => {
            if indices.iter().copied().eq(0..n) {
                Ok((0..n).map(Some).collect())
            } else {
                Err(invalid("batch indices must be consecutive from 0"))
            }
        }
    }
}

fn parse_entry(p: &Params, idx: Option<usize>) -> Result<Entry, ApiError> {
    let non_empty = |name| field(p, name, idx).filter(|v| !v.is_empty());
    let timestamp: i64 = field(p, "timestamp", idx)
        .and_then(|t| t.parse().ok())
        .ok_or_else(|| invalid("timestamp missing or not an integer"))?;
    let played_at = DateTime::<Utc>::from_timestamp(timestamp, 0)
        .ok_or_else(|| invalid("timestamp out of range"))?;
    let number = |name| non_empty(name).and_then(|v| v.parse::<i32>().ok());
    Ok(Entry {
        scrobble: NewScrobble {
            played_at,
            artist: field(p, "artist", idx).unwrap_or_default(),
            track: field(p, "track", idx).unwrap_or_default(),
            album: non_empty("album"),
            album_artist: non_empty("albumArtist"),
            track_number: number("trackNumber"),
            duration_secs: number("duration"),
            mbid: non_empty("mbid"),
            chosen_by_user: field(p, "chosenByUser", idx).as_deref() != Some("0"),
        },
        timestamp,
    })
}

fn ignored_message(code: u8) -> &'static str {
    match code {
        1 => "Artist name failed filter",
        2 => "Track name failed filter",
        3 => "Timestamp too old",
        4 => "Timestamp too new",
        _ => "",
    }
}

fn scrobble_node(e: &Entry, verdict: Verdict) -> Node {
    let s = &e.scrobble;
    let code = match verdict {
        Verdict::Accept => 0,
        Verdict::Ignore(c) => c,
    };
    Node::elem(
        "scrobble",
        vec![
            Node::text("track", s.track.as_str()).attr("corrected", "0"),
            Node::text("artist", s.artist.as_str()).attr("corrected", "0"),
            Node::text("album", s.album.as_deref().unwrap_or("")).attr("corrected", "0"),
            Node::text("albumArtist", s.album_artist.as_deref().unwrap_or(""))
                .attr("corrected", "0"),
            Node::text("timestamp", e.timestamp.to_string()),
            Node::text("ignoredMessage", ignored_message(code)).attr("code", code.to_string()),
        ],
    )
}

fn db_error(e: impl std::fmt::Display) -> ApiError {
    tracing::warn!("database error in track.scrobble: {e}");
    ApiError::new(8)
}

pub async fn scrobble(call: &Call<'_>) -> MethodResult {
    let sk = call.params.get("sk").unwrap_or("");
    let user = session_user(call.state, sk).await?;
    let entries = entry_indices(&call.params)?
        .into_iter()
        .map(|i| parse_entry(&call.params, i))
        .collect::<Result<Vec<_>, _>>()?;

    let now = call.state.clock.now();
    let mut tx = call.state.db.begin().await.map_err(db_error)?;
    let mut nodes = Vec::with_capacity(entries.len());
    let (mut accepted, mut ignored) = (0, 0);
    for e in &entries {
        let verdict = scrobbles::validate(&e.scrobble, now, Source::Api);
        if verdict == Verdict::Accept {
            scrobbles::store_in(
                &mut tx,
                user.id,
                Some(call.app.id),
                Source::Api,
                &e.scrobble,
            )
            .await
            .map_err(db_error)?;
            accepted += 1;
        } else {
            ignored += 1;
        }
        nodes.push(scrobble_node(e, verdict));
    }
    tx.commit().await.map_err(db_error)?;

    Ok(Node::elem("scrobbles", nodes)
        .attr("accepted", accepted.to_string())
        .attr("ignored", ignored.to_string()))
}
