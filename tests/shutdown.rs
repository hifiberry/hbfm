mod common;

use std::time::Duration;

use common::TestApp;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;

/// Let the task reach its idle wait, cancel, and expect it to return.
async fn stops_on_cancel<F>(spawn: impl FnOnce(CancellationToken) -> F)
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    let token = CancellationToken::new();
    let handle = tokio::spawn(spawn(token.clone()));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !handle.is_finished(),
        "task must keep running until cancelled"
    );
    token.cancel();
    tokio::time::timeout(Duration::from_secs(3), handle)
        .await
        .expect("task did not stop within 3 s of cancel")
        .unwrap();
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn worker_stops_on_cancel(pool: PgPool) {
    let app = TestApp::new(pool);
    let state = app.state.clone();
    stops_on_cancel(|t| hbfm::import::run(state, t)).await;
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn daily_job_stops_on_cancel(pool: PgPool) {
    let app = TestApp::new(pool);
    let state = app.state.clone();
    stops_on_cancel(|t| hbfm::maintenance::run_daily(state, t)).await;
}
