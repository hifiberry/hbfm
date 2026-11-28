use sqlx::PgPool;

use crate::login::ProviderUser;

const MAX_USERNAME: usize = 32;
const MAX_ATTEMPTS: u32 = 10_000;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct User {
    pub id: i64,
    pub username: String,
    pub email: Option<String>,
    pub display_name: Option<String>,
}

/// Reduce text to the characters usernames may hold: lowercase `a-z`,
/// `0-9`, `_` and `-`, with every other run collapsed to a single dash, no
/// leading or trailing dash, at most 32 characters. May be empty or short.
pub fn clean_username(source: &str) -> String {
    let mut out = String::new();
    let mut pending_dash = false;
    for c in source.to_lowercase().chars() {
        if matches!(c, 'a'..='z' | '0'..='9' | '_') {
            if pending_dash && !out.is_empty() {
                out.push('-');
            }
            pending_dash = false;
            out.push(c);
        } else {
            pending_dash = true;
        }
    }
    // A literal '-' in the source also counts as a separator above, so the
    // result never has leading, trailing or repeated dashes.
    out.truncate(MAX_USERNAME);
    out.truncate(out.trim_end_matches('-').len());
    out
}

/// The username a new account would like, before uniqueness is resolved.
pub fn base_username(p: &ProviderUser, typed_login: &str) -> String {
    let slug = p.slug.as_deref().filter(|s| !s.trim().is_empty());
    let source = match slug {
        Some(s) => s,
        None if !typed_login.contains('@') && !typed_login.trim().is_empty() => typed_login,
        None => p.email.split('@').next().unwrap_or(""),
    };
    let out = clean_username(source);
    if out.chars().count() < 2 {
        "user".to_string()
    } else {
        out
    }
}

fn candidate(base: &str, n: u32) -> String {
    let mut base = base.to_string();
    if base.starts_with("deleted-") {
        base = format!("u-{base}");
    }
    if n == 1 {
        base.truncate(MAX_USERNAME);
        return base.trim_end_matches('-').to_string();
    }
    let suffix = format!("-{n}");
    base.truncate(MAX_USERNAME - suffix.len());
    format!("{}{suffix}", base.trim_end_matches('-'))
}

pub async fn find_or_create(
    db: &PgPool,
    p: &ProviderUser,
    typed_login: &str,
) -> anyhow::Result<User> {
    // A successful login proves the provider account exists, so a pending
    // disappearance (and its deletion notice) is called off.
    let refreshed: Option<User> = sqlx::query_as("UPDATE users SET email = $2, display_name = $3,
                missing_since = NULL, deletion_notice_sent_at = NULL
         WHERE provider_user_id = $1 AND deleted_at IS NULL RETURNING id, username, email, display_name")
    .bind(p.id)
    .bind(&p.email)
    .bind(&p.name)
    .fetch_optional(db)
    .await?;
    if let Some(user) = refreshed {
        return Ok(user);
    }

    let base = base_username(p, typed_login);
    for n in 1..=MAX_ATTEMPTS {
        let inserted: Option<User> = sqlx::query_as("INSERT INTO users (provider_user_id, username, email, display_name)
             VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING RETURNING id, username, email, display_name")
        .bind(p.id)
        .bind(candidate(&base, n))
        .bind(&p.email)
        .bind(&p.name)
        .fetch_optional(db)
        .await?;
        if let Some(user) = inserted {
            return Ok(user);
        }
        // Either the username is taken, or a concurrent first login created
        // this provider user; the latter is a plain lookup.
        if let Some(user) = sqlx::query_as("SELECT id, username, email, display_name FROM users WHERE provider_user_id = $1 AND deleted_at IS NULL")
        .bind(p.id)
        .fetch_optional(db)
        .await?
        {
            return Ok(user);
        }
    }
    anyhow::bail!("no free username found for provider user {}", p.id)
}

pub async fn by_username(db: &PgPool, username: &str) -> Result<Option<User>, sqlx::Error> {
    sqlx::query_as("SELECT id, username, email, display_name FROM users WHERE username = $1 AND deleted_at IS NULL")
    .bind(username)
    .fetch_optional(db)
    .await
}

pub async fn by_id<'e, E>(db: E, id: i64) -> Result<Option<User>, sqlx::Error>
where
    E: sqlx::Executor<'e, Database = sqlx::Postgres>,
{
    sqlx::query_as(
        "SELECT id, username, email, display_name FROM users WHERE id = $1 AND deleted_at IS NULL",
    )
    .bind(id)
    .fetch_optional(db)
    .await
}

/// Why a login could not be checked (as opposed to being wrong).
#[derive(Debug)]
pub enum AuthError {
    Provider(crate::login::LoginError),
    Database(sqlx::Error),
}

impl std::fmt::Display for AuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AuthError::Provider(e) => write!(f, "{e}"),
            AuthError::Database(e) => write!(f, "database error during login: {e}"),
        }
    }
}

impl std::error::Error for AuthError {}

/// Check a login against the provider. When the typed name is not accepted
/// but is an hbfm username, retry with the stored email (the provider knows
/// emails). `Ok(None)` means wrong credentials.
pub async fn authenticate(
    db: &PgPool,
    provider: &dyn crate::login::LoginProvider,
    name: &str,
    password: &str,
) -> Result<Option<ProviderUser>, AuthError> {
    let found = provider
        .authenticate(name, password)
        .await
        .map_err(AuthError::Provider)?;
    if found.is_some() {
        return Ok(found);
    }
    let stored = by_username(db, name).await.map_err(AuthError::Database)?;
    match stored.and_then(|u| u.email) {
        Some(email) => provider
            .authenticate(&email, password)
            .await
            .map_err(AuthError::Provider),
        None => Ok(None),
    }
}

/// Change a live user's username; returns the number of rows changed (0 when
/// the account is gone or deleted). A taken name is a unique violation.
pub async fn rename(db: &PgPool, id: i64, username: &str) -> Result<u64, sqlx::Error> {
    let r = sqlx::query("UPDATE users SET username = $2 WHERE id = $1 AND deleted_at IS NULL")
        .bind(id)
        .bind(username)
        .execute(db)
        .await?;
    Ok(r.rows_affected())
}
