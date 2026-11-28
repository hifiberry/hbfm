//! The website: login, logout, approval, history and account pages.

pub mod pages;
pub mod session;

use axum::{
    routing::{get, post},
    Router,
};

use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/", get(pages::history))
        .route("/account", get(pages::account))
        .route("/account/username", post(pages::change_username))
        .route(
            "/account/sessions/{key}/revoke",
            post(pages::revoke_session),
        )
        .route("/login", get(pages::login_form).post(pages::login))
        .route("/logout", post(pages::logout))
        .route("/api/auth", get(pages::approve_form))
        .route("/api/auth/", get(pages::approve_form))
        .route("/api/auth/approve", post(pages::approve))
}
