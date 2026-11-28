use std::net::SocketAddr;

use anyhow::{Context, Result};

#[derive(Debug, Clone)]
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
