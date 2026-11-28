mod common;

use axum::http::StatusCode;
use common::TestApp;
use sqlx::PgPool;

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn health_ok(pool: PgPool) {
    let app = TestApp::new(pool);
    let resp = app.get("/health").await;
    assert_eq!(resp.status, StatusCode::OK);
    assert_eq!(resp.body, "ok");
}
