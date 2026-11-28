mod common;

use std::sync::Arc;
use std::time::Instant;

use chrono::{DateTime, Duration, Utc};
use common::{remote_plays, TestApp};
use hbfm::import::{self, ImportError};
use hbfm::lastfm::{LastfmError, RemotePlay};
use hbfm::login::ProviderUser;
use hbfm::scrobbles::{store, NewScrobble, Source};
use hbfm::{AppState, Clock};
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;

const TEMPORARY_MSG: &str = "Last.fm kept failing; try again later.";
const PRIVATE_MSG: &str =
    "This Last.fm profile is private. Make it public on Last.fm, import, then make it private again.";
const NOT_FOUND_MSG: &str = "There is no Last.fm user with that name.";
const STORE_MSG: &str = "This import could not be stored; try again later.";

async fn setup(pool: PgPool) -> (TestApp, i64) {
    let app = TestApp::new(pool);
    let user = hbfm::users::find_or_create(
        &app.db,
        &ProviderUser {
            id: 1,
            email: "a@example.com".into(),
            name: None,
            slug: Some("alice".into()),
        },
        "alice",
    )
    .await
    .unwrap();
    (app, user.id)
}

fn now(app: &TestApp) -> DateTime<Utc> {
    app.clock.now()
}

async fn start(app: &TestApp, user: i64, name: &str) {
    import::start(&app.db, &*app.clock, user, name)
        .await
        .unwrap();
}

/// Run steps until there is nothing left to do (at the current clock).
async fn drain(state: &AppState) -> usize {
    let mut n = 0;
    while import::step(state).await.unwrap() {
        n += 1;
        assert!(n < 1000, "import never settles");
    }
    n
}

#[derive(Debug, sqlx::FromRow)]
struct Job {
    status: String,
    phase: String,
    attempts: i32,
    retry_at: Option<DateTime<Utc>>,
    error: Option<String>,
    next_page: Option<i32>,
}

async fn job(app: &TestApp, user: i64) -> Job {
    sqlx::query_as(
        "SELECT status, phase, attempts, retry_at, error, next_page
         FROM import_jobs WHERE user_id = $1",
    )
    .bind(user)
    .fetch_one(&app.db)
    .await
    .unwrap()
}

async fn count(app: &TestApp, user: i64, source: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM scrobbles WHERE user_id = $1 AND source = $2")
        .bind(user)
        .bind(source)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

fn history_of(app: &TestApp, n: usize) -> Vec<RemotePlay> {
    remote_plays(n, now(app) - Duration::days(1), "")
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn imports_all_pages_oldest_first(pool: PgPool) {
    let (app, user) = setup(pool).await;
    app.lastfm.set_plays(history_of(&app, 450));
    // Prime the cached history head; the import must invalidate it.
    let head = hbfm::scrobbles::history_head(&app.db, &app.caches, user, 50)
        .await
        .unwrap();
    assert!(head.is_empty());

    start(&app, user, "rj").await;
    drain(&app.state).await;

    assert_eq!(count(&app, user, "import").await, 450);
    assert_eq!(count(&app, user, "api").await, 0);
    let st = import::status(&app.db, user).await.unwrap().unwrap();
    assert_eq!(st.status, "done");
    assert_eq!(st.lastfm_username.as_deref(), Some("rj"));
    assert_eq!(st.pages_done, 3);
    assert_eq!(st.total_pages, Some(3));
    assert_eq!(st.imported, 450);
    assert_eq!(st.error, None);
    assert_eq!(
        app.lastfm.calls(),
        ["recent:1", "recent:3", "recent:2", "recent:1", "loved:1"]
    );
    let head = hbfm::scrobbles::history_head(&app.db, &app.caches, user, 50)
        .await
        .unwrap();
    assert_eq!(head.len(), 50);
    assert_eq!(head[0].artist, "Artist 0");
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn import_is_stable_while_new_plays_arrive(pool: PgPool) {
    let (app, user) = setup(pool).await;
    app.lastfm.set_plays(history_of(&app, 450));
    start(&app, user, "rj").await;
    assert!(import::step(&app.state).await.unwrap());
    // 300 newer plays appear on Last.fm (after the pinned `to`).
    app.clock.advance(Duration::hours(6));
    app.lastfm.add_newest(remote_plays(300, now(&app), "new"));
    drain(&app.state).await;

    assert_eq!(count(&app, user, "import").await, 450);
    let new: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM scrobbles WHERE user_id = $1 AND artist LIKE 'Artist new%'",
    )
    .bind(user)
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!(new, 0);
    let st = import::status(&app.db, user).await.unwrap().unwrap();
    assert_eq!((st.status.as_str(), st.imported), ("done", 450));
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn import_resumes_after_restart(pool: PgPool) {
    let (app, user) = setup(pool).await;
    app.lastfm.set_plays(history_of(&app, 450));
    start(&app, user, "rj").await;
    assert!(import::step(&app.state).await.unwrap());
    assert!(import::step(&app.state).await.unwrap());

    // A fresh process on the same database.
    let restarted = AppState {
        db: app.db.clone(),
        config: Arc::new(common::test_config()),
        clock: app.clock.clone(),
        login: app.login.clone(),
        caches: hbfm::cache::Caches::default(),
        now_playing: hbfm::nowplaying::NowPlaying::default(),
        limits: Default::default(),
        lastfm: Some(app.lastfm.clone()),
        mailer: None,
        exports: Default::default(),
    };
    drain(&restarted).await;

    assert_eq!(count(&app, user, "import").await, 450);
    let distinct: i64 = sqlx::query_scalar(
        "SELECT COUNT(DISTINCT (played_at, artist_norm, track_norm)) FROM scrobbles
         WHERE user_id = $1",
    )
    .bind(user)
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!(distinct, 450);
    assert_eq!(
        app.lastfm.calls(),
        ["recent:1", "recent:3", "recent:2", "recent:1", "loved:1"]
    );
    let st = import::status(&app.db, user).await.unwrap().unwrap();
    assert_eq!(
        (st.status.as_str(), st.pages_done, st.imported),
        ("done", 3, 450)
    );
}

fn api_scrobble(at: DateTime<Utc>, artist: &str, track: &str, mbid: Option<&str>) -> NewScrobble {
    NewScrobble {
        played_at: at,
        artist: artist.into(),
        track: track.into(),
        album: None,
        album_artist: None,
        track_number: None,
        duration_secs: None,
        mbid: mbid.map(String::from),
        chosen_by_user: true,
    }
}

fn play(at: DateTime<Utc>, artist: &str, track: &str, mbid: Option<&str>) -> RemotePlay {
    RemotePlay {
        played_at: at,
        artist: artist.into(),
        track: track.into(),
        album: None,
        mbid: mbid.map(String::from),
    }
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn overlap_with_api_scrobble_is_dropped(pool: PgPool) {
    let (app, user) = setup(pool).await;
    let t = now(&app) - Duration::days(2);
    let t2 = t + Duration::hours(1);
    let t3 = t + Duration::hours(2);
    store(
        &app.db,
        user,
        None,
        Source::Api,
        &api_scrobble(t, "Daft Punk", "One More Time", None),
    )
    .await
    .unwrap();
    store(
        &app.db,
        user,
        None,
        Source::Api,
        &api_scrobble(t2, "Name A", "Track A", Some("mb-1")),
    )
    .await
    .unwrap();
    store(
        &app.db,
        user,
        None,
        Source::Api,
        &api_scrobble(t3, "Name B", "Track B", None),
    )
    .await
    .unwrap();
    app.lastfm.set_plays(vec![
        // Not near any api scrobble of the same track: kept.
        play(
            t3 + Duration::minutes(2),
            "Daft Punk",
            "One More Time",
            None,
        ),
        // Matching mbid, different names, within 5 minutes: dropped.
        play(
            t2 + Duration::minutes(1),
            "Other",
            "Different",
            Some("mb-1"),
        ),
        // Same track, 6 minutes later: kept.
        play(t + Duration::minutes(6), "daft punk", "one more time", None),
        // Same track, different case, 3 minutes later: dropped.
        play(t + Duration::minutes(3), "DAFT PUNK", "ONE MORE TIME", None),
        // Exactly 5 minutes earlier (inclusive): dropped.
        play(
            t - Duration::minutes(5),
            "Daft  Punk",
            "One More Time",
            None,
        ),
    ]);
    start(&app, user, "rj").await;
    drain(&app.state).await;

    assert_eq!(count(&app, user, "api").await, 3);
    let kept: Vec<(DateTime<Utc>,)> = sqlx::query_as(
        "SELECT played_at FROM scrobbles WHERE user_id = $1 AND source = 'import'
         ORDER BY played_at",
    )
    .bind(user)
    .fetch_all(&app.db)
    .await
    .unwrap();
    assert_eq!(
        kept,
        [(t + Duration::minutes(6),), (t3 + Duration::minutes(2),)]
    );
    let st = import::status(&app.db, user).await.unwrap().unwrap();
    assert_eq!(st.imported, 2);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn overlap_rule_does_not_apply_to_api_scrobbles(pool: PgPool) {
    let (app, user) = setup(pool).await;
    let t = now(&app) - Duration::hours(1);
    let s = api_scrobble(t, "Daft Punk", "One More Time", None);
    assert!(store(&app.db, user, None, Source::Api, &s).await.unwrap());
    let later = api_scrobble(t + Duration::minutes(3), "Daft Punk", "One More Time", None);
    assert!(store(&app.db, user, None, Source::Api, &later)
        .await
        .unwrap());
    // An import row does not block a later import either.
    let i1 = api_scrobble(t + Duration::hours(1), "X", "Y", None);
    let i2 = api_scrobble(
        t + Duration::hours(1) + Duration::minutes(1),
        "X",
        "Y",
        None,
    );
    assert!(store(&app.db, user, None, Source::Import, &i1)
        .await
        .unwrap());
    assert!(store(&app.db, user, None, Source::Import, &i2)
        .await
        .unwrap());
    // The unique key still applies to imports.
    assert!(!store(&app.db, user, None, Source::Import, &i1)
        .await
        .unwrap());
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn temporary_failure_backs_off_then_fails(pool: PgPool) {
    let (app, user) = setup(pool).await;
    app.lastfm.set_plays(history_of(&app, 10));
    for _ in 0..6 {
        app.lastfm
            .fail_next(LastfmError::Temporary("HTTP 503".into()));
    }
    start(&app, user, "rj").await;
    for (attempt, wait) in [(1, 30), (2, 60), (3, 120), (4, 240), (5, 480)] {
        assert!(import::step(&app.state).await.unwrap());
        let j = job(&app, user).await;
        assert_eq!(j.status, "running");
        assert_eq!(j.attempts, attempt);
        assert_eq!(j.retry_at, Some(now(&app) + Duration::seconds(wait)));
        // Not due yet.
        app.clock.advance(Duration::seconds(wait - 1));
        assert!(!import::step(&app.state).await.unwrap());
        app.clock.advance(Duration::seconds(1));
    }
    assert!(import::step(&app.state).await.unwrap());
    let j = job(&app, user).await;
    assert_eq!(j.status, "failed");
    assert_eq!(j.error.as_deref(), Some(TEMPORARY_MSG));
    assert!(!import::step(&app.state).await.unwrap());
    assert_eq!(count(&app, user, "import").await, 0);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn successful_page_resets_attempts(pool: PgPool) {
    let (app, user) = setup(pool).await;
    app.lastfm.set_plays(history_of(&app, 10));
    start(&app, user, "rj").await;
    assert!(import::step(&app.state).await.unwrap()); // learns total_pages
    app.lastfm
        .fail_next(LastfmError::Temporary("timeout".into()));
    app.lastfm
        .fail_next(LastfmError::Temporary("timeout".into()));
    assert!(import::step(&app.state).await.unwrap());
    app.clock.advance(Duration::seconds(30));
    assert!(import::step(&app.state).await.unwrap());
    assert_eq!(job(&app, user).await.attempts, 2);
    app.clock.advance(Duration::seconds(60));
    assert!(import::step(&app.state).await.unwrap());
    let j = job(&app, user).await;
    assert_eq!((j.attempts, j.retry_at), (0, None));
    assert_eq!(j.phase, "loved");
    drain(&app.state).await;
    assert_eq!(count(&app, user, "import").await, 10);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn first_page_without_total_pages_is_temporary(pool: PgPool) {
    // Plays but totalPages 0 cannot come from Last.fm; treat it as a glitch.
    struct NoTotal;
    #[async_trait::async_trait]
    impl hbfm::lastfm::LastfmSource for NoTotal {
        async fn recent(
            &self,
            _: &str,
            page: i32,
            _: i64,
        ) -> Result<hbfm::lastfm::RecentPage, LastfmError> {
            Ok(hbfm::lastfm::RecentPage {
                page,
                total_pages: 0,
                plays: remote_plays(3, Utc::now() - Duration::days(1), ""),
            })
        }
        async fn loved(&self, _: &str, _: i32) -> Result<hbfm::lastfm::LovedPage, LastfmError> {
            unreachable!()
        }
    }
    let (app, user) = setup(pool).await;
    let mut state = app.state.clone();
    state.lastfm = Some(Arc::new(NoTotal));
    start(&app, user, "rj").await;
    assert!(import::step(&state).await.unwrap());
    let j = job(&app, user).await;
    assert_eq!((j.status.as_str(), j.attempts), ("running", 1));
    assert_eq!(j.retry_at, Some(now(&app) + Duration::seconds(30)));
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn empty_history_still_imports_loved(pool: PgPool) {
    let (app, user) = setup(pool).await;
    app.lastfm.set_loved(vec![(
        "A".into(),
        "B".into(),
        now(&app) - Duration::days(3),
    )]);
    start(&app, user, "rj").await;
    drain(&app.state).await;
    assert_eq!(app.lastfm.calls(), ["recent:1", "loved:1"]);
    let st = import::status(&app.db, user).await.unwrap().unwrap();
    assert_eq!(
        (st.status.as_str(), st.pages_done, st.imported),
        ("done", 0, 0)
    );
    assert!(hbfm::scrobbles::is_loved(&app.db, user, "a", "b")
        .await
        .unwrap());
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn rate_limited_waits_60s_without_counting(pool: PgPool) {
    let (app, user) = setup(pool).await;
    app.lastfm.set_plays(history_of(&app, 10));
    app.lastfm.fail_next(LastfmError::RateLimited);
    start(&app, user, "rj").await;
    assert!(import::step(&app.state).await.unwrap());
    let j = job(&app, user).await;
    assert_eq!(j.status, "running");
    assert_eq!(j.attempts, 0);
    assert_eq!(j.retry_at, Some(now(&app) + Duration::seconds(60)));
    app.clock.advance(Duration::seconds(59));
    assert!(!import::step(&app.state).await.unwrap());
    app.clock.advance(Duration::seconds(1));
    drain(&app.state).await;
    assert_eq!(job(&app, user).await.status, "done");
    assert_eq!(count(&app, user, "import").await, 10);
}

async fn fails_with(pool: PgPool, e: LastfmError, message: &str) {
    let (app, user) = setup(pool).await;
    app.lastfm.set_plays(history_of(&app, 10));
    app.lastfm.fail_next(e);
    start(&app, user, "rj").await;
    assert!(import::step(&app.state).await.unwrap());
    let st = import::status(&app.db, user).await.unwrap().unwrap();
    assert_eq!(st.status, "failed");
    assert_eq!(st.error.as_deref(), Some(message));
    assert!(!import::step(&app.state).await.unwrap());
    assert_eq!(count(&app, user, "import").await, 0);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn private_profile_fails_with_message(pool: PgPool) {
    fails_with(pool, LastfmError::Private, PRIVATE_MSG).await;
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn unknown_user_fails_with_message(pool: PgPool) {
    fails_with(pool, LastfmError::NotFound, NOT_FOUND_MSG).await;
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn other_error_fails_with_code(pool: PgPool) {
    fails_with(
        pool,
        LastfmError::Other(26, "Suspended API key".into()),
        "Last.fm refused the import (error 26).",
    )
    .await;
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn loved_tracks_imported_after_plays(pool: PgPool) {
    let (app, user) = setup(pool).await;
    app.lastfm.set_plays(history_of(&app, 10));
    let first_love = now(&app) - Duration::days(400);
    let loved: Vec<(String, String, DateTime<Utc>)> = (0..250)
        .map(|i| {
            (
                format!("Loved Artist {i}"),
                format!("Loved Track {i}"),
                first_love + Duration::days(250 - i),
            )
        })
        .collect();
    app.lastfm.set_loved(loved);
    start(&app, user, "rj").await;
    drain(&app.state).await;

    assert_eq!(
        app.lastfm.calls(),
        ["recent:1", "recent:1", "loved:1", "loved:2"]
    );
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM loves WHERE user_id = $1")
        .bind(user)
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(n, 250);
    let (artist, at): (String, DateTime<Utc>) = sqlx::query_as(
        "SELECT artist, loved_at FROM loves WHERE user_id = $1 AND track_norm = 'loved track 249'",
    )
    .bind(user)
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!(artist, "Loved Artist 249");
    assert_eq!(at, first_love + Duration::days(1));
    let st = import::status(&app.db, user).await.unwrap().unwrap();
    assert_eq!(
        (st.status.as_str(), st.pages_done, st.imported),
        ("done", 1, 10)
    );
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn bad_username_refused(pool: PgPool) {
    let (app, user) = setup(pool).await;
    for bad in ["a b", "x", "", "abcdefghijklmnop", "rj!", "ümlaut"] {
        let err = import::start(&app.db, &*app.clock, user, bad)
            .await
            .unwrap_err();
        assert!(
            matches!(
                err.downcast_ref::<ImportError>(),
                Some(ImportError::BadUsername)
            ),
            "{bad:?}: {err}"
        );
    }
    assert!(import::status(&app.db, user).await.unwrap().is_none());
    // Trimmed, and the edges of the rule are accepted.
    start(&app, user, "  R_j-2  ").await;
    let st = import::status(&app.db, user).await.unwrap().unwrap();
    assert_eq!(st.lastfm_username.as_deref(), Some("R_j-2"));
    assert_eq!(st.status, "queued");
    start(&app, user, "abcdefghijklmno").await;
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn restart_after_failure_requeues(pool: PgPool) {
    let (app, user) = setup(pool).await;
    app.lastfm.set_plays(history_of(&app, 10));
    app.lastfm.fail_next(LastfmError::Private);
    start(&app, user, "rj").await;
    drain(&app.state).await;
    assert_eq!(job(&app, user).await.status, "failed");

    start(&app, user, "rj").await;
    let j = job(&app, user).await;
    assert_eq!(j.status, "queued");
    assert_eq!((j.attempts, j.retry_at, j.error), (0, None, None));
    assert_eq!(j.next_page, None);
    drain(&app.state).await;
    let st = import::status(&app.db, user).await.unwrap().unwrap();
    assert_eq!((st.status.as_str(), st.imported), ("done", 10));
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn new_username_replaces_job_and_keeps_plays(pool: PgPool) {
    let (app, user) = setup(pool).await;
    app.lastfm.set_plays(history_of(&app, 10));
    start(&app, user, "first").await;
    drain(&app.state).await;
    app.clock.advance(Duration::days(1));
    app.lastfm
        .set_plays(remote_plays(5, now(&app) - Duration::hours(1), "b"));
    start(&app, user, "second").await;
    let st = import::status(&app.db, user).await.unwrap().unwrap();
    assert_eq!(st.lastfm_username.as_deref(), Some("second"));
    assert_eq!(
        (st.status.as_str(), st.pages_done, st.imported),
        ("queued", 0, 0)
    );
    assert_eq!(st.total_pages, None);
    drain(&app.state).await;
    assert_eq!(count(&app, user, "import").await, 15);
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM import_jobs")
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(n, 1);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn cancelled_while_fetching_stores_nothing(pool: PgPool) {
    let (app, user) = setup(pool).await;
    app.lastfm.set_plays(history_of(&app, 10));
    start(&app, user, "rj").await;
    assert!(import::step(&app.state).await.unwrap()); // learns total_pages

    let (reached, resume) = app.lastfm.pause_next();
    let state = app.state.clone();
    let worker = tokio::spawn(async move { import::step(&state).await });
    reached.await.unwrap();
    sqlx::query("UPDATE import_jobs SET status = 'cancelled' WHERE user_id = $1")
        .bind(user)
        .execute(&app.db)
        .await
        .unwrap();
    resume.send(()).unwrap();
    worker.await.unwrap().unwrap();

    assert_eq!(count(&app, user, "import").await, 0);
    let st = import::status(&app.db, user).await.unwrap().unwrap();
    assert_eq!(
        (st.status.as_str(), st.pages_done, st.imported),
        ("cancelled", 0, 0)
    );
    assert!(!import::step(&app.state).await.unwrap());
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn failure_while_cancelled_keeps_cancelled(pool: PgPool) {
    let (app, user) = setup(pool).await;
    app.lastfm.set_plays(history_of(&app, 10));
    start(&app, user, "rj").await;
    let (reached, resume) = app.lastfm.pause_next();
    app.lastfm.fail_next(LastfmError::Private);
    let state = app.state.clone();
    let worker = tokio::spawn(async move { import::step(&state).await });
    reached.await.unwrap();
    sqlx::query("UPDATE import_jobs SET status = 'cancelled' WHERE user_id = $1")
        .bind(user)
        .execute(&app.db)
        .await
        .unwrap();
    resume.send(()).unwrap();
    worker.await.unwrap().unwrap();
    let j = job(&app, user).await;
    assert_eq!((j.status.as_str(), j.error), ("cancelled", None));
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn second_worker_skips_claimed_job(pool: PgPool) {
    let (app, user) = setup(pool).await;
    app.lastfm.set_plays(history_of(&app, 10));
    start(&app, user, "rj").await;
    let (reached, resume) = app.lastfm.pause_next();
    let state = app.state.clone();
    let first = tokio::spawn(async move { import::step(&state).await });
    reached.await.unwrap();
    // While the first worker waits on Last.fm, a second finds nothing.
    assert!(!import::step(&app.state).await.unwrap());
    resume.send(()).unwrap();
    assert!(first.await.unwrap().unwrap());
    drain(&app.state).await;
    assert_eq!(app.lastfm.calls(), ["recent:1", "recent:1", "loved:1"]);
    assert_eq!(count(&app, user, "import").await, 10);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn step_without_lastfm_does_nothing(pool: PgPool) {
    let (app, user) = setup(pool).await;
    start(&app, user, "rj").await;
    let mut state = app.state.clone();
    state.lastfm = None;
    assert!(!import::step(&state).await.unwrap());
    assert_eq!(job(&app, user).await.status, "queued");
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn worker_runs_throttled_and_stops_on_cancel(pool: PgPool) {
    let (app, user) = setup(pool).await;
    app.lastfm.set_plays(history_of(&app, 450));
    start(&app, user, "rj").await;
    let shutdown = CancellationToken::new();
    let began = Instant::now();
    let worker = tokio::spawn(import::run(app.state.clone(), shutdown.clone()));
    loop {
        let st = import::status(&app.db, user).await.unwrap().unwrap();
        if st.status == "done" {
            break;
        }
        assert!(began.elapsed().as_secs() < 20, "worker did not finish");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    // Five Last.fm calls at most one per 200 ms.
    assert_eq!(app.lastfm.calls().len(), 5);
    assert!(began.elapsed() >= std::time::Duration::from_millis(800));
    shutdown.cancel();
    tokio::time::timeout(std::time::Duration::from_secs(1), worker)
        .await
        .expect("worker stops when cancelled")
        .unwrap();
    assert_eq!(count(&app, user, "import").await, 450);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn another_users_api_scrobble_does_not_drop_import(pool: PgPool) {
    let (app, user) = setup(pool).await;
    let other = hbfm::users::find_or_create(
        &app.db,
        &ProviderUser {
            id: 2,
            email: "b@example.com".into(),
            name: None,
            slug: Some("bob".into()),
        },
        "bob",
    )
    .await
    .unwrap();
    let t = now(&app) - Duration::days(2);
    store(
        &app.db,
        other.id,
        None,
        Source::Api,
        &api_scrobble(t, "Daft Punk", "One More Time", Some("mb-1")),
    )
    .await
    .unwrap();
    app.lastfm.set_plays(vec![
        play(t + Duration::minutes(2), "Other", "Name", Some("mb-1")),
        play(t + Duration::minutes(1), "Daft Punk", "One More Time", None),
    ]);
    start(&app, user, "rj").await;
    drain(&app.state).await;
    assert_eq!(count(&app, user, "import").await, 2);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn store_failure_backs_off_then_fails(pool: PgPool) {
    let (app, user) = setup(pool).await;
    // Representable in chrono, out of range for PostgreSQL: every attempt
    // to store this page fails the same way.
    let ancient = chrono::NaiveDate::from_ymd_opt(-10000, 1, 1)
        .unwrap()
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc();
    app.lastfm.set_plays(vec![play(ancient, "A", "B", None)]);
    start(&app, user, "rj").await;
    assert!(import::step(&app.state).await.unwrap()); // learns total_pages
    for (attempt, wait) in [(1, 30), (2, 60), (3, 120), (4, 240), (5, 480)] {
        assert!(import::step(&app.state).await.unwrap());
        let j = job(&app, user).await;
        assert_eq!((j.status.as_str(), j.attempts), ("running", attempt));
        assert_eq!(j.retry_at, Some(now(&app) + Duration::seconds(wait)));
        app.clock.advance(Duration::seconds(wait));
    }
    assert!(import::step(&app.state).await.unwrap());
    let j = job(&app, user).await;
    assert_eq!(j.status, "failed");
    assert_eq!(j.error.as_deref(), Some(STORE_MSG));
    assert!(!import::step(&app.state).await.unwrap());
    let st = import::status(&app.db, user).await.unwrap().unwrap();
    assert_eq!((st.pages_done, st.imported), (0, 0));
}

async fn second_user(app: &TestApp) -> i64 {
    hbfm::users::find_or_create(
        &app.db,
        &ProviderUser {
            id: 2,
            email: "b@example.com".into(),
            name: None,
            slug: Some("bob".into()),
        },
        "bob",
    )
    .await
    .unwrap()
    .id
}

async fn wait_for_calls(app: &TestApp, n: usize, within: std::time::Duration) -> Instant {
    let began = Instant::now();
    while app.lastfm.calls().len() < n {
        assert!(began.elapsed() < within, "no Last.fm call {n}");
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    Instant::now()
}

/// A rate-limit answer applies to the API key, so the whole worker pauses,
/// not just the job that got it; that job keeps its own retry time.
#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn rate_limit_pauses_the_whole_worker(pool: PgPool) {
    let (app, alice) = setup(pool).await;
    let bob = second_user(&app).await;
    app.lastfm.set_plays(history_of(&app, 10));
    app.lastfm.fail_next(LastfmError::RateLimited);
    start(&app, alice, "rj").await;
    start(&app, bob, "rj2").await;
    let shutdown = CancellationToken::new();
    let worker = tokio::spawn(import::run_paced(
        app.state.clone(),
        shutdown.clone(),
        std::time::Duration::from_millis(1500),
    ));
    let limited = wait_for_calls(&app, 1, std::time::Duration::from_secs(5)).await;
    // Without the pause, bob's due job would be fetched 200 ms later.
    tokio::time::sleep(std::time::Duration::from_millis(700)).await;
    assert_eq!(
        app.lastfm.calls().len(),
        1,
        "worker went on during the pause"
    );
    let resumed = wait_for_calls(&app, 2, std::time::Duration::from_secs(5)).await;
    assert!(resumed - limited >= std::time::Duration::from_millis(1400));
    shutdown.cancel();
    worker.await.unwrap();
    let j = job(&app, alice).await;
    assert_eq!((j.status.as_str(), j.attempts), ("running", 0));
    assert_eq!(j.retry_at, Some(now(&app) + Duration::seconds(60)));
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn rate_limit_pause_ends_on_cancel(pool: PgPool) {
    let (app, user) = setup(pool).await;
    app.lastfm.set_plays(history_of(&app, 10));
    app.lastfm.fail_next(LastfmError::RateLimited);
    start(&app, user, "rj").await;
    let shutdown = CancellationToken::new();
    let worker = tokio::spawn(import::run(app.state.clone(), shutdown.clone()));
    wait_for_calls(&app, 1, std::time::Duration::from_secs(5)).await;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    shutdown.cancel();
    tokio::time::timeout(std::time::Duration::from_secs(1), worker)
        .await
        .expect("worker stops when cancelled during the pause")
        .unwrap();
}
