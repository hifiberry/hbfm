//! `track.*` methods.

use chrono::{DateTime, Duration, Utc};

use super::auth::session_user;
use super::response::{ApiError, Node};
use super::{db_error, Call, MethodResult, Params};
use crate::normalise::normalise;
use crate::nowplaying::{NowPlayingEntry, DEFAULT_DURATION};
use crate::scrobbles::{self, NewScrobble, Source, Verdict};
use crate::users::User;

/// Longest now-playing duration honoured (24 h); beyond it the default applies.
const MAX_DURATION_SECS: i64 = 86_400;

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
pub(super) fn field(p: &Params, name: &str, idx: Option<usize>) -> Option<String> {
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

/// The text nodes shared by a scrobble entry and a now-playing reply; a
/// scrobble also carries its `timestamp`.
fn entry_node(name: &str, s: &NewScrobble, timestamp: Option<i64>, code: u8) -> Node {
    let mut nodes = vec![
        Node::text("track", s.track.as_str()).attr("corrected", "0"),
        Node::text("artist", s.artist.as_str()).attr("corrected", "0"),
        Node::text("album", s.album.as_deref().unwrap_or("")).attr("corrected", "0"),
        Node::text("albumArtist", s.album_artist.as_deref().unwrap_or("")).attr("corrected", "0"),
    ];
    if let Some(t) = timestamp {
        nodes.push(Node::text("timestamp", t.to_string()));
    }
    nodes.push(Node::text("ignoredMessage", ignored_message(code)).attr("code", code.to_string()));
    Node::elem(name, nodes)
}

fn scrobble_node(e: &Entry, verdict: Verdict) -> Node {
    let code = match verdict {
        Verdict::Accept => 0,
        Verdict::Ignore(c) => c,
    };
    entry_node("scrobble", &e.scrobble, Some(e.timestamp), code)
}

pub async fn scrobble(call: &Call<'_>) -> MethodResult {
    let sk = call.params.get("sk").unwrap_or("");
    let user = session_user(call.state, sk, call.app.id).await?;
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
    if accepted > 0 {
        call.state.caches.forget_history_head(user.id).await;
    }

    // A scrobble of what the user is playing ends the now-playing state.
    if let Some(np) = call.state.now_playing.get(user.id, now).await {
        let (artist, track) = (normalise(&np.artist), normalise(&np.track));
        let played = entries.iter().any(|e| {
            scrobbles::validate(&e.scrobble, now, Source::Api) == Verdict::Accept
                && normalise(&e.scrobble.artist) == artist
                && normalise(&e.scrobble.track) == track
        });
        if played {
            call.state.now_playing.clear(user.id).await;
        }
    }

    Ok(Node::elem("scrobbles", nodes)
        .attr("accepted", accepted.to_string())
        .attr("ignored", ignored.to_string()))
}

/// `artist` and `track` of a single-form call; both must be non-empty.
fn artist_and_track(p: &Params) -> Result<(String, String), ApiError> {
    let get = |name| field(p, name, None).filter(|v| !v.is_empty());
    match (get("artist"), get("track")) {
        (Some(a), Some(t)) => Ok((a, t)),
        _ => Err(invalid("artist and track are required")),
    }
}

pub async fn update_now_playing(call: &Call<'_>) -> MethodResult {
    let sk = call.params.get("sk").unwrap_or("");
    let user = session_user(call.state, sk, call.app.id).await?;
    let p = &call.params;
    let (artist, track) = artist_and_track(p)?;
    let non_empty = |name| field(p, name, None).filter(|v| !v.is_empty());
    let now = call.state.clock.now();
    let duration = non_empty("duration")
        .and_then(|d| d.parse::<i64>().ok())
        .filter(|d| (1..=MAX_DURATION_SECS).contains(d))
        .and_then(Duration::try_seconds)
        .unwrap_or(DEFAULT_DURATION);
    let shown = NewScrobble {
        played_at: now,
        artist,
        track,
        album: non_empty("album"),
        album_artist: non_empty("albumArtist"),
        track_number: None,
        duration_secs: None,
        mbid: None,
        chosen_by_user: true,
    };
    call.state
        .now_playing
        .set(
            user.id,
            NowPlayingEntry {
                artist: shown.artist.clone(),
                track: shown.track.clone(),
                album: shown.album.clone(),
                started: now,
                expires: now
                    .checked_add_signed(duration)
                    .unwrap_or(now + DEFAULT_DURATION),
            },
        )
        .await;
    Ok(entry_node("nowplaying", &shown, None, 0))
}

pub async fn love(call: &Call<'_>) -> MethodResult {
    let sk = call.params.get("sk").unwrap_or("");
    let user = session_user(call.state, sk, call.app.id).await?;
    let (artist, track) = artist_and_track(&call.params)?;
    scrobbles::love(
        &call.state.db,
        user.id,
        &artist,
        &track,
        call.state.clock.now(),
    )
    .await
    .map_err(db_error)?;
    call.state.caches.forget_history_head(user.id).await;
    Ok(Node::elem("lfm-empty", vec![]))
}

pub async fn unlove(call: &Call<'_>) -> MethodResult {
    let sk = call.params.get("sk").unwrap_or("");
    let user = session_user(call.state, sk, call.app.id).await?;
    let (artist, track) = artist_and_track(&call.params)?;
    scrobbles::unlove(&call.state.db, user.id, &artist, &track)
        .await
        .map_err(db_error)?;
    call.state.caches.forget_history_head(user.id).await;
    Ok(Node::elem("lfm-empty", vec![]))
}

/// Percent-encode one URL path component.
pub(super) fn url_component(s: &str) -> String {
    form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

/// The user whose own figures a getInfo call may show: the session's user.
/// An invalid `sk` is error 9. `username` / `user` only confirm that user;
/// naming anyone else (or naming someone without `sk`) gives no user, so
/// one user's listening is never shown to another.
pub(super) async fn info_user(call: &Call<'_>) -> Result<Option<User>, ApiError> {
    let p = &call.params;
    let Some(sk) = p.get("sk") else {
        return Ok(None);
    };
    let user = session_user(call.state, sk, call.app.id).await?;
    let named = ["username", "user"]
        .into_iter()
        .find_map(|n| p.get(n))
        .map(|v| v.replace('\0', ""));
    match named {
        Some(name) if !name.trim().eq_ignore_ascii_case(&user.username) => Ok(None),
        _ => Ok(Some(user)),
    }
}

pub async fn get_info(call: &Call<'_>) -> MethodResult {
    let missing = |what: &str| {
        ApiError::with_message(
            6,
            format!("Invalid parameters - Your request is missing a required parameter: {what}"),
        )
    };
    let get = |name| field(&call.params, name, None).filter(|v| !v.is_empty());
    let artist = get("artist").ok_or_else(|| missing("artist"))?;
    let track = get("track").ok_or_else(|| missing("track"))?;
    let user = info_user(call).await?;
    let (artist_norm, track_norm) = (normalise(&artist), normalise(&track));
    let db = &call.state.db;
    let not_found = || ApiError::with_message(6, "Track not found");
    let scrobbled = scrobbles::latest_track_names(db, &artist_norm, &track_norm)
        .await
        .map_err(db_error)?;
    let (artist_name, track_name, counts) = match (scrobbled, &user) {
        (Some((a, t)), _) => {
            let counts =
                scrobbles::track_counts(db, &artist_norm, &track_norm, user.as_ref().map(|u| u.id))
                    .await
                    .map_err(db_error)?;
            (a, t, counts)
        }
        // Loved but not yet scrobbled: known to the user who loved it.
        (None, Some(u)) => {
            let (a, t) = scrobbles::loved_names(db, u.id, &artist_norm, &track_norm)
                .await
                .map_err(db_error)?
                .ok_or_else(not_found)?;
            let counts = scrobbles::Counts {
                listeners: 0,
                playcount: 0,
                user_playcount: Some(0),
            };
            (a, t, counts)
        }
        (None, None) => return Err(not_found()),
    };
    let base = call.state.config.base_url.trim_end_matches('/');
    let artist_url = format!("{base}/music/{}", url_component(&artist_name));
    let mut nodes = vec![
        Node::text("name", track_name.as_str()),
        Node::text("mbid", ""),
        Node::text(
            "url",
            format!("{artist_url}/_/{}", url_component(&track_name)),
        ),
        Node::text("duration", "0"),
        Node::text("listeners", counts.listeners.to_string()),
        Node::text("playcount", counts.playcount.to_string()),
        Node::elem(
            "artist",
            vec![
                Node::text("name", artist_name.as_str()),
                Node::text("mbid", ""),
                Node::text("url", artist_url.as_str()),
            ],
        ),
        Node::elem("toptags", vec![]),
    ];
    if let (Some(u), Some(n)) = (&user, counts.user_playcount) {
        let loved = scrobbles::is_loved(db, u.id, &artist_norm, &track_norm)
            .await
            .map_err(db_error)?;
        nodes.push(Node::text("userplaycount", n.to_string()));
        nodes.push(Node::text("userloved", if loved { "1" } else { "0" }));
    }
    Ok(Node::elem("track", nodes))
}
