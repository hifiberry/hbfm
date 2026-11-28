use std::net::SocketAddr;

use anyhow::{Context, Result};

#[derive(Clone)]
pub struct Config {
    pub database_url: String,
    pub base_url: String,
    pub login_url: String,
    pub login_secret_header: String,
    pub login_secret: String,
    pub bind: SocketAddr,
    pub secure_cookies: bool,
    /// Last.fm API key for imports; unset disables import.
    pub lastfm_api_key: Option<String>,
    /// Login-provider user lookup URL containing `{id}`; unset disables the
    /// daily account check.
    pub login_user_url: Option<String>,
    pub smtp_url: Option<String>,
    pub mail_from: Option<String>,
    /// Trust the rightmost `X-Forwarded-For` entry as the client address.
    pub trust_forwarded: bool,
    /// Maximum number of pooled database connections.
    pub db_pool_size: u32,
}

/// Default of `HBFM_DB_POOL_SIZE`.
pub const DEFAULT_DB_POOL_SIZE: u32 = 10;

/// `HBFM_DB_POOL_SIZE`: a positive number, default 10.
fn pool_size(value: Option<&str>) -> Result<u32> {
    match value {
        None => Ok(DEFAULT_DB_POOL_SIZE),
        Some(v) => match v.trim().parse::<u32>() {
            Ok(n) if n > 0 => Ok(n),
            _ => anyhow::bail!("HBFM_DB_POOL_SIZE must be a positive number"),
        },
    }
}

fn required(name: &str) -> Result<String> {
    std::env::var(name).with_context(|| format!("{name} is not set"))
}

fn optional(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

impl Config {
    pub fn from_env() -> Result<Config> {
        let bind = match std::env::var("HBFM_BIND") {
            Ok(v) => v.parse().context("HBFM_BIND is not a socket address")?,
            Err(_) => "0.0.0.0:8080".parse()?,
        };
        let secure_cookies = match std::env::var("HBFM_SECURE_COOKIES") {
            Ok(v) => v
                .parse()
                .context("HBFM_SECURE_COOKIES must be true or false")?,
            Err(_) => true,
        };
        let trust_forwarded = match std::env::var("HBFM_TRUST_FORWARDED") {
            Ok(v) => v
                .parse()
                .context("HBFM_TRUST_FORWARDED must be true or false")?,
            Err(_) => false,
        };
        let login_user_url = optional("HBFM_LOGIN_USER_URL");
        if let Some(u) = &login_user_url {
            if !u.contains("{id}") {
                anyhow::bail!("HBFM_LOGIN_USER_URL must contain {{id}}");
            }
        }
        Ok(Config {
            database_url: required("HBFM_DATABASE_URL")?,
            base_url: required("HBFM_BASE_URL")?,
            login_url: required("HBFM_LOGIN_URL")?,
            login_secret_header: required("HBFM_LOGIN_SECRET_HEADER")?,
            login_secret: required("HBFM_LOGIN_SECRET")?,
            bind,
            secure_cookies,
            lastfm_api_key: optional("HBFM_LASTFM_API_KEY"),
            login_user_url,
            smtp_url: optional("HBFM_SMTP_URL"),
            mail_from: optional("HBFM_MAIL_FROM"),
            trust_forwarded,
            db_pool_size: pool_size(optional("HBFM_DB_POOL_SIZE").as_deref())?,
        })
    }
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("database_url", &"<redacted>")
            .field("base_url", &self.base_url)
            .field("login_url", &self.login_url)
            .field("login_secret_header", &self.login_secret_header)
            .field("login_secret", &"<redacted>")
            .field("bind", &self.bind)
            .field("secure_cookies", &self.secure_cookies)
            .field(
                "lastfm_api_key",
                &self.lastfm_api_key.as_ref().map(|_| "<redacted>"),
            )
            .field("login_user_url", &self.login_user_url)
            .field("smtp_url", &self.smtp_url.as_ref().map(|_| "<redacted>"))
            .field("mail_from", &self.mail_from)
            .field("trust_forwarded", &self.trust_forwarded)
            .field("db_pool_size", &self.db_pool_size)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::{pool_size, Config};

    #[test]
    fn pool_size_defaults_to_ten_and_must_be_positive() {
        assert_eq!(pool_size(None).unwrap(), 10);
        assert_eq!(pool_size(Some("25")).unwrap(), 25);
        assert!(pool_size(Some("0")).is_err());
        assert!(pool_size(Some("many")).is_err());
    }

    #[test]
    fn debug_redacts_secrets() {
        let config = Config {
            database_url: "postgres://u:dbpass@host/db".into(),
            base_url: "http://localhost".into(),
            login_url: "http://login/verify".into(),
            login_secret_header: "X-Secret".into(),
            login_secret: "topsecret".into(),
            bind: "127.0.0.1:0".parse().unwrap(),
            secure_cookies: true,
            lastfm_api_key: Some("lfmkey123".into()),
            login_user_url: None,
            smtp_url: Some("smtps://mailer:smtppass@smtp.example.org:465".into()),
            mail_from: None,
            trust_forwarded: false,
            db_pool_size: 10,
        };
        let shown = format!("{config:?}");
        for secret in [
            "topsecret",
            "dbpass",
            "lfmkey123",
            "smtppass",
            "smtp.example.org",
        ] {
            assert!(!shown.contains(secret), "{secret} in {shown}");
        }
        assert!(shown.contains("<redacted>"));
        assert!(shown.contains("http://login/verify"));
    }
}
