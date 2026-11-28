//! Handlers for login, logout, the approval page, history and account.

use askama::Template;
use axum::{
    extract::{ConnectInfo, Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{Html, IntoResponse, Redirect, Response},
    Extension, Form,
};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Deserialize;
use std::net::SocketAddr;

use super::session::{self, CurrentUser};
use crate::api::auth::{approve_token, ApproveError};
use crate::scrobbles;
use crate::state::AppState;
use crate::users::{self, AuthError};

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
#[template(path = "deleted.html")]
struct DeletedPage;

#[derive(Template)]
#[template(path = "privacy.html")]
struct PrivacyPage;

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

/// The page for a failure on hbfm's side (database unreachable and so on).
pub(super) fn unavailable() -> Response {
    error_page(
        StatusCode::SERVICE_UNAVAILABLE,
        "Something went wrong on our side, try again later.",
    )
}

pub async fn privacy() -> Response {
    render(StatusCode::OK, PrivacyPage)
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
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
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

    let ip = crate::ratelimit::client_ip(
        &headers,
        peer.map(|Extension(ConnectInfo(a))| a),
        state.config.trust_forwarded,
    );
    if !state
        .limits
        .check_login(ip, &form.login, state.clock.now())
        .await
    {
        return page(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many login attempts. Try again in a few minutes.",
        );
    }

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

fn log_provider_error(e: &AuthError) {
    tracing::warn!("could not check a login: {e}");
}

pub async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(status) = session::check_origin(&state.config, &headers) {
        return status.into_response();
    }
    if let Some(id) = session::cookie_id(&headers) {
        if let Err(e) = session::delete(&state.db, &state.caches, &id).await {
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

const PAGE_SIZE: i64 = 50;

fn fmt_time(t: DateTime<Utc>) -> String {
    t.format("%Y-%m-%d %H:%M").to_string()
}

struct PlayView {
    track: String,
    artist: String,
    album: Option<String>,
    when: String,
    loved: bool,
}

struct NowView {
    track: String,
    artist: String,
    album: Option<String>,
}

#[derive(Template)]
#[template(path = "history.html")]
struct HistoryPage<'a> {
    username: &'a str,
    q: &'a str,
    now_playing: Option<NowView>,
    rows: Vec<PlayView>,
    older: Option<String>,
}

#[derive(Deserialize)]
pub struct HistoryQuery {
    #[serde(default)]
    before: String,
    #[serde(default)]
    q: String,
}

/// `<rfc3339>,<id>`; anything else is treated as no cursor.
fn parse_cursor(s: &str) -> Option<(DateTime<Utc>, i64)> {
    let (at, id) = s.split_once(',')?;
    let at = DateTime::parse_from_rfc3339(at).ok()?.with_timezone(&Utc);
    Some((at, id.parse().ok()?))
}

pub async fn history(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Query(query): Query<HistoryQuery>,
) -> Response {
    let q = query.q.trim();
    let q_opt = (!q.is_empty()).then_some(q);
    let before = parse_cursor(&query.before);
    let found = if before.is_none() && q_opt.is_none() {
        scrobbles::history_head(&state.db, &state.caches, user.id, PAGE_SIZE + 1)
            .await
            .map(|rows| rows.as_ref().clone())
    } else {
        scrobbles::history(&state.db, user.id, before, q_opt, PAGE_SIZE + 1).await
    };
    let mut rows = match found {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("could not load history: {e}");
            return error_page(
                StatusCode::SERVICE_UNAVAILABLE,
                "Something went wrong on our side, try again later.",
            );
        }
    };
    let has_more = rows.len() as i64 > PAGE_SIZE;
    rows.truncate(PAGE_SIZE as usize);
    let older = match (has_more, rows.last()) {
        (true, Some(last)) => {
            let cursor = format!(
                "{},{}",
                last.played_at.to_rfc3339_opts(SecondsFormat::Micros, true),
                last.id
            );
            let mut href = format!(
                "/?before={}",
                form_urlencoded::byte_serialize(cursor.as_bytes()).collect::<String>()
            );
            if !q.is_empty() {
                href.push_str("&q=");
                href.extend(form_urlencoded::byte_serialize(q.as_bytes()));
            }
            Some(href)
        }
        _ => None,
    };
    let now_playing = state
        .now_playing
        .get(user.id, state.clock.now())
        .await
        .map(|n| NowView {
            track: n.track,
            artist: n.artist,
            album: n.album,
        });
    let rows = rows
        .into_iter()
        .map(|r| PlayView {
            track: r.track,
            artist: r.artist,
            album: r.album,
            when: fmt_time(r.played_at),
            loved: r.loved,
        })
        .collect();
    render(
        StatusCode::OK,
        HistoryPage {
            username: &user.username,
            q,
            now_playing,
            rows,
            older,
        },
    )
}

struct DeviceView {
    id: i64,
    name: String,
    key_start: String,
    created: String,
    last_used: Option<String>,
}

#[derive(Template)]
#[template(path = "account.html")]
struct AccountPage<'a> {
    username: &'a str,
    notice: Option<&'a str>,
    error: Option<&'a str>,
    devices: Vec<DeviceView>,
}

type DeviceRow = (i64, String, String, DateTime<Utc>, Option<DateTime<Utc>>);

async fn account_page(
    state: &AppState,
    status: StatusCode,
    username: &str,
    user_id: i64,
    notice: Option<&str>,
    error: Option<&str>,
) -> Response {
    let rows: Result<Vec<DeviceRow>, _> = sqlx::query_as(
        "SELECT s.id, left(s.session_key, 8), COALESCE(NULLIF(trim(a.name), ''), a.api_key),
                s.created_at, s.last_used_at
         FROM api_sessions s JOIN applications a ON a.id = s.application_id
         WHERE s.user_id = $1
         ORDER BY s.created_at DESC, s.id",
    )
    .bind(user_id)
    .fetch_all(&state.db)
    .await;
    let rows = match rows {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("could not load devices: {e}");
            return error_page(
                StatusCode::SERVICE_UNAVAILABLE,
                "Something went wrong on our side, try again later.",
            );
        }
    };
    let devices = rows
        .into_iter()
        .map(|(id, key_start, name, created, last)| DeviceView {
            id,
            key_start,
            name,
            created: fmt_time(created),
            last_used: last.map(fmt_time),
        })
        .collect();
    render(
        status,
        AccountPage {
            username,
            notice,
            error,
            devices,
        },
    )
}

pub async fn account(State(state): State<AppState>, CurrentUser(user): CurrentUser) -> Response {
    account_page(&state, StatusCode::OK, &user.username, user.id, None, None).await
}

#[derive(Deserialize)]
pub struct UsernameForm {
    #[serde(default)]
    username: String,
}

pub async fn change_username(
    State(state): State<AppState>,
    _origin: session::SameOrigin,
    CurrentUser(user): CurrentUser,
    Form(form): Form<UsernameForm>,
) -> Response {
    let cleaned = users::clean_username(&form.username);
    let refuse = |status, msg: &'static str| {
        account_page(&state, status, &user.username, user.id, None, Some(msg))
    };
    if cleaned.chars().count() < 2 {
        return refuse(
            StatusCode::BAD_REQUEST,
            "A username needs at least 2 letters or digits.",
        )
        .await;
    }
    if cleaned.starts_with("deleted-") {
        return refuse(StatusCode::BAD_REQUEST, "That name is reserved.").await;
    }
    match users::rename(&state.db, user.id, &cleaned).await {
        // The account vanished after the session lookup: treat as logged out.
        Ok(0) => Redirect::to("/login").into_response(),
        Ok(_) => {
            state.caches.forget_user_sessions(user.id).await;
            let notice = if cleaned == form.username {
                format!("Your username is now {cleaned}.")
            } else {
                format!("Your username is now {cleaned} (adjusted from what you typed).")
            };
            account_page(
                &state,
                StatusCode::OK,
                &cleaned,
                user.id,
                Some(&notice),
                None,
            )
            .await
        }
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {
            refuse(StatusCode::CONFLICT, "That name is taken.").await
        }
        Err(e) => {
            tracing::warn!("could not change username: {e}");
            refuse(
                StatusCode::SERVICE_UNAVAILABLE,
                "Something went wrong on our side, try again later.",
            )
            .await
        }
    }
}

#[derive(Deserialize)]
pub struct DeleteForm {
    #[serde(default)]
    confirm: String,
}

pub async fn delete_account(
    State(state): State<AppState>,
    _origin: session::SameOrigin,
    CurrentUser(user): CurrentUser,
    Form(form): Form<DeleteForm>,
) -> Response {
    if form.confirm.trim() != user.username {
        return account_page(
            &state,
            StatusCode::BAD_REQUEST,
            &user.username,
            user.id,
            None,
            Some("Type your username to confirm."),
        )
        .await;
    }
    if let Err(e) = crate::anonymise::anonymise(&state, user.id).await {
        tracing::error!("could not delete an account: {e}");
        return unavailable();
    }
    (
        [(header::SET_COOKIE, session::clear_cookie(&state.config))],
        render(StatusCode::OK, DeletedPage),
    )
        .into_response()
}

pub async fn revoke_session(
    State(state): State<AppState>,
    _origin: session::SameOrigin,
    CurrentUser(user): CurrentUser,
    Path(id): Path<String>,
) -> Response {
    let not_found = || error_page(StatusCode::NOT_FOUND, "No such connected device.");
    let Ok(id) = id.parse::<i64>() else {
        return not_found();
    };
    let deleted: Result<Option<String>, _> = sqlx::query_scalar(
        "DELETE FROM api_sessions WHERE id = $1 AND user_id = $2 RETURNING session_key",
    )
    .bind(id)
    .bind(user.id)
    .fetch_optional(&state.db)
    .await;
    match deleted {
        Ok(Some(key)) => {
            state.caches.forget_api_session(&key).await;
            Redirect::to("/account").into_response()
        }
        Ok(None) => not_found(),
        Err(e) => {
            tracing::warn!("could not revoke session: {e}");
            unavailable()
        }
    }
}

#[derive(Template)]
#[template(path = "import.html")]
struct ImportPage<'a> {
    username: &'a str,
    available: bool,
    refresh: bool,
    retry: bool,
    loved_note: bool,
    status_line: Option<String>,
    job_error: Option<String>,
    form_error: Option<&'a str>,
    prefill: &'a str,
}

fn import_unavailable(username: &str, status: StatusCode) -> Response {
    render(
        status,
        ImportPage {
            username,
            available: false,
            refresh: false,
            retry: false,
            loved_note: false,
            status_line: None,
            job_error: None,
            form_error: None,
            prefill: "",
        },
    )
}

async fn import_view(
    state: &AppState,
    http: StatusCode,
    user: &users::User,
    form_error: Option<&str>,
    prefill: Option<&str>,
) -> Response {
    let job = match crate::import::status(&state.db, user.id).await {
        Ok(j) => j,
        Err(e) => {
            tracing::warn!("could not load import status: {e}");
            return unavailable();
        }
    };
    let name = |j: &crate::import::JobStatus| j.lastfm_username.clone().unwrap_or_default();
    let mut page = ImportPage {
        username: &user.username,
        available: true,
        refresh: false,
        retry: false,
        loved_note: false,
        status_line: None,
        job_error: None,
        form_error,
        prefill: prefill.unwrap_or(""),
    };
    let last_name;
    if let Some(j) = &job {
        last_name = name(j);
        match j.status.as_str() {
            "queued" | "running" => {
                page.refresh = true;
                page.status_line = Some(match j.total_pages {
                    Some(total) => format!(
                        "Importing {last_name}: page {} of {total}, {} plays so far.",
                        j.pages_done, j.imported
                    ),
                    None => format!("Importing {last_name}: starting\u{2026}"),
                });
            }
            "done" => {
                page.loved_note = true;
                page.status_line = Some(format!("Imported {} plays from {last_name}.", j.imported));
            }
            "failed" => {
                page.retry = true;
                page.job_error = j.error.clone();
                if prefill.is_none() {
                    page.prefill = &last_name;
                }
            }
            _ => {}
        }
    }
    render(http, page)
}

pub async fn import_page(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> Response {
    if state.lastfm.is_none() {
        return import_unavailable(&user.username, StatusCode::OK);
    }
    import_view(&state, StatusCode::OK, &user, None, None).await
}

#[derive(Deserialize)]
pub struct ImportForm {
    #[serde(default)]
    lastfm_username: String,
}

pub async fn import_start(
    State(state): State<AppState>,
    _origin: session::SameOrigin,
    CurrentUser(user): CurrentUser,
    Form(form): Form<ImportForm>,
) -> Response {
    if state.lastfm.is_none() {
        return import_unavailable(&user.username, StatusCode::SERVICE_UNAVAILABLE);
    }
    match crate::import::start(&state.db, &*state.clock, user.id, &form.lastfm_username).await {
        Ok(()) => Redirect::to("/account/import").into_response(),
        Err(e) if e.downcast_ref::<crate::import::ImportError>().is_some() => {
            import_view(
                &state,
                StatusCode::BAD_REQUEST,
                &user,
                Some("That is not a valid Last.fm username."),
                Some(&form.lastfm_username),
            )
            .await
        }
        Err(e) => {
            tracing::warn!("could not start import: {e}");
            unavailable()
        }
    }
}

fn download(
    state: &AppState,
    user: &users::User,
    ext: &str,
    mime: &'static str,
    body: axum::body::Body,
) -> Response {
    let day = state.clock.now().format("%Y%m%d");
    (
        [
            (header::CONTENT_TYPE, mime.to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!(
                    "attachment; filename=\"hbfm-{}-{day}.{ext}\"",
                    user.username
                ),
            ),
        ],
        body,
    )
        .into_response()
}

/// The 429 page when no export slot is free.
fn export_busy() -> Response {
    let mut r = error_page(
        StatusCode::TOO_MANY_REQUESTS,
        "An export is already running. Try again in a minute.",
    );
    r.headers_mut()
        .insert(header::RETRY_AFTER, header::HeaderValue::from_static("60"));
    r
}

pub async fn export_json(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> Response {
    let Some(permit) = state.exports.try_acquire(user.id) else {
        return export_busy();
    };
    let body = crate::export::json_body(
        permit,
        state.db.clone(),
        user.id,
        user.username.clone(),
        state.clock.now(),
    );
    download(&state, &user, "json", "application/json", body)
}

pub async fn export_csv(State(state): State<AppState>, CurrentUser(user): CurrentUser) -> Response {
    let Some(permit) = state.exports.try_acquire(user.id) else {
        return export_busy();
    };
    let body = crate::export::csv_body(permit, state.db.clone(), user.id);
    download(&state, &user, "csv", "text/csv; charset=utf-8", body)
}
