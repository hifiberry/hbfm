//! The website: login, logout, approval, history and account pages.

pub mod pages;
pub mod session;

use axum::{
    http::{header, HeaderValue},
    middleware,
    response::Response,
    routing::{get, post},
    Router,
};

use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/", get(pages::history))
        .route("/account", get(pages::account))
        .route(
            "/account/import",
            get(pages::import_page).post(pages::import_start),
        )
        .route("/account/export.json", get(pages::export_json))
        .route("/account/export.csv", get(pages::export_csv))
        .route("/account/delete", post(pages::delete_account))
        .route("/account/username", post(pages::change_username))
        .route("/account/sessions/{id}/revoke", post(pages::revoke_session))
        .route("/privacy", get(pages::privacy))
        .route("/login", get(pages::login_form).post(pages::login))
        .route("/logout", post(pages::logout))
        .route("/api/auth", get(pages::approve_form))
        .route("/api/auth/", get(pages::approve_form))
        .route("/api/auth/approve", post(pages::approve))
        .layer(middleware::map_response(web_headers))
}

/// Headers on every web page: never framed (clickjacking on the approval
/// and account forms), and never stored by browsers or proxies, since the
/// pages show a user's own listening and devices.
async fn web_headers(mut response: Response) -> Response {
    let h = response.headers_mut();
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("frame-ancestors 'none'"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
