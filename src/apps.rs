use sqlx::PgPool;

use crate::api::response::ApiError;
use crate::cache::Caches;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Application {
    pub id: i64,
    pub api_key: String,
    pub secret: Option<String>,
    pub name: Option<String>,
    pub blocked: bool,
}

fn db_error(_: sqlx::Error) -> ApiError {
    ApiError::new(8)
}

/// Look up an application by API key, recording unknown keys (without a
/// secret). Blocked keys give error 26, an empty key error 10.
pub async fn resolve(db: &PgPool, caches: &Caches, api_key: &str) -> Result<Application, ApiError> {
    if api_key.is_empty() {
        return Err(ApiError::new(10));
    }
    if let Some(app) = caches.app(api_key).await {
        return Ok(app);
    }
    let ticket = caches.ticket();
    caches.count_apps_query();
    sqlx::query("INSERT INTO applications (api_key) VALUES ($1) ON CONFLICT (api_key) DO NOTHING")
        .bind(api_key)
        .execute(db)
        .await
        .map_err(db_error)?;
    let app: Application = sqlx::query_as(
        "SELECT id, api_key, secret, name, blocked FROM applications WHERE api_key = $1",
    )
    .bind(api_key)
    .fetch_one(db)
    .await
    .map_err(db_error)?;
    if app.blocked {
        return Err(ApiError::new(26));
    }
    caches.put_app(ticket, app.clone()).await;
    Ok(app)
}

/// 32 lowercase hex characters from the thread CSPRNG (tokens, keys, secrets).
pub fn random_hex() -> String {
    format!("{:032x}", rand::random::<u128>())
}

/// Register a named application; returns (api_key, secret).
pub async fn register(db: &PgPool, name: &str) -> anyhow::Result<(String, String)> {
    let (key, secret) = (random_hex(), random_hex());
    sqlx::query("INSERT INTO applications (api_key, secret, name) VALUES ($1, $2, $3)")
        .bind(&key)
        .bind(&secret)
        .bind(name)
        .execute(db)
        .await?;
    Ok((key, secret))
}

/// Block an API key; false if there is no such key.
pub async fn block(db: &PgPool, api_key: &str) -> anyhow::Result<bool> {
    let r = sqlx::query("UPDATE applications SET blocked = true WHERE api_key = $1")
        .bind(api_key)
        .execute(db)
        .await?;
    Ok(r.rows_affected() > 0)
}

/// Block an API key from inside the running server: the key is refused on
/// the very next request.
pub async fn block_in_process(db: &PgPool, caches: &Caches, api_key: &str) -> anyhow::Result<bool> {
    let found = block(db, api_key).await?;
    caches.forget_app(api_key).await;
    Ok(found)
}
