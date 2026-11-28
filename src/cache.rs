//! In-memory caches in front of the database. Callers go through the small
//! wrappers next to the code that owns each table (`apps::resolve`,
//! `api::auth::session_user`, `web::session::lookup`, ...), never through
//! moka directly.
//!
//! A cache entry must never outlive what made it valid within this process.
//! Invalidation therefore bumps an epoch, and a loader only keeps what it
//! read if no invalidation happened since it started reading (otherwise a
//! read that raced with a revoke could re-insert the revoked entry).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use moka::future::Cache;

use crate::apps::Application;
use crate::scrobbles::HistoryRow;
use crate::users::User;

const MINUTE: Duration = Duration::from_secs(60);

/// Counters for tests and diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stats {
    /// Lookups of the `applications` table made by `apps::resolve`.
    pub apps_queries: u64,
}

struct Inner {
    /// api_key -> application. Invalidated on block (in this process).
    apps: Cache<String, Application>,
    // Account anonymisation (plan 2) must invalidate the user's cached
    // sessions here, as rename does.
    /// session_key -> (user, application the key was issued to).
    /// Invalidated on revoke and rename.
    api_sessions: Cache<String, (User, i64)>,
    /// web session id -> (user, session expiry). Invalidated on logout and rename.
    web_sessions: Cache<String, (User, DateTime<Utc>)>,
    /// user_id -> first history page (no `q`, no `before`).
    history_head: Cache<i64, Arc<Vec<HistoryRow>>>,
    /// session_key -> when `last_used_at` was last written.
    last_used_written: Cache<String, DateTime<Utc>>,
    epoch: AtomicU64,
    apps_queries: AtomicU64,
}

#[derive(Clone)]
pub struct Caches {
    inner: Arc<Inner>,
}

impl Default for Caches {
    fn default() -> Self {
        Caches {
            inner: Arc::new(Inner {
                apps: Cache::builder()
                    .max_capacity(10_000)
                    .time_to_live(10 * MINUTE)
                    .build(),
                api_sessions: Cache::builder()
                    .max_capacity(100_000)
                    .time_to_live(10 * MINUTE)
                    .support_invalidation_closures()
                    .build(),
                web_sessions: Cache::builder()
                    .max_capacity(100_000)
                    .time_to_live(Duration::from_secs(300))
                    .support_invalidation_closures()
                    .build(),
                history_head: Cache::builder().max_capacity(10_000).build(),
                last_used_written: Cache::builder()
                    .max_capacity(100_000)
                    .time_to_live(10 * MINUTE)
                    .build(),
                epoch: AtomicU64::new(0),
                apps_queries: AtomicU64::new(0),
            }),
        }
    }
}

/// Taken before reading from the database; see `Caches::keep`.
#[derive(Clone, Copy)]
pub struct Ticket(u64);

impl Caches {
    pub fn stats(&self) -> Stats {
        Stats {
            apps_queries: self.inner.apps_queries.load(Ordering::Relaxed),
        }
    }

    pub fn ticket(&self) -> Ticket {
        Ticket(self.inner.epoch.load(Ordering::SeqCst))
    }

    fn bump(&self) {
        self.inner.epoch.fetch_add(1, Ordering::SeqCst);
    }

    /// Insert, then drop the entry again if any invalidation happened since
    /// the ticket was taken.
    async fn keep<K, V>(&self, cache: &Cache<K, V>, t: Ticket, k: K, v: V)
    where
        K: std::hash::Hash + Eq + Clone + Send + Sync + 'static,
        V: Clone + Send + Sync + 'static,
    {
        cache.insert(k.clone(), v).await;
        if self.inner.epoch.load(Ordering::SeqCst) != t.0 {
            cache.invalidate(&k).await;
        }
    }

    // apps

    pub(crate) async fn app(&self, api_key: &str) -> Option<Application> {
        self.inner.apps.get(api_key).await
    }

    pub(crate) fn count_apps_query(&self) {
        self.inner.apps_queries.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) async fn put_app(&self, t: Ticket, app: Application) {
        self.keep(&self.inner.apps, t, app.api_key.clone(), app)
            .await;
    }

    pub(crate) async fn forget_app(&self, api_key: &str) {
        self.bump();
        self.inner.apps.invalidate(api_key).await;
    }

    // api sessions

    pub(crate) async fn api_session(&self, key: &str) -> Option<(User, i64)> {
        self.inner.api_sessions.get(key).await
    }

    pub(crate) async fn put_api_session(
        &self,
        t: Ticket,
        key: &str,
        user: User,
        application_id: i64,
    ) {
        self.keep(
            &self.inner.api_sessions,
            t,
            key.to_string(),
            (user, application_id),
        )
        .await;
    }

    pub(crate) async fn forget_api_session(&self, key: &str) {
        self.bump();
        self.inner.api_sessions.invalidate(key).await;
        self.inner.last_used_written.invalidate(key).await;
    }

    /// True when `last_used_at` for this key is due for a write (never
    /// written by this process, or at least a minute ago); records `now` as
    /// the time of the write.
    pub(crate) async fn last_used_due(&self, key: &str, now: DateTime<Utc>) -> bool {
        let due = match self.inner.last_used_written.get(key).await {
            Some(at) => now - at >= chrono::Duration::minutes(1),
            None => true,
        };
        if due {
            self.inner
                .last_used_written
                .insert(key.to_string(), now)
                .await;
        }
        due
    }

    // web sessions

    pub(crate) async fn web_session(&self, id: &str) -> Option<(User, DateTime<Utc>)> {
        self.inner.web_sessions.get(id).await
    }

    pub(crate) async fn put_web_session(
        &self,
        t: Ticket,
        id: &str,
        user: User,
        expires_at: DateTime<Utc>,
    ) {
        self.keep(
            &self.inner.web_sessions,
            t,
            id.to_string(),
            (user, expires_at),
        )
        .await;
    }

    pub(crate) async fn forget_web_session(&self, id: &str) {
        self.bump();
        self.inner.web_sessions.invalidate(id).await;
    }

    /// Drop every cached API and web session of one user (rename).
    pub async fn forget_user_sessions(&self, user_id: i64) {
        self.bump();
        // The predicates take effect for `get` immediately.
        let _ = self
            .inner
            .api_sessions
            .invalidate_entries_if(move |_, (u, _)| u.id == user_id);
        let _ = self
            .inner
            .web_sessions
            .invalidate_entries_if(move |_, (u, _)| u.id == user_id);
    }

    // history head

    pub(crate) async fn history_head(&self, user_id: i64) -> Option<Arc<Vec<HistoryRow>>> {
        self.inner.history_head.get(&user_id).await
    }

    pub(crate) async fn put_history_head(&self, t: Ticket, user_id: i64, rows: Vec<HistoryRow>) {
        self.keep(&self.inner.history_head, t, user_id, Arc::new(rows))
            .await;
    }

    /// Call after that user's next stored scrobble, love or unlove.
    pub async fn forget_history_head(&self, user_id: i64) {
        self.bump();
        self.inner.history_head.invalidate(&user_id).await;
    }
}
