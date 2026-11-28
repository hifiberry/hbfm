//! The website: login, logout and the application approval page.

pub mod pages;
pub mod session;

use axum::{
    routing::{get, post},
    Router,
};

use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/login", get(pages::login_form).post(pages::login))
        .route("/logout", post(pages::logout))
        .route("/api/auth", get(pages::approve_form))
        .route("/api/auth/", get(pages::approve_form))
        .route("/api/auth/approve", post(pages::approve))
}
