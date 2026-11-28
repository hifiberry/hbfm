mod common;

use axum::http::StatusCode;
use chrono::Duration;
use common::TestApp;
use hbfm::api::auth;
use hbfm::login::ProviderUser;
use hbfm::Clock;
use sqlx::PgPool;

async fn user(app: &TestApp, id: i64, slug: &str) -> hbfm::users::User {
    hbfm::users::find_or_create(
        &app.db,
        &ProviderUser {
            id,
            email: format!("{slug}@example.com"),
            name: None,
            slug: Some(slug.into()),
        },
        slug,
    )
    .await
    .unwrap()
}

async fn app_id(app: &TestApp, key: &str) -> i64 {
    // Resolving records the key.
    hbfm::apps::resolve(&app.db, &app.caches, key)
        .await
        .unwrap()
        .id
}

/// An API session for an unregistered key (signatures are not checked).
async fn api_session(app: &TestApp, user_id: i64, key: &str) -> String {
    let id = app_id(app, key).await;
    auth::create_session(&app.db, user_id, id, app.clock.now())
        .await
        .unwrap()
}

async fn cookie(app: &TestApp, user_id: i64) -> String {
    let sid = hbfm::web::session::create(&app.db, user_id, app.clock.now())
        .await
        .unwrap();
    format!("hbfm_session={sid}")
}

fn state(app: &TestApp) -> hbfm::AppState {
    hbfm::AppState {
        db: app.db.clone(),
        config: std::sync::Arc::new(common::test_config()),
        clock: app.clock.clone(),
        login: app.login.clone(),
        caches: app.caches.clone(),
        now_playing: app.now_playing.clone(),
        limits: Default::default(),
        lastfm: None,
        mailer: None,
        exports: Default::default(),
    }
}

async fn call(app: &TestApp, key: &str, extra: &[(&str, &str)]) -> serde_json::Value {
    let mut form = vec![("api_key", key), ("api_sig", "x"), ("format", "json")];
    form.extend_from_slice(extra);
    let r = app.post_form("/2.0/", &form).await;
    serde_json::from_str(&r.body).unwrap()
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn revoked_session_fails_immediately(pool: PgPool) {
    let app = TestApp::new(pool);
    let u = user(&app, 1, "alice").await;
    let sk = api_session(&app, u.id, "k1").await;
    let love = [
        ("method", "track.love"),
        ("sk", &sk[..]),
        ("artist", "A"),
        ("track", "T"),
    ];
    let v = call(&app, "k1", &love).await;
    assert!(v.get("error").is_none(), "{v}");
    let c = cookie(&app, u.id).await;
    let id: i64 = sqlx::query_scalar("SELECT id FROM api_sessions WHERE session_key = $1")
        .bind(&sk)
        .fetch_one(&app.db)
        .await
        .unwrap();
    let r = app
        .post_form_with(
            &format!("/account/sessions/{id}/revoke"),
            &[("cookie", &c)],
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    let v = call(&app, "k1", &love).await;
    assert_eq!(v["error"], 9, "{v}");
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn history_head_refreshes_after_scrobble(pool: PgPool) {
    let app = TestApp::new(pool);
    let u = user(&app, 1, "alice").await;
    let sk = api_session(&app, u.id, "k1").await;
    let c = cookie(&app, u.id).await;
    let ts = (app.clock.now() - Duration::minutes(5))
        .timestamp()
        .to_string();
    let scrobble = |track: &str, ts: &str| {
        vec![
            ("method".to_string(), "track.scrobble".to_string()),
            ("sk".to_string(), sk.clone()),
            ("artist[0]".to_string(), "A".to_string()),
            ("track[0]".to_string(), track.to_string()),
            ("timestamp[0]".to_string(), ts.to_string()),
        ]
    };
    let send = |p: Vec<(String, String)>| {
        let app = &app;
        async move {
            let f: Vec<(&str, &str)> = p.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
            call(app, "k1", &f).await
        }
    };
    let v = send(scrobble("First", &ts)).await;
    assert!(v.get("error").is_none(), "{v}");
    let p = app.get_with("/", &[("cookie", &c)]).await;
    assert!(p.body.contains("data-track=\"First\""), "{}", p.body);
    let ts2 = (app.clock.now() - Duration::minutes(1))
        .timestamp()
        .to_string();
    let v = send(scrobble("Second", &ts2)).await;
    assert!(v.get("error").is_none(), "{v}");
    let p = app.get_with("/", &[("cookie", &c)]).await;
    let (a, b) = (
        p.body.find("data-track=\"Second\""),
        p.body.find("data-track=\"First\""),
    );
    assert!(a.is_some() && a < b, "new row at the top: {}", p.body);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn history_head_refreshes_after_love_and_unlove(pool: PgPool) {
    let app = TestApp::new(pool);
    let u = user(&app, 1, "alice").await;
    let sk = api_session(&app, u.id, "k1").await;
    let c = cookie(&app, u.id).await;
    let s = hbfm::scrobbles::NewScrobble {
        played_at: app.clock.now() - Duration::minutes(5),
        artist: "A".into(),
        track: "T".into(),
        album: None,
        album_artist: None,
        track_number: None,
        duration_secs: None,
        mbid: None,
        chosen_by_user: true,
    };
    hbfm::scrobbles::store(&app.db, u.id, None, hbfm::scrobbles::Source::Api, &s)
        .await
        .unwrap();
    let p = app.get_with("/", &[("cookie", &c)]).await;
    assert!(!p.body.contains("class=\"loved\""));
    let m = |method| {
        [
            ("method", method),
            ("sk", &sk[..]),
            ("artist", "A"),
            ("track", "T"),
        ]
    };
    call(&app, "k1", &m("track.love")).await;
    let p = app.get_with("/", &[("cookie", &c)]).await;
    assert!(p.body.contains("class=\"loved\""), "{}", p.body);
    call(&app, "k1", &m("track.unlove")).await;
    let p = app.get_with("/", &[("cookie", &c)]).await;
    assert!(!p.body.contains("class=\"loved\""), "{}", p.body);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn rename_visible_in_api_session_response(pool: PgPool) {
    let app = TestApp::new(pool);
    let u = user(&app, 1, "alice").await;
    let sk = api_session(&app, u.id, "k1").await;
    let k1 = app_id(&app, "k1").await;
    let st = state(&app);
    assert_eq!(
        auth::session_user(&st, &sk, k1).await.unwrap().username,
        "alice"
    );
    let c = cookie(&app, u.id).await;
    // Prime the web session cache too.
    app.get_with("/account", &[("cookie", &c)]).await;
    let r = app
        .post_form_with(
            "/account/username",
            &[("cookie", &c)],
            &[("username", "alicia")],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        auth::session_user(&st, &sk, k1).await.unwrap().username,
        "alicia"
    );
    let p = app.get_with("/account", &[("cookie", &c)]).await;
    assert!(p.body.contains("alicia"), "web session sees the new name");
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn logout_takes_effect_immediately(pool: PgPool) {
    let app = TestApp::new(pool);
    let u = user(&app, 1, "alice").await;
    let c = cookie(&app, u.id).await;
    let r = app.get_with("/account", &[("cookie", &c)]).await;
    assert_eq!(r.status, StatusCode::OK);
    app.post_form_with("/logout", &[("cookie", &c)], &[]).await;
    let r = app.get_with("/account", &[("cookie", &c)]).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn web_session_expiry_is_honoured_on_cache_hits(pool: PgPool) {
    let app = TestApp::new(pool);
    let u = user(&app, 1, "alice").await;
    let c = cookie(&app, u.id).await;
    assert_eq!(
        app.get_with("/account", &[("cookie", &c)]).await.status,
        StatusCode::OK
    );
    app.clock.advance(Duration::days(31));
    assert_eq!(
        app.get_with("/account", &[("cookie", &c)]).await.status,
        StatusCode::SEE_OTHER
    );
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn block_in_process_takes_effect_immediately(pool: PgPool) {
    let app = TestApp::new(pool);
    let (key, _) = hbfm::apps::register(&app.db, "x").await.unwrap();
    assert!(hbfm::apps::resolve(&app.db, &app.caches, &key)
        .await
        .is_ok());
    assert!(hbfm::apps::block_in_process(&app.db, &app.caches, &key)
        .await
        .unwrap());
    let e = hbfm::apps::resolve(&app.db, &app.caches, &key)
        .await
        .unwrap_err();
    assert_eq!(e.code, 26);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn cache_hit_does_not_query_apps(pool: PgPool) {
    let app = TestApp::new(pool);
    hbfm::apps::resolve(&app.db, &app.caches, "k1")
        .await
        .unwrap();
    let before = app.caches.stats().apps_queries;
    assert_eq!(before, 1);
    hbfm::apps::resolve(&app.db, &app.caches, "k1")
        .await
        .unwrap();
    assert_eq!(app.caches.stats().apps_queries, before);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn last_used_at_is_written_at_most_once_a_minute(pool: PgPool) {
    let app = TestApp::new(pool);
    let u = user(&app, 1, "alice").await;
    let sk = api_session(&app, u.id, "k1").await;
    let k1 = app_id(&app, "k1").await;
    let st = state(&app);
    let last = || async {
        let (t,): (Option<chrono::DateTime<chrono::Utc>>,) =
            sqlx::query_as("SELECT last_used_at FROM api_sessions WHERE session_key = $1")
                .bind(&sk)
                .fetch_one(&app.db)
                .await
                .unwrap();
        t
    };
    let t0 = app.clock.now();
    auth::session_user(&st, &sk, k1).await.unwrap();
    assert_eq!(last().await, Some(t0), "first use writes");
    app.clock.advance(Duration::seconds(30));
    auth::session_user(&st, &sk, k1).await.unwrap();
    assert_eq!(last().await, Some(t0), "within a minute: no write");
    app.clock.advance(Duration::seconds(31));
    auth::session_user(&st, &sk, k1).await.unwrap();
    assert_eq!(last().await, Some(app.clock.now()), "after a minute: write");
}
