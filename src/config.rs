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
}

fn required(name: &str) -> Result<String> {
    std::env::var(name).with_context(|| format!("{name} is not set"))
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
        Ok(Config {
            database_url: required("HBFM_DATABASE_URL")?,
            base_url: required("HBFM_BASE_URL")?,
            login_url: required("HBFM_LOGIN_URL")?,
            login_secret_header: required("HBFM_LOGIN_SECRET_HEADER")?,
            login_secret: required("HBFM_LOGIN_SECRET")?,
            bind,
            secure_cookies,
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
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::Config;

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
        };
        let shown = format!("{config:?}");
        assert!(!shown.contains("topsecret"), "{shown}");
        assert!(!shown.contains("dbpass"), "{shown}");
        assert!(shown.contains("<redacted>"));
        assert!(shown.contains("http://login/verify"));
    }
}
