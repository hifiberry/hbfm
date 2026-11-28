mod common;

use axum::http::StatusCode;
use chrono::Duration;
use common::{remote_plays, TestApp};
use hbfm::anonymise::anonymise;
use hbfm::api::auth;
use hbfm::import;
use hbfm::login::ProviderUser;
use hbfm::nowplaying::NowPlayingEntry;
use hbfm::scrobbles::{self, NewScrobble, Source};
use hbfm::Clock;
use sqlx::PgPool;

const FOREIGN: (&str, &str) = ("origin", "http://evil.example");

#[derive(sqlx::FromRow)]
struct Row {
    provider_user_id: Option<i64>,
    username: String,
    email: Option<String>,
    display_name: Option<String>,
    deleted_at: Option<chrono::DateTime<chrono::Utc>>,
}

fn alice() -> ProviderUser {
    ProviderUser {
        id: 1,
        email: "alice@example.com".into(),
        name: Some("Alice A".into()),
        slug: Some("alice".into()),
    }
}

async fn setup(pool: PgPool) -> (TestApp, i64) {
    let app = TestApp::new(pool);
    let u = hbfm::users::find_or_create(&app.db, &alice(), "alice")
        .await
        .unwrap();
    (app, u.id)
}

async fn count(app: &TestApp, sql: &'static str, uid: i64) -> i64 {
    sqlx::query_scalar(sql)
        .bind(uid)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

fn scrobble(app: &TestApp, artist: &str) -> NewScrobble {
    NewScrobble {
        played_at: app.clock.now() - Duration::hours(1),
        artist: artist.into(),
        track: "Song".into(),
        album: None,
        album_artist: None,
        track_number: None,
        duration_secs: None,
        mbid: None,
        chosen_by_user: true,
    }
}

/// An API session, a web session, a pending token, plays and a love.
/// Returns (api key, application id, session key, cookie).
async fn give_everything(app: &TestApp, uid: i64) -> (String, i64, String, String) {
    let (key, _secret) = hbfm::apps::register(&app.db, "test").await.unwrap();
    let app_id: i64 = sqlx::query_scalar("SELECT id FROM applications WHERE api_key = $1")
        .bind(&key)
        .fetch_one(&app.db)
        .await
        .unwrap();
    let sk = hbfm::apps::random_hex();
    sqlx::query(
        "INSERT INTO api_sessions (session_key, user_id, application_id, created_at)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(&sk)
    .bind(uid)
    .bind(app_id)
    .bind(app.clock.now())
    .execute(&app.db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO auth_tokens (token, application_id, user_id, created_at) VALUES ($1, $2, $3, $4)")
        .bind(hbfm::apps::random_hex())
        .bind(app_id)
        .bind(uid)
        .bind(app.clock.now())
        .execute(&app.db)
        .await
        .unwrap();
    let sid = hbfm::web::session::create(&app.db, uid, app.clock.now())
        .await
        .unwrap();
    scrobbles::store(&app.db, uid, Some(app_id), Source::Api, &scrobble(app, "A"))
        .await
        .unwrap();
    scrobbles::store(&app.db, uid, Some(app_id), Source::Api, &scrobble(app, "B"))
        .await
        .unwrap();
    scrobbles::love(&app.db, uid, "A", "Song", app.clock.now())
        .await
        .unwrap();
    (key, app_id, sk, format!("hbfm_session={sid}"))
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn anonymise_clears_identity_keeps_plays(pool: PgPool) {
    let (app, uid) = setup(pool).await;
    give_everything(&app, uid).await;
    import::start(&app.db, &*app.clock, uid, "rj")
        .await
        .unwrap();

    anonymise(&app.state, uid).await.unwrap();

    let u: Row = sqlx::query_as(
        "SELECT provider_user_id, username, email, display_name, deleted_at FROM users WHERE id = $1",
    )
    .bind(uid)
    .fetch_one(&app.db)
    .await
    .unwrap();
    let (provider, username, email, name, deleted) = (
        u.provider_user_id,
        u.username,
        u.email,
        u.display_name,
        u.deleted_at,
    );
    assert_eq!((provider, email, name), (None, None, None));
    assert_eq!(deleted, Some(app.clock.now()));
    let suffix = username.strip_prefix("deleted-").expect(&username);
    assert_eq!(suffix.len(), 32);
    assert!(suffix.bytes().all(|b| b.is_ascii_hexdigit()));

    for sql in [
        "SELECT COUNT(*) FROM api_sessions WHERE user_id = $1",
        "SELECT COUNT(*) FROM web_sessions WHERE user_id = $1",
        "SELECT COUNT(*) FROM auth_tokens WHERE user_id = $1",
    ] {
        assert_eq!(count(&app, sql, uid).await, 0, "{sql}");
    }
    let (status, lastfm, retry): (
        String,
        Option<String>,
        Option<chrono::DateTime<chrono::Utc>>,
    ) = sqlx::query_as(
        "SELECT status, lastfm_username, retry_at FROM import_jobs WHERE user_id = $1",
    )
    .bind(uid)
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!((status.as_str(), lastfm, retry), ("cancelled", None, None));
    // Plays and loves stay, still attached to the (anonymous) row.
    assert_eq!(
        count(
            &app,
            "SELECT COUNT(*) FROM scrobbles WHERE user_id = $1",
            uid
        )
        .await,
        2
    );
    assert_eq!(
        count(&app, "SELECT COUNT(*) FROM loves WHERE user_id = $1", uid).await,
        1
    );
    // Lookups no longer find the user.
    assert!(hbfm::users::by_username(&app.db, "alice")
        .await
        .unwrap()
        .is_none());
    assert!(hbfm::users::by_username(&app.db, &username)
        .await
        .unwrap()
        .is_none());
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn anonymised_user_cannot_use_old_sessions(pool: PgPool) {
    let (app, uid) = setup(pool).await;
    let (_key, app_id, sk, cookie) = give_everything(&app, uid).await;
    // Warm the caches.
    assert_eq!(
        auth::session_user(&app.state, &sk, app_id)
            .await
            .unwrap()
            .id,
        uid
    );
    assert_eq!(
        app.get_with("/account", &[("cookie", &cookie)])
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        app.get_with("/", &[("cookie", &cookie)]).await.status,
        StatusCode::OK
    );
    app.now_playing
        .set(
            uid,
            NowPlayingEntry {
                artist: "A".into(),
                track: "Song".into(),
                album: None,
                started: app.clock.now(),
                expires: app.clock.now() + Duration::minutes(5),
            },
        )
        .await;

    anonymise(&app.state, uid).await.unwrap();

    let err = auth::session_user(&app.state, &sk, app_id)
        .await
        .unwrap_err();
    assert_eq!(err.code, 9);
    let r = app.get_with("/account", &[("cookie", &cookie)]).await;
    assert!(r.status.is_redirection(), "{:?}", r.status);
    assert!(r.headers["location"]
        .to_str()
        .unwrap()
        .starts_with("/login"));
    let r = app.get_with("/", &[("cookie", &cookie)]).await;
    assert!(r.status.is_redirection());
    assert!(app.now_playing.get(uid, app.clock.now()).await.is_none());
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn relogin_creates_new_empty_account(pool: PgPool) {
    let (app, uid) = setup(pool).await;
    give_everything(&app, uid).await;
    anonymise(&app.state, uid).await.unwrap();

    app.login.add("alice", "pw", alice());
    let r = app
        .post_form("/login", &[("login", "alice"), ("password", "pw")])
        .await;
    assert!(r.status.is_redirection(), "{:?} {}", r.status, r.body);
    let user = hbfm::users::find_or_create(&app.db, &alice(), "alice")
        .await
        .unwrap();
    assert_ne!(user.id, uid);
    assert_eq!(user.username, "alice");
    assert_eq!(
        count(
            &app,
            "SELECT COUNT(*) FROM scrobbles WHERE user_id = $1",
            user.id
        )
        .await,
        0
    );
    assert_eq!(
        count(
            &app,
            "SELECT COUNT(*) FROM scrobbles WHERE user_id = $1",
            uid
        )
        .await,
        2
    );
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn deleting_cancels_running_import(pool: PgPool) {
    let (app, uid) = setup(pool).await;
    app.lastfm
        .set_plays(remote_plays(10, app.clock.now() - Duration::days(1), ""));
    import::start(&app.db, &*app.clock, uid, "rj")
        .await
        .unwrap();
    assert!(import::step(&app.state).await.unwrap()); // learns total_pages
    let imports = || async {
        count(
            &app,
            "SELECT COUNT(*) FROM scrobbles WHERE user_id = $1 AND source = 'import'",
            uid,
        )
        .await
    };

    // Delete while a page is being fetched: the page must be dropped.
    let (reached, resume) = app.lastfm.pause_next();
    let state = app.state.clone();
    let worker = tokio::spawn(async move { import::step(&state).await });
    reached.await.unwrap();
    anonymise(&app.state, uid).await.unwrap();
    resume.send(()).unwrap();
    worker.await.unwrap().unwrap();

    assert_eq!(imports().await, 0);
    let (status, lastfm): (String, Option<String>) =
        sqlx::query_as("SELECT status, lastfm_username FROM import_jobs WHERE user_id = $1")
            .bind(uid)
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert_eq!((status.as_str(), lastfm), ("cancelled", None));
    assert!(!import::step(&app.state).await.unwrap());
    assert_eq!(imports().await, 0);
}

fn confirm_headers(cookie: &str) -> [(&str, &str); 1] {
    [("cookie", cookie)]
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn delete_requires_typed_username(pool: PgPool) {
    let (app, uid) = setup(pool).await;
    let (_, _, _, cookie) = give_everything(&app, uid).await;

    let page = app.get_with("/account", &[("cookie", &cookie)]).await;
    assert!(page.body.contains("action=\"/account/delete\""));
    assert!(page.body.contains(
        "Deleting your account removes your name, email and connected devices. Your plays stay, without anything that links them to you. Download an export first if you want a copy."
    ));

    for typed in ["", "Alice", "bob"] {
        let r = app
            .post_form_with(
                "/account/delete",
                &confirm_headers(&cookie),
                &[("confirm", typed)],
            )
            .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{typed:?}");
        assert!(r.body.contains("Type your username to confirm."));
        assert!(
            r.body.contains("action=\"/account/delete\""),
            "form stays reachable"
        );
        assert!(r.headers.get("set-cookie").is_none());
    }
    assert_eq!(
        count(
            &app,
            "SELECT COUNT(*) FROM users WHERE id = $1 AND deleted_at IS NULL",
            uid
        )
        .await,
        1
    );

    let r = app
        .post_form_with(
            "/account/delete",
            &confirm_headers(&cookie),
            &[("confirm", "  alice ")],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body.contains(
        "Your account is deleted. Your plays are kept without anything that identifies you; logging in again starts a new, empty account."
    ));
    let sc = r.headers["set-cookie"].to_str().unwrap();
    assert!(
        sc.starts_with("hbfm_session=;") && sc.contains("Max-Age=0"),
        "{sc}"
    );
    assert_eq!(
        count(
            &app,
            "SELECT COUNT(*) FROM users WHERE id = $1 AND deleted_at IS NOT NULL",
            uid
        )
        .await,
        1
    );
    // Not reachable as a logged-in page afterwards, nor repeatable.
    let r = app.get_with("/account", &[("cookie", &cookie)]).await;
    assert!(r.status.is_redirection());
    let r = app
        .post_form_with(
            "/account/delete",
            &confirm_headers(&cookie),
            &[("confirm", "alice")],
        )
        .await;
    assert!(r.status.is_redirection());
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn delete_foreign_origin_403(pool: PgPool) {
    let (app, uid) = setup(pool).await;
    let (_, _, _, cookie) = give_everything(&app, uid).await;
    let r = app
        .post_form_with(
            "/account/delete",
            &[("cookie", &cookie), FOREIGN],
            &[("confirm", "alice")],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(
        count(
            &app,
            "SELECT COUNT(*) FROM users WHERE id = $1 AND deleted_at IS NULL",
            uid
        )
        .await,
        1
    );
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn anonymise_twice_is_ok(pool: PgPool) {
    let (app, uid) = setup(pool).await;
    anonymise(&app.state, uid).await.unwrap();
    let first: (String, Option<chrono::DateTime<chrono::Utc>>) =
        sqlx::query_as("SELECT username, deleted_at FROM users WHERE id = $1")
            .bind(uid)
            .fetch_one(&app.db)
            .await
            .unwrap();
    app.clock.advance(Duration::hours(1));
    anonymise(&app.state, uid).await.unwrap();
    let second: (String, Option<chrono::DateTime<chrono::Utc>>) =
        sqlx::query_as("SELECT username, deleted_at FROM users WHERE id = $1")
            .bind(uid)
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert_eq!(first, second);
}

/// An import page write locks the job row and then (inserting scrobbles)
/// the user row; anonymising must take them in the same order, or the two
/// deadlock.
#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn anonymise_locks_in_the_import_order(pool: PgPool) {
    let (app, uid) = setup(pool).await;
    import::start(&app.db, &*app.clock, uid, "rj")
        .await
        .unwrap();

    // What write_page does first: lock the job row.
    let mut writer = app.db.begin().await.unwrap();
    sqlx::query("SET LOCAL lock_timeout = '5s'")
        .execute(&mut *writer)
        .await
        .unwrap();
    sqlx::query("SELECT id FROM import_jobs WHERE user_id = $1 FOR UPDATE")
        .bind(uid)
        .execute(&mut *writer)
        .await
        .unwrap();

    let state = app.state.clone();
    let deleting = tokio::spawn(async move { anonymise(&state, uid).await });
    // Wait until anonymise is blocked on a lock.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM pg_stat_activity
             WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .fetch_one(&app.db)
        .await
        .unwrap();
        if waiting > 0 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "anonymise never waited"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    // Then insert a play, which locks the user row (foreign key).
    sqlx::query(
        "INSERT INTO scrobbles (user_id, played_at, artist, track, source, artist_norm, track_norm)
         VALUES ($1, now(), 'A', 't', 'import', 'a', 't')",
    )
    .bind(uid)
    .execute(&mut *writer)
    .await
    .expect("the page write must not deadlock with anonymise");
    writer.commit().await.unwrap();
    deleting.await.unwrap().unwrap();

    let r: Row = sqlx::query_as(
        "SELECT provider_user_id, username, email, display_name, deleted_at FROM users WHERE id = $1",
    )
    .bind(uid)
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert!(r.deleted_at.is_some());
}
