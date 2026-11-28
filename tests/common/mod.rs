#![allow(dead_code)]

pub mod acr_types;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use std::net::SocketAddr;

use async_trait::async_trait;
use axum::{
    body::Body,
    extract::ConnectInfo,
    http::{header, HeaderMap, Request, StatusCode},
    Router,
};
use chrono::{DateTime, Duration, TimeZone, Utc};
use hbfm::{
    cache::Caches,
    login::{LoginError, LoginProvider, ProviderUser},
    nowplaying::NowPlaying,
    ratelimit::Limits,
    AppState, Clock, Config,
};
use http_body_util::BodyExt;
use sqlx::PgPool;
use tower::ServiceExt;

pub struct ManualClock(Mutex<DateTime<Utc>>);

impl ManualClock {
    pub fn new(start: DateTime<Utc>) -> Self {
        ManualClock(Mutex::new(start))
    }

    pub fn advance(&self, d: Duration) {
        *self.0.lock().unwrap() += d;
    }
}

impl Clock for ManualClock {
    fn now(&self) -> DateTime<Utc> {
        *self.0.lock().unwrap()
    }
}

/// In-memory login provider. Credentials are matched on the typed login
/// (username or email) plus password.
#[derive(Default)]
pub struct FakeLogin {
    users: Mutex<HashMap<(String, String), ProviderUser>>,
    down: Mutex<bool>,
    calls: std::sync::atomic::AtomicUsize,
}

impl FakeLogin {
    pub fn add(&self, login_or_email: &str, password: &str, user: ProviderUser) {
        self.users
            .lock()
            .unwrap()
            .insert((login_or_email.to_string(), password.to_string()), user);
    }

    /// How many times the provider has been asked.
    pub fn calls(&self) -> usize {
        self.calls.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn set_down(&self, down: bool) {
        *self.down.lock().unwrap() = down;
    }
}

#[async_trait]
impl LoginProvider for FakeLogin {
    async fn authenticate(
        &self,
        login: &str,
        password: &str,
    ) -> Result<Option<ProviderUser>, LoginError> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if *self.down.lock().unwrap() {
            return Err(LoginError::Unreachable("fake provider is down".into()));
        }
        Ok(self
            .users
            .lock()
            .unwrap()
            .get(&(login.to_string(), password.to_string()))
            .cloned())
    }
}

pub struct TestResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: String,
}

pub struct TestApp {
    pub router: Router,
    pub db: PgPool,
    pub clock: Arc<ManualClock>,
    pub login: Arc<FakeLogin>,
    pub now_playing: NowPlaying,
    pub caches: Caches,
    /// Peer address stamped on each request as `ConnectInfo`.
    pub peer: Mutex<Option<SocketAddr>>,
}

pub fn test_config() -> Config {
    Config {
        database_url: String::new(),
        base_url: "http://localhost:8080".into(),
        login_url: "http://localhost:0/verify".into(),
        login_secret_header: "X-Login-Secret".into(),
        login_secret: "test-secret".into(),
        bind: "127.0.0.1:0".parse().unwrap(),
        secure_cookies: false,
        lastfm_api_key: None,
        login_user_url: None,
        smtp_url: None,
        mail_from: None,
        trust_forwarded: false,
    }
}

impl TestApp {
    pub fn new(pool: PgPool) -> TestApp {
        TestApp::build(pool, test_config(), Limits::default())
    }

    pub fn with_limits(pool: PgPool, limits: Limits) -> TestApp {
        TestApp::build(pool, test_config(), limits)
    }

    pub fn with_config(pool: PgPool, config: Config) -> TestApp {
        TestApp::build(pool, config, Limits::default())
    }

    /// Set the peer address of following requests; `None` sends none.
    pub fn set_peer(&self, ip: Option<&str>) {
        *self.peer.lock().unwrap() = ip.map(|i| SocketAddr::new(i.parse().unwrap(), 40000));
    }

    fn build(pool: PgPool, config: Config, limits: Limits) -> TestApp {
        let clock = Arc::new(ManualClock::new(
            Utc.with_ymd_and_hms(2026, 1, 1, 12, 0, 0).unwrap(),
        ));
        let login = Arc::new(FakeLogin::default());
        let now_playing = NowPlaying::default();
        let caches = Caches::default();
        let state = AppState {
            db: pool.clone(),
            config: Arc::new(config),
            clock: clock.clone(),
            login: login.clone(),
            caches: caches.clone(),
            now_playing: now_playing.clone(),
            limits,
        };
        TestApp {
            router: hbfm::router(state),
            db: pool,
            clock,
            login,
            now_playing,
            caches,
            peer: Mutex::new(Some(SocketAddr::new([127, 0, 0, 1].into(), 40000))),
        }
    }

    async fn send(&self, mut req: Request<Body>) -> TestResponse {
        if let Some(peer) = *self.peer.lock().unwrap() {
            req.extensions_mut().insert(ConnectInfo(peer));
        }
        let resp = self.router.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let headers = resp.headers().clone();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        TestResponse {
            status,
            headers,
            body: String::from_utf8_lossy(&bytes).into_owned(),
        }
    }

    pub async fn get(&self, uri: &str) -> TestResponse {
        self.send(Request::get(uri).body(Body::empty()).unwrap())
            .await
    }

    pub async fn get_with(&self, uri: &str, headers: &[(&str, &str)]) -> TestResponse {
        let mut req = Request::get(uri);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        self.send(req.body(Body::empty()).unwrap()).await
    }

    pub async fn post_form_with(
        &self,
        uri: &str,
        headers: &[(&str, &str)],
        form: &[(&str, &str)],
    ) -> TestResponse {
        let body = form
            .iter()
            .map(|(k, v)| format!("{}={}", enc(k), enc(v)))
            .collect::<Vec<_>>()
            .join("&");
        let mut req =
            Request::post(uri).header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        self.send(req.body(Body::from(body)).unwrap()).await
    }

    pub async fn post_form(&self, uri: &str, form: &[(&str, &str)]) -> TestResponse {
        let body = form
            .iter()
            .map(|(k, v)| format!("{}={}", enc(k), enc(v)))
            .collect::<Vec<_>>()
            .join("&");
        self.send(
            Request::post(uri)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
    }
}

fn enc(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}
