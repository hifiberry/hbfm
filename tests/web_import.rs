mod common;

use axum::http::StatusCode;
use common::{TestApp, TestResponse};
use hbfm::login::ProviderUser;
use hbfm::Clock;
use sqlx::PgPool;

const FOREIGN: (&str, &str) = ("origin", "http://evil.example");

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

async fn page(app: &TestApp, cookie: &str) -> TestResponse {
    app.get_with("/account/import", &[("cookie", cookie)]).await
}

async fn set_job(app: &TestApp, uid: i64, sql: &'static str) {
    sqlx::query(sql).bind(uid).execute(&app.db).await.unwrap();
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn import_page_shows_progress(pool: PgPool) {
    let app = TestApp::new(pool);
    let (uid, cookie) = user_with_cookie(&app, 1, "alice").await;

    let r = page(&app, &cookie).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("name=\"lastfm_username\""));
    assert!(r
        .body
        .contains("Your Last.fm profile must be public while the import runs."));
    assert!(!r.body.contains("http-equiv=\"refresh\""));
    assert!(!r.body.contains("Importing "));

    hbfm::import::start(&app.db, &*app.clock, uid, "rj")
        .await
        .unwrap();
    let r = page(&app, &cookie).await;
    assert!(r.body.contains("Importing rj: starting"), "{}", r.body);
    assert!(r
        .body
        .contains("<meta http-equiv=\"refresh\" content=\"10\">"));

    set_job(&app, uid, "UPDATE import_jobs SET status='running', total_pages=5, pages_done=2, imported=321 WHERE user_id = $1").await;
    let r = page(&app, &cookie).await;
    assert!(
        r.body
            .contains("Importing rj: page 2 of 5, 321 plays so far."),
        "{}",
        r.body
    );
    assert!(r.body.contains("http-equiv=\"refresh\""));

    set_job(
        &app,
        uid,
        "UPDATE import_jobs SET status='done' WHERE user_id = $1",
    )
    .await;
    let r = page(&app, &cookie).await;
    assert!(r.body.contains("Imported 321 plays from rj."));
    assert!(r.body.contains("loved tracks"));
    assert!(!r.body.contains("http-equiv=\"refresh\""));

    set_job(
        &app,
        uid,
        "UPDATE import_jobs SET status='cancelled' WHERE user_id = $1",
    )
    .await;
    let r = page(&app, &cookie).await;
    assert!(r.body.contains("name=\"lastfm_username\""));
    assert!(!r.body.contains("Importing rj"));
    assert!(!r.body.contains("Imported 321"));
    assert!(!r.body.contains("http-equiv=\"refresh\""));
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn starting_import_queues_job(pool: PgPool) {
    let app = TestApp::new(pool);
    let (uid, cookie) = user_with_cookie(&app, 1, "alice").await;
    let r = app
        .post_form_with(
            "/account/import",
            &[("cookie", &cookie)],
            &[("lastfm_username", "rj")],
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(r.headers["location"], "/account/import");
    let st = hbfm::import::status(&app.db, uid).await.unwrap().unwrap();
    assert_eq!(st.status, "queued");
    assert_eq!(st.lastfm_username.as_deref(), Some("rj"));
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn bad_username_400(pool: PgPool) {
    let app = TestApp::new(pool);
    let (uid, cookie) = user_with_cookie(&app, 1, "alice").await;
    let r = app
        .post_form_with(
            "/account/import",
            &[("cookie", &cookie)],
            &[("lastfm_username", "no good!")],
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.body.contains("That is not a valid Last.fm username."));
    assert!(hbfm::import::status(&app.db, uid).await.unwrap().is_none());
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn foreign_origin_post_403(pool: PgPool) {
    let app = TestApp::new(pool);
    let (uid, cookie) = user_with_cookie(&app, 1, "alice").await;
    let r = app
        .post_form_with(
            "/account/import",
            &[("cookie", &cookie), FOREIGN],
            &[("lastfm_username", "rj")],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert!(hbfm::import::status(&app.db, uid).await.unwrap().is_none());
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn disabled_without_api_key(pool: PgPool) {
    let mut app = TestApp::new(pool);
    app.state.lastfm = None;
    app.router = hbfm::router(app.state.clone());
    let (uid, cookie) = user_with_cookie(&app, 1, "alice").await;
    let r = page(&app, &cookie).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r
        .body
        .contains("Importing from Last.fm is not available right now."));
    assert!(!r.body.contains("name=\"lastfm_username\""));
    let r = app
        .post_form_with(
            "/account/import",
            &[("cookie", &cookie)],
            &[("lastfm_username", "rj")],
        )
        .await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(r
        .body
        .contains("Importing from Last.fm is not available right now."));
    assert!(hbfm::import::status(&app.db, uid).await.unwrap().is_none());
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn failed_job_shows_reason_and_retry(pool: PgPool) {
    let app = TestApp::new(pool);
    let (uid, cookie) = user_with_cookie(&app, 1, "alice").await;
    hbfm::import::start(&app.db, &*app.clock, uid, "rj")
        .await
        .unwrap();
    set_job(&app, uid, "UPDATE import_jobs SET status='failed', error='This Last.fm profile is private.' WHERE user_id = $1").await;
    let r = page(&app, &cookie).await;
    assert!(r.body.contains("This Last.fm profile is private."));
    assert!(r.body.contains("Try again"));
    assert!(!r.body.contains("http-equiv=\"refresh\""));
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn import_page_requires_login(pool: PgPool) {
    let app = TestApp::new(pool);
    let r = app.get("/account/import").await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert!(r.headers["location"]
        .to_str()
        .unwrap()
        .starts_with("/login"));
}
