use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;

/// A user as identified by the hifiberry.com login provider.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ProviderUser {
    pub id: i64,
    pub email: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub slug: Option<String>,
}

/// The provider could not give a usable answer. Never carries credentials.
#[derive(Debug)]
pub enum LoginError {
    Unreachable(String),
    Unexpected(String),
}

impl fmt::Display for LoginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LoginError::Unreachable(why) => write!(f, "login provider unreachable: {why}"),
            LoginError::Unexpected(why) => write!(f, "login provider answered unexpectedly: {why}"),
        }
    }
}

impl std::error::Error for LoginError {}

#[async_trait]
pub trait LoginProvider: Send + Sync {
    /// `Ok(None)` means wrong credentials; `Err` means the provider is
    /// unreachable or answered unexpectedly.
    async fn authenticate(
        &self,
        login: &str,
        password: &str,
    ) -> Result<Option<ProviderUser>, LoginError>;

    /// Does the hifiberry.com account still exist? `Err` means the provider
    /// could not say; the caller must not treat that as "gone".
    async fn user_exists(&self, provider_user_id: i64) -> Result<bool, LoginError>;
}

pub struct HttpLoginProvider {
    client: reqwest::Client,
    url: String,
    user_url: Option<String>,
    secret_header: String,
    secret: String,
}

impl HttpLoginProvider {
    pub fn new(
        url: String,
        user_url: Option<String>,
        secret_header: String,
        secret: String,
    ) -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            // A redirect on a lookup is an unexpected answer, not a result.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("static reqwest client configuration is valid");
        HttpLoginProvider {
            client,
            url,
            user_url,
            secret_header,
            secret,
        }
    }
}

impl fmt::Debug for HttpLoginProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpLoginProvider")
            .field("url", &self.url)
            .field("secret_header", &self.secret_header)
            .field("secret", &"<redacted>")
            .finish()
    }
}

#[async_trait]
impl LoginProvider for HttpLoginProvider {
    async fn authenticate(
        &self,
        login: &str,
        password: &str,
    ) -> Result<Option<ProviderUser>, LoginError> {
        let response = self
            .client
            .post(&self.url)
            .header(self.secret_header.as_str(), self.secret.as_str())
            .json(&serde_json::json!({"username": login, "password": password}))
            .send()
            .await
            // reqwest errors can embed the request URL but never the body.
            .map_err(|e| LoginError::Unreachable(e.without_url().to_string()))?;
        let status = response.status();
        match status.as_u16() {
            200 => {
                let user = response.json::<ProviderUser>().await.map_err(|e| {
                    LoginError::Unexpected(format!("unreadable body: {}", e.without_url()))
                })?;
                Ok(Some(user))
            }
            401 | 403 => Ok(None),
            other => {
                tracing::warn!(
                    status = other,
                    "login provider returned an unexpected status"
                );
                Err(LoginError::Unexpected(format!("status {other}")))
            }
        }
    }

    async fn user_exists(&self, provider_user_id: i64) -> Result<bool, LoginError> {
        let template = self
            .user_url
            .as_deref()
            .ok_or_else(|| LoginError::Unexpected("no user lookup URL configured".into()))?;
        let url = template.replace("{id}", &provider_user_id.to_string());
        let response = self
            .client
            .get(url)
            .header(self.secret_header.as_str(), self.secret.as_str())
            .send()
            .await
            .map_err(|e| LoginError::Unreachable(e.without_url().to_string()))?;
        match response.status().as_u16() {
            200 => Ok(true),
            404 => Ok(false),
            other => {
                tracing::warn!(
                    status = other,
                    user = provider_user_id,
                    "login provider returned an unexpected status for a user lookup"
                );
                Err(LoginError::Unexpected(format!("status {other}")))
            }
        }
    }
}
