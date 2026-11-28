pub mod anonymise;
pub mod api;
pub mod apps;
pub mod cache;
pub mod config;
pub mod export;
pub mod import;
pub mod lastfm;
pub mod login;
pub mod mail;
pub mod maintenance;
pub mod normalise;
pub mod nowplaying;
pub mod ratelimit;
pub mod scrobbles;
pub mod state;
pub mod users;
pub mod web;

use axum::{
    extract::State,
    http::StatusCode,
    routing::{get, MethodRouter},
    Router,
};

pub use config::Config;
pub use state::{AppState, Clock, SystemClock};

pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!();

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/2.0/", api_route())
        .route("/2.0", api_route())
        .merge(web::routes())
        .with_state(state)
}

async fn health(State(state): State<AppState>) -> Result<&'static str, StatusCode> {
    sqlx::query("SELECT 1")
        .execute(&state.db)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok("ok")
}

fn api_route() -> MethodRouter<AppState> {
    get(api::handler).post(api::handler)
}
