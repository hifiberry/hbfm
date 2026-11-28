#![allow(dead_code)]

pub mod acr_types;

use std::collections::{HashMap, VecDeque};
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
    lastfm::{LastfmError, LastfmSource, LovedPage, RecentPage, RemotePlay},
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
    existence: Mutex<HashMap<i64, Existence>>,
    calls: std::sync::atomic::AtomicUsize,
    lookup_pause: Mutex<Option<(i64, LookupPause)>>,
}

type LookupPause = (
    tokio::sync::oneshot::Sender<()>,
    tokio::sync::oneshot::Receiver<()>,
);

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

/// What the fake provider answers to a user lookup.
#[derive(Clone, Copy)]
pub enum Existence {
    Exists,
    Gone,
    Error,
}

impl FakeLogin {
    /// Answer for lookups of one provider id; unset ids exist.
    pub fn set_existence(&self, provider_user_id: i64, e: Existence) {
        self.existence.lock().unwrap().insert(provider_user_id, e);
    }

    /// Make the next lookup of `provider_user_id` stop until released: the
    /// receiver fires once the lookup is waiting, the sender lets it go on.
    pub fn pause_lookup(
        &self,
        provider_user_id: i64,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (reached_tx, reached_rx) = tokio::sync::oneshot::channel();
        let (resume_tx, resume_rx) = tokio::sync::oneshot::channel();
        *self.lookup_pause.lock().unwrap() = Some((provider_user_id, (reached_tx, resume_rx)));
        (reached_rx, resume_tx)
    }
}

/// Records every mail; can be told to fail.
#[derive(Default)]
pub struct FakeMailer {
    sent: Mutex<Vec<(String, String, String)>>,
    fail: Mutex<bool>,
}

impl FakeMailer {
    pub fn set_failing(&self, fail: bool) {
        *self.fail.lock().unwrap() = fail;
    }

    /// (to, subject, body) of every mail sent so far.
    pub fn sent(&self) -> Vec<(String, String, String)> {
        self.sent.lock().unwrap().clone()
    }
}

#[async_trait]
impl hbfm::mail::Mailer for FakeMailer {
    async fn send(&self, to: &str, subject: &str, body: &str) -> anyhow::Result<()> {
        if *self.fail.lock().unwrap() {
            anyhow::bail!("fake mailer is failing");
        }
        self.sent
            .lock()
            .unwrap()
            .push((to.into(), subject.into(), body.into()));
        Ok(())
    }
}

#[async_trait]
impl LoginProvider for FakeLogin {
    async fn user_exists(&self, provider_user_id: i64) -> Result<bool, LoginError> {
        let pause = {
            let mut p = self.lookup_pause.lock().unwrap();
            match p.as_ref() {
                Some((id, _)) if *id == provider_user_id => p.take().map(|(_, pause)| pause),
                _ => None,
            }
        };
        if let Some((reached, resume)) = pause {
            let _ = reached.send(());
            let _ = resume.await;
        }
        match self.existence.lock().unwrap().get(&provider_user_id) {
            None | Some(Existence::Exists) => Ok(true),
            Some(Existence::Gone) => Ok(false),
            Some(Existence::Error) => Err(LoginError::Unreachable("fake error".into())),
        }
    }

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

/// Scripted Last.fm. History is kept newest first, as Last.fm pages it;
/// plays newer than the request's `until_uts` are invisible. Errors queued
/// with `fail_next` are returned by the next calls, one per call.
#[derive(Default)]
pub struct FakeLastfm {
    plays: Mutex<Vec<RemotePlay>>,
    loved: Mutex<Vec<(String, String, DateTime<Utc>)>>,
    errors: Mutex<VecDeque<LastfmError>>,
    calls: Mutex<Vec<String>>,
    pause: Mutex<
        Option<(
            tokio::sync::oneshot::Sender<()>,
            tokio::sync::oneshot::Receiver<()>,
        )>,
    >,
}

pub const FAKE_PAGE: usize = 200;

impl FakeLastfm {
    /// Replace the history; `plays` is newest first.
    pub fn set_plays(&self, plays: Vec<RemotePlay>) {
        *self.plays.lock().unwrap() = plays;
    }

    /// Add plays at the newest end; `plays` is newest first.
    pub fn add_newest(&self, plays: Vec<RemotePlay>) {
        let mut all = self.plays.lock().unwrap();
        let older = std::mem::take(&mut *all);
        *all = plays;
        all.extend(older);
    }

    /// Loved tracks, newest first.
    pub fn set_loved(&self, loved: Vec<(String, String, DateTime<Utc>)>) {
        *self.loved.lock().unwrap() = loved;
    }

    pub fn fail_next(&self, e: LastfmError) {
        self.errors.lock().unwrap().push_back(e);
    }

    /// Every call so far, as "recent:<page>" or "loved:<page>".
    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    /// Make the next call stop until released: the first receiver fires
    /// once the call is waiting, the sender lets it go on.
    pub fn pause_next(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (reached_tx, reached_rx) = tokio::sync::oneshot::channel();
        let (resume_tx, resume_rx) = tokio::sync::oneshot::channel();
        *self.pause.lock().unwrap() = Some((reached_tx, resume_rx));
        (reached_rx, resume_tx)
    }

    async fn record(&self, call: String) -> Result<(), LastfmError> {
        let pause = self.pause.lock().unwrap().take();
        if let Some((reached, resume)) = pause {
            let _ = reached.send(());
            let _ = resume.await;
        }
        self.calls.lock().unwrap().push(call);
        match self.errors.lock().unwrap().pop_front() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

fn paged<T: Clone>(all: &[T], page: i32) -> (i32, Vec<T>) {
    let total = all.len().div_ceil(FAKE_PAGE) as i32;
    let start = (page.max(1) as usize - 1) * FAKE_PAGE;
    let items = all.iter().skip(start).take(FAKE_PAGE).cloned().collect();
    (total, items)
}

#[async_trait]
impl LastfmSource for FakeLastfm {
    async fn recent(
        &self,
        _user: &str,
        page: i32,
        until_uts: i64,
    ) -> Result<RecentPage, LastfmError> {
        self.record(format!("recent:{page}")).await?;
        let visible: Vec<RemotePlay> = self
            .plays
            .lock()
            .unwrap()
            .iter()
            .filter(|p| p.played_at.timestamp() <= until_uts)
            .cloned()
            .collect();
        let (total_pages, plays) = paged(&visible, page);
        Ok(RecentPage {
            page,
            total_pages,
            plays,
        })
    }

    async fn loved(&self, _user: &str, page: i32) -> Result<LovedPage, LastfmError> {
        self.record(format!("loved:{page}")).await?;
        let all = self.loved.lock().unwrap().clone();
        let (total_pages, loved) = paged(&all, page);
        Ok(LovedPage {
            page,
            total_pages,
            loved,
        })
    }
}

/// `n` distinct plays, newest first, the newest at `newest` and one minute
/// apart; names are "Artist <prefix><i>" / "Track <prefix><i>".
pub fn remote_plays(n: usize, newest: DateTime<Utc>, prefix: &str) -> Vec<RemotePlay> {
    (0..n)
        .map(|i| RemotePlay {
            played_at: newest - Duration::minutes(i as i64),
            artist: format!("Artist {prefix}{i}"),
            track: format!("Track {prefix}{i}"),
            album: None,
            mbid: None,
        })
        .collect()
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
    pub lastfm: Arc<FakeLastfm>,
    pub mailer: Arc<FakeMailer>,
    /// The state the router was built with.
    pub state: AppState,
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
        db_pool_size: 10,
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
        let lastfm = Arc::new(FakeLastfm::default());
        let mailer = Arc::new(FakeMailer::default());
        let state = AppState {
            db: pool.clone(),
            config: Arc::new(config),
            clock: clock.clone(),
            login: login.clone(),
            caches: caches.clone(),
            now_playing: now_playing.clone(),
            limits,
            lastfm: Some(lastfm.clone()),
            mailer: Some(mailer.clone()),
            exports: Default::default(),
        };
        TestApp {
            router: hbfm::router(state.clone()),
            lastfm,
            mailer,
            state,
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
