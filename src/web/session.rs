//! Cookie sessions and the `CurrentUser` extractor.

use axum::{
    extract::FromRequestParts,
    http::{header, request::Parts, HeaderMap, Method, StatusCode},
    response::{IntoResponse, Redirect, Response},
};
use chrono::{DateTime, Duration, Utc};
use sqlx::PgPool;

use crate::apps::random_hex;
use crate::cache::Caches;
use crate::config::Config;
use crate::state::AppState;
use crate::users::User;

pub const COOKIE: &str = "hbfm_session";
const LIFETIME_DAYS: i64 = 30;

pub struct CurrentUser(pub User);

/// Create a web session; returns its id.
pub async fn create(db: &PgPool, user_id: i64, now: DateTime<Utc>) -> Result<String, sqlx::Error> {
    // Housekeeping: drop sessions that have run out.
    sqlx::query("DELETE FROM web_sessions WHERE expires_at <= $1")
        .bind(now)
        .execute(db)
        .await?;
    let id = random_hex();
    sqlx::query("INSERT INTO web_sessions (id, user_id, expires_at) VALUES ($1, $2, $3)")
        .bind(&id)
        .bind(user_id)
        .bind(now + Duration::days(LIFETIME_DAYS))
        .execute(db)
        .await?;
    Ok(id)
}

pub async fn delete(db: &PgPool, caches: &Caches, id: &str) -> Result<(), sqlx::Error> {
    let r = sqlx::query("DELETE FROM web_sessions WHERE id = $1")
        .bind(id)
        .execute(db)
        .await;
    // Even when the delete failed, never serve the session again.
    caches.forget_web_session(id).await;
    r?;
    Ok(())
}

/// The session id carried by the request, if any.
pub fn cookie_id(headers: &HeaderMap) -> Option<String> {
    for value in headers.get_all(header::COOKIE) {
        let Ok(value) = value.to_str() else { continue };
        for pair in value.split(';') {
            if let Some((name, id)) = pair.trim().split_once('=') {
                if name == COOKIE {
                    return Some(id.to_string());
                }
            }
        }
    }
    None
}

/// The `Set-Cookie` value that starts a session.
pub fn set_cookie(config: &Config, id: &str) -> String {
    format!(
        "{COOKIE}={id}; HttpOnly; SameSite=Lax; Path=/; Max-Age={}{}",
        LIFETIME_DAYS * 24 * 3600,
        if config.secure_cookies {
            "; Secure"
        } else {
            ""
        }
    )
}

/// The `Set-Cookie` value that clears the session cookie.
pub fn clear_cookie(config: &Config) -> String {
    format!(
        "{COOKIE}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0{}",
        if config.secure_cookies {
            "; Secure"
        } else {
            ""
        }
    )
}

type SessionRow = (i64, String, Option<String>, Option<String>, DateTime<Utc>);

/// The user behind a valid, unexpired session cookie; `Ok(None)` when the
/// request carries no live session. Cached for five minutes; the session's
/// own expiry is still checked on every hit.
pub async fn lookup(state: &AppState, headers: &HeaderMap) -> Result<Option<User>, sqlx::Error> {
    let Some(id) = cookie_id(headers) else {
        return Ok(None);
    };
    let now = state.clock.now();
    if let Some((user, expires_at)) = state.caches.web_session(&id).await {
        return Ok((expires_at > now).then_some(user));
    }
    let ticket = state.caches.ticket();
    let row: Option<SessionRow> = sqlx::query_as(
        "SELECT u.id, u.username, u.email, u.display_name, s.expires_at
             FROM web_sessions s JOIN users u ON u.id = s.user_id
             WHERE s.id = $1 AND s.expires_at > $2 AND u.deleted_at IS NULL",
    )
    .bind(&id)
    .bind(now)
    .fetch_optional(&state.db)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let user = User {
        id: row.0,
        username: row.1,
        email: row.2,
        display_name: row.3,
    };
    state
        .caches
        .put_web_session(ticket, &id, user.clone(), row.4)
        .await;
    Ok(Some(user))
}

impl FromRequestParts<AppState> for CurrentUser {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        match lookup(state, &parts.headers).await {
            Ok(Some(user)) => return Ok(CurrentUser(user)),
            Ok(None) => {}
            Err(e) => {
                tracing::error!("database error looking up a web session: {e}");
                return Err(super::pages::unavailable());
            }
        }
        // Only a GET can be repeated after login; coming back to a POST-only
        // path would be a 405, so a POST starts over at the history page.
        if parts.method != Method::GET && parts.method != Method::HEAD {
            return Err(Redirect::to("/login").into_response());
        }
        let original = parts
            .uri
            .path_and_query()
            .map(|p| p.as_str())
            .unwrap_or("/");
        let next: String = form_urlencoded::byte_serialize(original.as_bytes()).collect();
        Err(Redirect::to(&format!("/login?next={next}")).into_response())
    }
}

/// (scheme, host, port) of an origin or URL, with default ports filled in.
fn origin_parts(url: &str) -> Option<(String, String, u16)> {
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    let authority = rest.split(['/', '?', '#']).next()?;
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if !p.contains(']') => (h, Some(p.parse::<u16>().ok()?)),
        _ => (authority, None),
    };
    if host.is_empty() {
        return None;
    }
    let port = port.unwrap_or(match scheme.as_str() {
        "https" => 443,
        "http" => 80,
        _ => return None,
    });
    Some((scheme, host.to_ascii_lowercase(), port))
}

/// A POST is allowed when it has no `Origin` header, or one that matches
/// `base_url` in scheme, host and port. `Origin: null` is refused.
pub fn check_origin(config: &Config, headers: &HeaderMap) -> Result<(), StatusCode> {
    let Some(value) = headers.get(header::ORIGIN) else {
        return Ok(());
    };
    let theirs = value.to_str().ok().and_then(origin_parts);
    let ours = origin_parts(&config.base_url);
    match (theirs, ours) {
        (Some(a), Some(b)) if a == b => Ok(()),
        _ => Err(StatusCode::FORBIDDEN),
    }
}

/// `next` is only followed when it is a local path: it starts with `/` but
/// not `//`, and holds only visible ASCII and no backslash (browsers strip
/// tabs and newlines and treat `\` as `/`).
pub fn safe_next(next: &str) -> &str {
    let visible = next
        .bytes()
        .all(|b| (0x21..=0x7e).contains(&b) && b != b'\\');
    if visible && next.starts_with('/') && !next.starts_with("//") {
        next
    } else {
        "/"
    }
}

/// Extractor that refuses a POST with a foreign `Origin` header. Put it
/// before `CurrentUser` so the check happens before anything else.
pub struct SameOrigin;

impl FromRequestParts<AppState> for SameOrigin {
    type Rejection = StatusCode;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        check_origin(&state.config, &parts.headers).map(|()| SameOrigin)
    }
}
