//! Handlers for login, logout and the application approval page.

use askama::Template;
use axum::{
    extract::{Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{Html, IntoResponse, Redirect, Response},
    Form,
};
use serde::Deserialize;

use super::session::{self, CurrentUser};
use crate::api::auth::{approve_token, ApproveError};
use crate::login::LoginError;
use crate::state::AppState;
use crate::users;

#[derive(Template)]
#[template(path = "login.html")]
struct LoginPage<'a> {
    error: Option<&'a str>,
    next: &'a str,
}

#[derive(Template)]
#[template(path = "approve.html")]
struct ApprovePage<'a> {
    app_name: &'a str,
    username: &'a str,
    token: &'a str,
}

#[derive(Template)]
#[template(path = "approved.html")]
struct ApprovedPage;

#[derive(Template)]
#[template(path = "error.html")]
struct ErrorPage<'a> {
    message: &'a str,
}

fn render<T: Template>(status: StatusCode, page: T) -> Response {
    match page.render() {
        Ok(body) => (status, Html(body)).into_response(),
        Err(e) => {
            tracing::error!("template error: {e}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

fn error_page(status: StatusCode, message: &str) -> Response {
    render(status, ErrorPage { message })
}

#[derive(Deserialize)]
pub struct NextQuery {
    #[serde(default)]
    next: String,
}

pub async fn login_form(Query(q): Query<NextQuery>) -> Response {
    render(
        StatusCode::OK,
        LoginPage {
            error: None,
            next: session::safe_next(&q.next),
        },
    )
}

#[derive(Deserialize)]
pub struct LoginForm {
    #[serde(default)]
    login: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    next: String,
}

pub async fn login(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<LoginForm>,
) -> Response {
    if let Err(status) = session::check_origin(&state.config, &headers) {
        return status.into_response();
    }
    let next = session::safe_next(&form.next);
    let page = |status, error| {
        render(
            status,
            LoginPage {
                error: Some(error),
                next,
            },
        )
    };

    let found = users::authenticate(&state.db, &*state.login, &form.login, &form.password).await;
    let provider_user = match found {
        Ok(Some(u)) => u,
        Ok(None) => return page(StatusCode::UNAUTHORIZED, "Wrong username or password."),
        Err(e) => {
            log_provider_error(&e);
            return page(
                StatusCode::SERVICE_UNAVAILABLE,
                "Login is unavailable right now, try again later.",
            );
        }
    };
    let user = match users::find_or_create(&state.db, &provider_user, &form.login).await {
        Ok(u) => u,
        Err(e) => {
            tracing::warn!("could not find or create user: {e}");
            return page(
                StatusCode::SERVICE_UNAVAILABLE,
                "Login is unavailable right now, try again later.",
            );
        }
    };
    let id = match session::create(&state.db, user.id, state.clock.now()).await {
        Ok(id) => id,
        Err(e) => {
            tracing::warn!("could not create web session: {e}");
            return page(
                StatusCode::SERVICE_UNAVAILABLE,
                "Login is unavailable right now, try again later.",
            );
        }
    };
    (
        [(header::SET_COOKIE, session::set_cookie(&state.config, &id))],
        Redirect::to(next),
    )
        .into_response()
}

fn log_provider_error(e: &LoginError) {
    tracing::warn!("login provider failed: {e}");
}

pub async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(status) = session::check_origin(&state.config, &headers) {
        return status.into_response();
    }
    if let Some(id) = session::cookie_id(&headers) {
        if let Err(e) = session::delete(&state.db, &id).await {
            tracing::warn!("could not delete web session: {e}");
        }
    }
    (
        [(header::SET_COOKIE, session::clear_cookie(&state.config))],
        Redirect::to("/login"),
    )
        .into_response()
}

#[derive(Deserialize)]
pub struct ApproveQuery {
    #[serde(default)]
    api_key: String,
    #[serde(default)]
    token: String,
}

type TokenApp = (String, Option<String>, bool, chrono::DateTime<chrono::Utc>);

fn expired() -> Response {
    error_page(
        StatusCode::BAD_REQUEST,
        "This link has expired. Start the connection again from your player.",
    )
}

pub async fn approve_form(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Query(q): Query<ApproveQuery>,
) -> Response {
    if q.token.is_empty() {
        return error_page(
            StatusCode::BAD_REQUEST,
            "This link is incomplete. Start the connection again from your player.",
        );
    }
    // The page names the application that owns the token, which is the one
    // that will receive the session.
    let row: Result<Option<TokenApp>, _> = sqlx::query_as(
        "SELECT a.api_key, a.name, a.blocked, t.created_at
             FROM auth_tokens t JOIN applications a ON a.id = t.application_id
             WHERE t.token = $1",
    )
    .bind(&q.token)
    .fetch_optional(&state.db)
    .await;
    let (api_key, name, blocked, created_at) = match row {
        Ok(Some(r)) => r,
        Ok(None) => return expired(),
        Err(e) => {
            tracing::warn!("database error on approval page: {e}");
            return error_page(
                StatusCode::SERVICE_UNAVAILABLE,
                "Something went wrong on our side, try again later.",
            );
        }
    };
    let age = state.clock.now() - created_at;
    if blocked
        || api_key != q.api_key
        || age > chrono::Duration::minutes(crate::api::auth::TOKEN_LIFETIME_MINUTES)
    {
        return expired();
    }
    let name = name
        .as_deref()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or("an application");
    render(
        StatusCode::OK,
        ApprovePage {
            app_name: name,
            username: &user.username,
            token: &q.token,
        },
    )
}

#[derive(Deserialize)]
pub struct ApproveForm {
    #[serde(default)]
    token: String,
}

pub async fn approve(
    State(state): State<AppState>,
    _origin: session::SameOrigin,
    CurrentUser(user): CurrentUser,
    Form(form): Form<ApproveForm>,
) -> Response {
    match approve_token(&state.db, &*state.clock, &form.token, user.id).await {
        Ok(()) => render(StatusCode::OK, ApprovedPage),
        Err(ApproveError::Unknown | ApproveError::Expired) => error_page(
            StatusCode::BAD_REQUEST,
            "This link has expired. Start the connection again from your player.",
        ),
        Err(ApproveError::Db) => error_page(
            StatusCode::SERVICE_UNAVAILABLE,
            "Something went wrong on our side, try again later.",
        ),
    }
}
