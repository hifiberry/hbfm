use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::Value;

const DEFAULT_ROOT: &str = "https://ws.audioscrobbler.com/2.0/";

/// One play as reported by Last.fm.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemotePlay {
    pub played_at: DateTime<Utc>,
    pub artist: String,
    pub track: String,
    pub album: Option<String>,
    pub mbid: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentPage {
    pub page: i32,
    pub total_pages: i32,
    pub plays: Vec<RemotePlay>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LovedPage {
    pub page: i32,
    pub total_pages: i32,
    /// (artist, track, loved at)
    pub loved: Vec<(String, String, DateTime<Utc>)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LastfmError {
    NotFound,
    Private,
    RateLimited,
    Temporary(String),
    Other(u16, String),
}

impl fmt::Display for LastfmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LastfmError::NotFound => write!(f, "Last.fm user not found"),
            LastfmError::Private => write!(f, "Last.fm profile is private"),
            LastfmError::RateLimited => write!(f, "Last.fm rate limit reached"),
            LastfmError::Temporary(why) => write!(f, "Last.fm temporarily unavailable: {why}"),
            LastfmError::Other(code, msg) => write!(f, "Last.fm error {code}: {msg}"),
        }
    }
}

impl std::error::Error for LastfmError {}

#[async_trait]
pub trait LastfmSource: Send + Sync {
    async fn recent(
        &self,
        user: &str,
        page: i32,
        until_uts: i64,
    ) -> Result<RecentPage, LastfmError>;
    async fn loved(&self, user: &str, page: i32) -> Result<LovedPage, LastfmError>;
}

pub struct HttpLastfm {
    client: reqwest::Client,
    api_key: String,
    root_url: String,
}

impl HttpLastfm {
    pub fn new(api_key: String, root_url: Option<String>) -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
            .expect("static reqwest client configuration is valid");
        HttpLastfm {
            client,
            api_key,
            root_url: root_url.unwrap_or_else(|| DEFAULT_ROOT.to_string()),
        }
    }

    async fn call(
        &self,
        method: &'static str,
        params: &[(&str, String)],
    ) -> Result<Value, LastfmError> {
        let mut query: Vec<(&str, String)> = vec![
            ("method", method.to_string()),
            ("limit", "200".to_string()),
            ("format", "json".to_string()),
            ("api_key", self.api_key.clone()),
        ];
        query.extend(params.iter().map(|(k, v)| (*k, v.clone())));
        let result = self.fetch(&query).await;
        if let Err(e) = &result {
            // Never log the URL (it carries the key) or what the user played.
            let kind = match e {
                LastfmError::NotFound => "not_found",
                LastfmError::Private => "private",
                LastfmError::RateLimited => "rate_limited",
                LastfmError::Temporary(_) => "temporary",
                LastfmError::Other(..) => "other",
            };
            tracing::warn!(method, kind, "Last.fm request failed");
        }
        result
    }

    async fn fetch(&self, query: &[(&str, String)]) -> Result<Value, LastfmError> {
        let response = self
            .client
            .get(&self.root_url)
            .query(query)
            .send()
            .await
            .map_err(|e| LastfmError::Temporary(e.without_url().to_string()))?;
        let status = response.status().as_u16();
        let body = response
            .bytes()
            .await
            .map_err(|e| LastfmError::Temporary(e.without_url().to_string()))?;
        let parsed: Option<Value> = serde_json::from_slice(&body).ok();
        if let Some(code) = parsed.as_ref().and_then(|v| v.get("error")).and_then(num) {
            let message = parsed
                .as_ref()
                .and_then(|v| v.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            return Err(map_error(code, message));
        }
        match status {
            429 => return Err(LastfmError::RateLimited),
            500..=599 => return Err(LastfmError::Temporary(format!("HTTP {status}"))),
            200..=299 => {}
            other => return Err(LastfmError::Other(other, format!("HTTP {other}"))),
        }
        parsed.ok_or_else(|| LastfmError::Temporary("unparsable response body".to_string()))
    }
}

impl fmt::Debug for HttpLastfm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpLastfm")
            .field("root_url", &self.root_url)
            .field("api_key", &"<redacted>")
            .finish()
    }
}

fn map_error(code: i64, message: String) -> LastfmError {
    match code {
        6 if message.to_lowercase().contains("user not found") => LastfmError::NotFound,
        17 => LastfmError::Private,
        29 => LastfmError::RateLimited,
        8 | 11 | 16 => LastfmError::Temporary(format!("Last.fm error {code}")),
        other => LastfmError::Other(other.clamp(0, u16::MAX as i64) as u16, message),
    }
}

#[async_trait]
impl LastfmSource for HttpLastfm {
    async fn recent(
        &self,
        user: &str,
        page: i32,
        until_uts: i64,
    ) -> Result<RecentPage, LastfmError> {
        let body = self
            .call(
                "user.getrecenttracks",
                &[
                    ("user", user.to_string()),
                    ("page", page.to_string()),
                    ("to", until_uts.to_string()),
                ],
            )
            .await?;
        parse_recent(&body, page)
    }

    async fn loved(&self, user: &str, page: i32) -> Result<LovedPage, LastfmError> {
        let body = self
            .call(
                "user.getlovedtracks",
                &[("user", user.to_string()), ("page", page.to_string())],
            )
            .await?;
        parse_loved(&body, page)
    }
}

/// A JSON number or numeric string.
fn num(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn entries(container: &Value) -> Vec<&Value> {
    match container.get("track") {
        Some(Value::Array(a)) => a.iter().collect(),
        Some(v @ Value::Object(_)) => vec![v],
        _ => Vec::new(),
    }
}

fn header(container: &Value, page: i32) -> (i32, i32) {
    let attr = container.get("@attr");
    let get = |k: &str| {
        attr.and_then(|a| a.get(k))
            .and_then(num)
            .and_then(|n| i32::try_from(n).ok())
    };
    (get("page").unwrap_or(page), get("totalPages").unwrap_or(0))
}

/// A non-empty string field. PostgreSQL text cannot hold U+0000, so it is
/// dropped first (as the API does), then the value is trimmed.
fn text(v: Option<&Value>) -> Option<String> {
    let s = v?.as_str()?.replace('\0', "");
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_string())
}

fn uts(entry: &Value) -> Option<DateTime<Utc>> {
    let secs = entry.get("date")?.get("uts").and_then(num)?;
    DateTime::from_timestamp(secs, 0)
}

fn unexpected(what: &str) -> LastfmError {
    LastfmError::Temporary(format!("unexpected response shape: {what}"))
}

fn parse_recent(body: &Value, page: i32) -> Result<RecentPage, LastfmError> {
    let container = body
        .get("recenttracks")
        .ok_or_else(|| unexpected("no recenttracks"))?;
    let (page, total_pages) = header(container, page);
    let mut plays = Vec::new();
    for entry in entries(container) {
        let nowplaying = entry
            .get("@attr")
            .and_then(|a| a.get("nowplaying"))
            .is_some_and(|v| v.as_str() == Some("true") || v.as_bool() == Some(true));
        if nowplaying {
            continue;
        }
        let Some(played_at) = uts(entry) else {
            continue;
        };
        let (Some(artist), Some(track)) = (
            text(entry.get("artist").and_then(|a| a.get("#text"))),
            text(entry.get("name")),
        ) else {
            continue;
        };
        plays.push(RemotePlay {
            played_at,
            artist,
            track,
            album: text(entry.get("album").and_then(|a| a.get("#text"))),
            mbid: text(entry.get("mbid")),
        });
    }
    Ok(RecentPage {
        page,
        total_pages,
        plays,
    })
}

fn parse_loved(body: &Value, page: i32) -> Result<LovedPage, LastfmError> {
    let container = body
        .get("lovedtracks")
        .ok_or_else(|| unexpected("no lovedtracks"))?;
    let (page, total_pages) = header(container, page);
    let mut loved = Vec::new();
    for entry in entries(container) {
        let Some(at) = uts(entry) else { continue };
        let (Some(artist), Some(track)) = (
            text(entry.get("artist").and_then(|a| a.get("name"))),
            text(entry.get("name")),
        ) else {
            continue;
        };
        loved.push((artist, track, at));
    }
    Ok(LovedPage {
        page,
        total_pages,
        loved,
    })
}
