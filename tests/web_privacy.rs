mod common;

use axum::http::{header, StatusCode};
use common::TestApp;
use sqlx::PgPool;

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn privacy_page_public(pool: PgPool) {
    let app = TestApp::new(pool);
    let r = app.get("/privacy").await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("Draft — to be reviewed before launch."));
    assert_eq!(r.headers.get(header::CACHE_CONTROL).unwrap(), "no-store");
    assert!(r
        .headers
        .get(header::CONTENT_SECURITY_POLICY)
        .unwrap()
        .to_str()
        .unwrap()
        .contains("frame-ancestors"));
    assert!(!r.body.contains("http://") && !r.body.contains("https://"));
    assert!(!r.body.contains("<script"));
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn privacy_mentions_anonymisation_and_backups(pool: PgPool) {
    let app = TestApp::new(pool);
    let body = app.get("/privacy").await.body;
    for needle in [
        "anonymise",
        "30 days",
        "backups",
        "EU",
        "download",
        "HiFiBerry support",
        "Last.fm",
        "your Last.fm username",
        "email you if your hifiberry.com account is deleted",
        "your plays and loved tracks",
    ] {
        assert!(body.contains(needle), "missing {needle:?}");
    }
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn footer_links_privacy(pool: PgPool) {
    let app = TestApp::new(pool);
    for uri in ["/login", "/privacy"] {
        let r = app.get(uri).await;
        assert!(r.body.contains(r#"href="/privacy""#), "no footer on {uri}");
    }
}
