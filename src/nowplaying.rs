//! In-memory "now playing" state, one entry per user.

use chrono::{DateTime, Duration, Utc};
use moka::future::Cache;

/// Bound on memory; expiry is decided by `expires` and the caller's clock.
const MAX_ENTRIES: u64 = 100_000;

/// How long an entry lasts when the client sent no duration.
pub const DEFAULT_DURATION: Duration = Duration::minutes(10);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NowPlayingEntry {
    pub artist: String,
    pub track: String,
    pub album: Option<String>,
    pub started: DateTime<Utc>,
    pub expires: DateTime<Utc>,
}

#[derive(Clone)]
pub struct NowPlaying {
    cache: Cache<i64, NowPlayingEntry>,
}

impl Default for NowPlaying {
    fn default() -> Self {
        NowPlaying {
            cache: Cache::new(MAX_ENTRIES),
        }
    }
}

impl NowPlaying {
    pub async fn set(&self, user_id: i64, entry: NowPlayingEntry) {
        self.cache.insert(user_id, entry).await;
    }

    /// The user's entry, unless it is past `expires` at `now`.
    pub async fn get(&self, user_id: i64, now: DateTime<Utc>) -> Option<NowPlayingEntry> {
        self.cache.get(&user_id).await.filter(|e| e.expires > now)
    }

    pub async fn clear(&self, user_id: i64) {
        self.cache.invalidate(&user_id).await;
    }
}
