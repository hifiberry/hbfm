//! Importing a user's Last.fm history: a job table and a worker.
//!
//! A job pages through `user.getRecentTracks` from the oldest page to the
//! newest, with `to` pinned at the job's start so that plays arriving
//! meanwhile do not shift the pages, then through `user.getLovedTracks`.
//! Progress is committed per page, so a restart resumes from the last
//! completed page.
//!
//! A step claims a job with `FOR UPDATE SKIP LOCKED` and a short lease
//! (`retry_at`), fetches without holding any lock, then re-checks under a
//! row lock that the job is still the one it fetched for (same status,
//! phase and page) before writing anything. A job cancelled or restarted
//! meanwhile therefore gets no rows from the fetch that was in flight.
//!
//! Nothing here logs the Last.fm username or any play.

use std::fmt;
use std::sync::Arc;
use std::time::Duration as StdDuration;

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use sqlx::{PgConnection, PgPool};
use tokio::sync::Mutex;
use tokio::time::{Interval, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

use crate::lastfm::{LastfmError, LastfmSource, LovedPage, RecentPage};
use crate::scrobbles::{self, NewScrobble, Source, Verdict};
use crate::state::{AppState, Clock};

/// Minimum spacing of Last.fm requests made by one worker (5 per second).
const MIN_REQUEST_INTERVAL: StdDuration = StdDuration::from_millis(200);
/// Pause of the worker when no job is due.
const IDLE_SLEEP: StdDuration = StdDuration::from_secs(2);
/// How long a claimed job is hidden from other workers while its page is
/// fetched. Longer than a Last.fm request can take (its timeout is 20 s).
const LEASE_SECS: i64 = 120;
/// Consecutive temporary failures after which a job is failed.
const MAX_ATTEMPTS: i32 = 6;
const BACKOFF_BASE_SECS: i64 = 30;
const RATE_LIMIT_WAIT_SECS: i64 = 60;

const MSG_TEMPORARY: &str = "Last.fm kept failing; try again later.";
const MSG_PRIVATE: &str =
    "This Last.fm profile is private. Make it public on Last.fm, import, then make it private again.";
const MSG_NOT_FOUND: &str = "There is no Last.fm user with that name.";
const MSG_STORE: &str = "This import could not be stored; try again later.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportError {
    BadUsername,
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ImportError::BadUsername => write!(f, "not a valid Last.fm username"),
        }
    }
}

impl std::error::Error for ImportError {}

/// Last.fm's username rule: `^[A-Za-z0-9_-]{2,15}$`.
fn valid_username(name: &str) -> bool {
    (2..=15).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Queue an import of `lastfm_username` for the user, replacing (and
/// resetting) any earlier job of theirs. Plays imported before stay.
pub async fn start(
    db: &PgPool,
    clock: &dyn Clock,
    user_id: i64,
    lastfm_username: &str,
) -> anyhow::Result<()> {
    let name = lastfm_username.trim();
    if !valid_username(name) {
        return Err(ImportError::BadUsername.into());
    }
    let now = clock.now();
    sqlx::query(
        "INSERT INTO import_jobs
           (user_id, lastfm_username, status, phase, until_uts, created_at, updated_at)
         VALUES ($1, $2, 'queued', 'recent', $3, $4, $4)
         ON CONFLICT (user_id) DO UPDATE SET
           lastfm_username = EXCLUDED.lastfm_username,
           status = 'queued', phase = 'recent', until_uts = EXCLUDED.until_uts,
           total_pages = NULL, next_page = NULL, pages_done = 0, imported = 0,
           attempts = 0, retry_at = NULL, error = NULL,
           updated_at = EXCLUDED.updated_at",
    )
    .bind(user_id)
    .bind(name)
    .bind(now.timestamp())
    .bind(now)
    .execute(db)
    .await?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct JobStatus {
    pub status: String,
    pub lastfm_username: Option<String>,
    /// Pages of plays done (loved-track pages are not counted).
    pub pages_done: i32,
    /// Pages of plays in total, once known.
    pub total_pages: Option<i32>,
    /// Plays actually stored (after deduplication).
    pub imported: i32,
    pub error: Option<String>,
}

pub async fn status(db: &PgPool, user_id: i64) -> Result<Option<JobStatus>, sqlx::Error> {
    sqlx::query_as(
        "SELECT status, lastfm_username, pages_done, total_pages, imported, error
         FROM import_jobs WHERE user_id = $1",
    )
    .bind(user_id)
    .fetch_optional(db)
    .await
}

/// A job as claimed by a step; the re-check before writing compares
/// against these values.
#[derive(Debug, Clone, sqlx::FromRow)]
struct Claimed {
    id: i64,
    user_id: i64,
    lastfm_username: String,
    phase: String,
    until_uts: Option<i64>,
    total_pages: Option<i32>,
    next_page: Option<i32>,
    attempts: i32,
}

enum Fetched {
    /// Page 1 of the plays, fetched only to learn the number of pages.
    Total(i32),
    Recent(RecentPage),
    Loved(LovedPage),
}

async fn claim(db: &PgPool, now: DateTime<Utc>) -> Result<Option<Claimed>, sqlx::Error> {
    sqlx::query_as(
        "UPDATE import_jobs SET status = 'running', retry_at = $2, updated_at = $1
         WHERE id = (
           SELECT id FROM import_jobs
           WHERE status IN ('queued', 'running')
             AND lastfm_username IS NOT NULL
             AND (retry_at IS NULL OR retry_at <= $1)
           ORDER BY updated_at, id
           LIMIT 1
           FOR UPDATE SKIP LOCKED)
         RETURNING id, user_id, lastfm_username, phase, until_uts, total_pages,
                   next_page, attempts",
    )
    .bind(now)
    .bind(now + Duration::seconds(LEASE_SECS))
    .fetch_optional(db)
    .await
}

/// Lock the job row and check it is still the job that was claimed.
async fn still_current(conn: &mut PgConnection, job: &Claimed) -> Result<bool, sqlx::Error> {
    let row: Option<(i64,)> = sqlx::query_as(
        "SELECT id FROM import_jobs
         WHERE id = $1 AND status = 'running' AND phase = $2
           AND lastfm_username = $3
           AND until_uts IS NOT DISTINCT FROM $4
           AND total_pages IS NOT DISTINCT FROM $5
           AND next_page IS NOT DISTINCT FROM $6
         FOR UPDATE",
    )
    .bind(job.id)
    .bind(&job.phase)
    .bind(&job.lastfm_username)
    .bind(job.until_uts)
    .bind(job.total_pages)
    .bind(job.next_page)
    .fetch_optional(conn)
    .await?;
    Ok(row.is_some())
}

async fn fetch(
    lastfm: &dyn LastfmSource,
    job: &Claimed,
    until_uts: i64,
) -> Result<Fetched, LastfmError> {
    let user = job.lastfm_username.as_str();
    match (job.phase.as_str(), job.total_pages) {
        ("recent", None) => {
            // Only the page count is used; page 1 (the newest) is fetched
            // again, last, so the plays are stored oldest page first.
            let page = lastfm.recent(user, 1, until_uts).await?;
            if page.total_pages <= 0 && !page.plays.is_empty() {
                return Err(LastfmError::Temporary(
                    "recent tracks without a page count".to_string(),
                ));
            }
            Ok(Fetched::Total(page.total_pages.max(0)))
        }
        ("recent", Some(total)) => {
            let n = job.next_page.unwrap_or(total).max(1);
            Ok(Fetched::Recent(lastfm.recent(user, n, until_uts).await?))
        }
        _ => {
            let n = job.next_page.unwrap_or(1).max(1);
            Ok(Fetched::Loved(lastfm.loved(user, n).await?))
        }
    }
}

/// What one step did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// No job was due.
    Idle,
    Worked,
    /// Last.fm answered "rate limit exceeded"; the limit is per API key, so
    /// the worker as a whole should pause.
    RateLimited,
}

/// Do one unit of import work; `true` if there was any.
pub async fn step(state: &AppState) -> anyhow::Result<bool> {
    Ok(step_outcome(state).await? != Outcome::Idle)
}

async fn step_outcome(state: &AppState) -> anyhow::Result<Outcome> {
    let Some(lastfm) = state.lastfm.as_deref() else {
        return Ok(Outcome::Idle);
    };
    let Some(job) = claim(&state.db, state.clock.now()).await? else {
        return Ok(Outcome::Idle);
    };
    let until_uts = job
        .until_uts
        .unwrap_or_else(|| state.clock.now().timestamp());
    let failure = match fetch(lastfm, &job, until_uts).await {
        Ok(fetched) => match write_page(state, &job, fetched).await {
            Ok(()) => None,
            // A page that cannot be stored counts as a failed attempt, so a
            // persistent error ends in `failed` instead of retrying forever.
            Err(_) => Some(Failure::Store),
        },
        Err(e) => Some(Failure::Lastfm(e)),
    };
    let rate_limited = matches!(failure, Some(Failure::Lastfm(LastfmError::RateLimited)));
    if let Some(failure) = failure {
        record_failure(state, &job, failure).await?;
    }
    Ok(if rate_limited {
        Outcome::RateLimited
    } else {
        Outcome::Worked
    })
}

enum Failure {
    Lastfm(LastfmError),
    /// Writing the fetched page failed (the transaction was rolled back).
    Store,
}

async fn write_page(state: &AppState, job: &Claimed, fetched: Fetched) -> anyhow::Result<()> {
    let now = state.clock.now();
    let mut tx = state.db.begin().await?;
    if !still_current(&mut tx, job).await? {
        // Cancelled, restarted or taken over meanwhile: drop the page.
        return Ok(());
    }
    let mut changed_history = false;
    match fetched {
        Fetched::Total(total) => {
            // No plays at all: go straight to the loved tracks.
            let (phase, next_page) = if total == 0 {
                ("loved", 1)
            } else {
                ("recent", total)
            };
            sqlx::query(
                "UPDATE import_jobs SET total_pages = $2, next_page = $3, phase = $4,
                   attempts = 0, retry_at = NULL, updated_at = $5
                 WHERE id = $1",
            )
            .bind(job.id)
            .bind(total)
            .bind(next_page)
            .bind(phase)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        }
        Fetched::Recent(page) => {
            let mut inserted: i32 = 0;
            for play in page.plays {
                let s = NewScrobble {
                    played_at: play.played_at,
                    artist: play.artist,
                    track: play.track,
                    album: play.album,
                    album_artist: None,
                    track_number: None,
                    duration_secs: None,
                    mbid: play.mbid,
                    chosen_by_user: true,
                };
                if scrobbles::validate(&s, now, Source::Import) != Verdict::Accept {
                    continue;
                }
                if scrobbles::store_in(&mut tx, job.user_id, None, Source::Import, &s).await? {
                    inserted += 1;
                }
            }
            changed_history = inserted > 0;
            let left = job.next_page.unwrap_or(0) - 1;
            let (phase, next_page) = if left <= 0 {
                ("loved", 1)
            } else {
                ("recent", left)
            };
            sqlx::query(
                "UPDATE import_jobs SET next_page = $2, phase = $3,
                   pages_done = pages_done + 1, imported = imported + $4,
                   attempts = 0, retry_at = NULL, updated_at = $5
                 WHERE id = $1",
            )
            .bind(job.id)
            .bind(next_page)
            .bind(phase)
            .bind(inserted)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        }
        Fetched::Loved(page) => {
            changed_history = !page.loved.is_empty();
            for (artist, track, loved_at) in &page.loved {
                scrobbles::love_in(&mut tx, job.user_id, artist, track, *loved_at).await?;
            }
            let n = job.next_page.unwrap_or(1);
            let finished = n >= page.total_pages;
            sqlx::query(
                "UPDATE import_jobs SET
                   status = CASE WHEN $3 THEN 'done' ELSE status END,
                   next_page = CASE WHEN $3 THEN next_page ELSE $2 END,
                   attempts = 0, retry_at = NULL, updated_at = $4
                 WHERE id = $1",
            )
            .bind(job.id)
            .bind(n + 1)
            .bind(finished)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            if finished {
                tracing::info!(job = job.id, "import finished");
            }
        }
    }
    tx.commit().await?;
    if changed_history {
        state.caches.forget_history_head(job.user_id).await;
    }
    Ok(())
}

async fn record_failure(state: &AppState, job: &Claimed, failure: Failure) -> anyhow::Result<()> {
    let now = state.clock.now();
    let retry = |final_message: &str| {
        let attempts = job.attempts + 1;
        if attempts >= MAX_ATTEMPTS {
            ("failed", attempts, None, Some(final_message.to_string()))
        } else {
            let wait = BACKOFF_BASE_SECS << (attempts - 1);
            (
                "running",
                attempts,
                Some(now + Duration::seconds(wait)),
                None,
            )
        }
    };
    let failed = |message: String| ("failed", job.attempts, None, Some(message));
    // (status, attempts, retry_at, error)
    let (status, attempts, retry_at, error) = match &failure {
        Failure::Store => retry(MSG_STORE),
        Failure::Lastfm(LastfmError::Temporary(_)) => retry(MSG_TEMPORARY),
        Failure::Lastfm(LastfmError::RateLimited) => (
            "running",
            job.attempts,
            Some(now + Duration::seconds(RATE_LIMIT_WAIT_SECS)),
            None,
        ),
        Failure::Lastfm(LastfmError::Private) => failed(MSG_PRIVATE.to_string()),
        Failure::Lastfm(LastfmError::NotFound) => failed(MSG_NOT_FOUND.to_string()),
        Failure::Lastfm(LastfmError::Other(code, _)) => {
            failed(format!("Last.fm refused the import (error {code})."))
        }
    };
    let kind = match failure {
        Failure::Store => "store",
        Failure::Lastfm(LastfmError::NotFound) => "not_found",
        Failure::Lastfm(LastfmError::Private) => "private",
        Failure::Lastfm(LastfmError::RateLimited) => "rate_limited",
        Failure::Lastfm(LastfmError::Temporary(_)) => "temporary",
        Failure::Lastfm(LastfmError::Other(..)) => "other",
    };
    let mut tx = state.db.begin().await?;
    if !still_current(&mut tx, job).await? {
        return Ok(());
    }
    sqlx::query(
        "UPDATE import_jobs SET status = $2, attempts = $3, retry_at = $4, error = $5,
           updated_at = $6
         WHERE id = $1",
    )
    .bind(job.id)
    .bind(status)
    .bind(attempts)
    .bind(retry_at)
    .bind(error)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    tracing::info!(job = job.id, kind, attempts, status, "import page failed");
    Ok(())
}

/// Spaces the requests of one worker by a minimum interval.
struct Throttled {
    inner: Arc<dyn LastfmSource>,
    tick: Mutex<Interval>,
}

impl Throttled {
    fn new(inner: Arc<dyn LastfmSource>, every: StdDuration) -> Self {
        let mut tick = tokio::time::interval(every);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        Throttled {
            inner,
            tick: Mutex::new(tick),
        }
    }

    async fn wait(&self) {
        self.tick.lock().await.tick().await;
    }
}

#[async_trait]
impl LastfmSource for Throttled {
    async fn recent(
        &self,
        user: &str,
        page: i32,
        until_uts: i64,
    ) -> Result<RecentPage, LastfmError> {
        self.wait().await;
        self.inner.recent(user, page, until_uts).await
    }

    async fn loved(&self, user: &str, page: i32) -> Result<LovedPage, LastfmError> {
        self.wait().await;
        self.inner.loved(user, page).await
    }
}

/// The import worker: runs steps until `shutdown` is cancelled, at most
/// 5 Last.fm requests per second, pausing 2 s whenever nothing is due and
/// 60 s after Last.fm says the rate limit is exceeded.
pub async fn run(state: AppState, shutdown: CancellationToken) {
    run_paced(
        state,
        shutdown,
        StdDuration::from_secs(RATE_LIMIT_WAIT_SECS as u64),
    )
    .await
}

/// `run` with the pause after a rate-limit answer given; for tests.
pub async fn run_paced(
    mut state: AppState,
    shutdown: CancellationToken,
    rate_limit_pause: StdDuration,
) {
    let Some(inner) = state.lastfm.take() else {
        return;
    };
    state.lastfm = Some(Arc::new(Throttled::new(inner, MIN_REQUEST_INTERVAL)));
    tracing::info!("import worker started");
    while !shutdown.is_cancelled() {
        let pause = match step_outcome(&state).await {
            Ok(Outcome::Worked) => None,
            Ok(Outcome::Idle) => Some(IDLE_SLEEP),
            Ok(Outcome::RateLimited) => {
                tracing::info!("Last.fm rate limit reached; import worker pauses");
                Some(rate_limit_pause)
            }
            Err(e) => {
                tracing::warn!(error = %e, "import step failed");
                Some(IDLE_SLEEP)
            }
        };
        if let Some(pause) = pause {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = tokio::time::sleep(pause) => {}
            }
        }
    }
    tracing::info!("import worker stopped");
}
