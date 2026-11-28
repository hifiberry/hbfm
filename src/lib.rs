pub mod api;
pub mod cache;
pub mod config;
pub mod login;
pub mod nowplaying;
pub mod state;

use axum::{extract::State, http::StatusCode, routing::get, Router};

pub use config::Config;
pub use state::{AppState, Clock, SystemClock};

pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!();

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health))
        .with_state(state)
}

async fn health(State(state): State<AppState>) -> Result<&'static str, StatusCode> {
    sqlx::query("SELECT 1")
        .execute(&state.db)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok("ok")
}
