mod common;

use axum::http::StatusCode;
use common::TestApp;
use hbfm::login::ProviderUser;
use hbfm::Clock;
use sqlx::PgPool;

async fn user_with_cookie(app: &TestApp, id: i64, slug: &str) -> (i64, String) {
    let p = ProviderUser {
        id,
        email: format!("{slug}@example.com"),
        name: None,
        slug: Some(slug.into()),
    };
    let u = hbfm::users::find_or_create(&app.db, &p, slug)
        .await
        .unwrap();
    let sid = hbfm::web::session::create(&app.db, u.id, app.clock.now())
        .await
        .unwrap();
    (u.id, format!("hbfm_session={sid}"))
}

async fn play(app: &TestApp, uid: i64, secs: i64, artist: &str, track: &str, album: Option<&str>) {
    sqlx::query(
        "INSERT INTO scrobbles (user_id, played_at, artist, track, album, track_number, source, artist_norm, track_norm)
         VALUES ($1, to_timestamp($2), $3, $4, $5, CASE WHEN $5::text IS NULL THEN NULL ELSE 3 END, 'api', lower($3), lower($4))",
    )
    .bind(uid)
    .bind(secs)
    .bind(artist)
    .bind(track)
    .bind(album)
    .execute(&app.db)
    .await
    .unwrap();
}

const T0: i64 = 1_790_000_000;

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn json_round_trips(pool: PgPool) {
    let app = TestApp::new(pool);
    let (uid, cookie) = user_with_cookie(&app, 1, "alice").await;
    play(&app, uid, T0 + 10, "B \"Q\"", "Second", None).await;
    play(&app, uid, T0, "A", "First", Some("Alb")).await;
    sqlx::query("INSERT INTO loves VALUES ($1,'a','first','A','First', to_timestamp($2))")
        .bind(uid)
        .bind(T0 + 5)
        .execute(&app.db)
        .await
        .unwrap();

    let r = app
        .get_with("/account/export.json", &[("cookie", &cookie)])
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.headers["content-type"], "application/json");
    assert_eq!(
        r.headers["content-disposition"],
        "attachment; filename=\"hbfm-alice-20260101.json\""
    );
    let v: serde_json::Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(v["username"], "alice");
    assert_eq!(v["exported_at"], "2026-01-01T12:00:00Z");
    let s = v["scrobbles"].as_array().unwrap();
    assert_eq!(s.len(), 2);
    assert_eq!(s[0]["artist"], "A");
    assert_eq!(s[0]["album"], "Alb");
    assert_eq!(s[0]["track_number"], 3);
    assert_eq!(s[0]["source"], "api");
    assert_eq!(s[0]["played_at"], "2026-09-21T14:13:20Z");
    assert!(s[1]["album"].is_null());
    assert!(s[1]["mbid"].is_null());
    assert_eq!(s[1]["artist"], "B \"Q\"");
    let l = v["loves"].as_array().unwrap();
    assert_eq!(l.len(), 1);
    assert_eq!(l[0]["track"], "First");
    assert_eq!(l[0]["loved_at"], "2026-09-21T14:13:25Z");
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn empty_json_is_valid(pool: PgPool) {
    let app = TestApp::new(pool);
    let (_, cookie) = user_with_cookie(&app, 1, "alice").await;
    let r = app
        .get_with("/account/export.json", &[("cookie", &cookie)])
        .await;
    let v: serde_json::Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(v["scrobbles"].as_array().unwrap().len(), 0);
    assert_eq!(v["loves"].as_array().unwrap().len(), 0);
    let r = app
        .get_with("/account/export.csv", &[("cookie", &cookie)])
        .await;
    assert_eq!(
        r.body,
        "played_at,artist,track,album,album_artist,track_number,duration_secs,mbid,source,loved\r\n"
    );
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn csv_quotes_and_formula_guard(pool: PgPool) {
    let app = TestApp::new(pool);
    let (uid, cookie) = user_with_cookie(&app, 1, "alice").await;
    play(&app, uid, T0, "Say \"Hi\", Bob", "=SUM(A1)", Some("Alb")).await;
    play(&app, uid, T0 + 1, "X", "Y", None).await;
    sqlx::query("INSERT INTO loves VALUES ($1,'x','y','X','Y', now())")
        .bind(uid)
        .execute(&app.db)
        .await
        .unwrap();
    let r = app
        .get_with("/account/export.csv", &[("cookie", &cookie)])
        .await;
    assert_eq!(r.headers["content-type"], "text/csv; charset=utf-8");
    assert_eq!(
        r.headers["content-disposition"],
        "attachment; filename=\"hbfm-alice-20260101.csv\""
    );
    let lines: Vec<&str> = r.body.split("\r\n").collect();
    assert_eq!(
        lines[1],
        "2026-09-21T14:13:20Z,\"Say \"\"Hi\"\", Bob\",'=SUM(A1),Alb,,3,,,api,false"
    );
    assert_eq!(lines[2], "2026-09-21T14:13:21Z,X,Y,,,,,,api,true");
    assert_eq!(lines[3], "");
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn export_is_private(pool: PgPool) {
    let app = TestApp::new(pool);
    let (a, cookie) = user_with_cookie(&app, 1, "alice").await;
    let (b, _) = user_with_cookie(&app, 2, "bob").await;
    play(&app, a, T0, "Mine", "m", None).await;
    play(&app, b, T0, "Secret", "s", None).await;
    sqlx::query("INSERT INTO loves VALUES ($1,'secret','s','Secret','s', now())")
        .bind(b)
        .execute(&app.db)
        .await
        .unwrap();
    for path in ["/account/export.json", "/account/export.csv"] {
        let r = app.get_with(path, &[("cookie", &cookie)]).await;
        assert!(r.body.contains("Mine"));
        assert!(!r.body.contains("Secret"), "{path}");
    }
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn export_requires_login(pool: PgPool) {
    let app = TestApp::new(pool);
    for path in ["/account/export.json", "/account/export.csv"] {
        let r = app.get(path).await;
        assert!(r.status.is_redirection(), "{path}: {}", r.status);
        assert!(!r.headers.contains_key("content-disposition"));
    }
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn large_export_streams(pool: PgPool) {
    let app = TestApp::new(pool);
    let (uid, cookie) = user_with_cookie(&app, 1, "alice").await;
    sqlx::query(
        "INSERT INTO scrobbles (user_id, played_at, artist, track, source, artist_norm, track_norm)
         SELECT $1, to_timestamp($2 + g), 'Art', 't' || g, 'api', 'art', 't' || g FROM generate_series(1, 5000) g",
    )
    .bind(uid)
    .bind(T0)
    .execute(&app.db)
    .await
    .unwrap();
    let r = app
        .get_with("/account/export.json", &[("cookie", &cookie)])
        .await;
    let v: serde_json::Value = serde_json::from_str(&r.body).unwrap();
    let s = v["scrobbles"].as_array().unwrap();
    assert_eq!(s.len(), 5000);
    assert_eq!(s[0]["track"], "t1");
    assert_eq!(s[4999]["track"], "t5000");
    let r = app
        .get_with("/account/export.csv", &[("cookie", &cookie)])
        .await;
    assert_eq!(r.body.matches("\r\n").count(), 5001);
}

/// Enough plays that an unread export fills its channel and keeps running.
async fn many_plays(app: &TestApp, uid: i64) {
    sqlx::query(
        "INSERT INTO scrobbles (user_id, played_at, artist, track, source, artist_norm, track_norm)
         SELECT $1, to_timestamp($2 + g), 'Art', 't' || g, 'api', 'art', 't' || g FROM generate_series(1, 20000) g",
    )
    .bind(uid)
    .bind(T0)
    .execute(&app.db)
    .await
    .unwrap();
}

/// Start an export and return the response without reading its body.
async fn start_export(app: &TestApp, path: &str, cookie: &str) -> axum::response::Response {
    use tower::ServiceExt;
    let req = axum::http::Request::get(path)
        .header("cookie", cookie)
        .body(axum::body::Body::empty())
        .unwrap();
    app.router.clone().oneshot(req).await.unwrap()
}

const BUSY: &str = "An export is already running. Try again in a minute.";

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn second_export_of_the_same_user_is_refused(pool: PgPool) {
    let app = TestApp::new(pool);
    let (uid, cookie) = user_with_cookie(&app, 1, "alice").await;
    many_plays(&app, uid).await;
    let running = start_export(&app, "/account/export.json", &cookie).await;
    assert_eq!(running.status(), StatusCode::OK);
    for path in ["/account/export.json", "/account/export.csv"] {
        let r = app.get_with(path, &[("cookie", &cookie)]).await;
        assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "{path}");
        assert!(r.body.contains(BUSY), "{}", r.body);
        assert!(!r.headers.contains_key("content-disposition"));
    }
    drop(running);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn third_export_is_refused_while_two_run(pool: PgPool) {
    let app = TestApp::new(pool);
    let (a, alice) = user_with_cookie(&app, 1, "alice").await;
    let (b, bob) = user_with_cookie(&app, 2, "bob").await;
    let (_, carol) = user_with_cookie(&app, 3, "carol").await;
    many_plays(&app, a).await;
    many_plays(&app, b).await;
    let first = start_export(&app, "/account/export.csv", &alice).await;
    let second = start_export(&app, "/account/export.json", &bob).await;
    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(second.status(), StatusCode::OK);
    let r = app
        .get_with("/account/export.json", &[("cookie", &carol)])
        .await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(r.body.contains(BUSY), "{}", r.body);
    drop((first, second));
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn finished_export_frees_its_slot(pool: PgPool) {
    let app = TestApp::new(pool);
    let (uid, cookie) = user_with_cookie(&app, 1, "alice").await;
    many_plays(&app, uid).await;
    for _ in 0..3 {
        let r = app
            .get_with("/account/export.csv", &[("cookie", &cookie)])
            .await;
        assert_eq!(r.status, StatusCode::OK);
        assert_eq!(r.body.matches("\r\n").count(), 20001);
    }
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn dropped_download_frees_its_slot(pool: PgPool) {
    let app = TestApp::new(pool);
    let (uid, cookie) = user_with_cookie(&app, 1, "alice").await;
    many_plays(&app, uid).await;
    let running = start_export(&app, "/account/export.json", &cookie).await;
    assert_eq!(running.status(), StatusCode::OK);
    let r = app
        .get_with("/account/export.json", &[("cookie", &cookie)])
        .await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    // The client goes away: the export task notices on its next send.
    drop(running);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let r = start_export(&app, "/account/export.json", &cookie).await;
        if r.status() == StatusCode::OK {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "slot never freed");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}
