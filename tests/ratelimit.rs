mod common;

use axum::http::{HeaderMap, HeaderValue, StatusCode};
use chrono::Duration;
use common::TestApp;
use hbfm::api::{signature::sign, Params};
use hbfm::ratelimit::{client_ip, Bucket, Limits};
use hbfm::Clock;
use serde_json::Value;
use sqlx::PgPool;

const ORIGIN: (&str, &str) = ("origin", "http://localhost:8080");

fn limits(overrides: &[(Bucket, u32)]) -> Limits {
    let o: Vec<_> = overrides
        .iter()
        .map(|(b, n)| (*b, *n, Duration::minutes(10)))
        .collect();
    Limits::with_limits(&o)
}

async fn api(app: &TestApp, key: &str, extra: &[(&str, &str)]) -> (StatusCode, Value) {
    let mut form = vec![("api_key", key), ("format", "json")];
    form.extend_from_slice(extra);
    let r = app.post_form("/2.0/", &form).await;
    let v = serde_json::from_str(&r.body).unwrap_or_else(|_| panic!("not json: {}", r.body));
    (r.status, v)
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn api_ip_limit_returns_29(pool: PgPool) {
    let (key, _) = hbfm::apps::register(&pool, "t").await.unwrap();
    let app = TestApp::with_limits(pool, limits(&[(Bucket::ApiIp, 3)]));
    for _ in 0..3 {
        let (s, v) = api(&app, &key, &[("method", "auth.getToken")]).await;
        assert_eq!(s, StatusCode::OK, "{v}");
    }
    let (s, v) = api(&app, &key, &[("method", "auth.getToken")]).await;
    assert_eq!(s, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(v["error"], 29);
    // another address has its own budget
    app.set_peer(Some("192.0.2.5"));
    let (s, _) = api(&app, &key, &[("method", "auth.getToken")]).await;
    assert_eq!(s, StatusCode::OK);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn missing_peer_skips_ip_buckets(pool: PgPool) {
    let (key, _) = hbfm::apps::register(&pool, "t").await.unwrap();
    let app = TestApp::with_limits(pool, limits(&[(Bucket::ApiIp, 1)]));
    app.set_peer(None);
    for _ in 0..3 {
        let (s, _) = api(&app, &key, &[("method", "auth.getToken")]).await;
        assert_eq!(s, StatusCode::OK);
    }
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn window_resets(pool: PgPool) {
    let (key, _) = hbfm::apps::register(&pool, "t").await.unwrap();
    let app = TestApp::with_limits(pool, limits(&[(Bucket::ApiIp, 1)]));
    let m = [("method", "auth.getToken")];
    assert_eq!(api(&app, &key, &m).await.0, StatusCode::OK);
    assert_eq!(api(&app, &key, &m).await.0, StatusCode::TOO_MANY_REQUESTS);
    app.clock.advance(Duration::minutes(10));
    assert_eq!(api(&app, &key, &m).await.0, StatusCode::OK);
}

#[tokio::test]
async fn session_limit_is_per_key() {
    let l = limits(&[(Bucket::ApiSession, 2)]);
    let now = hbfm::SystemClock.now();
    assert!(l.check(Bucket::ApiSession, "a", now).await);
    assert!(l.check(Bucket::ApiSession, "a", now).await);
    assert!(!l.check(Bucket::ApiSession, "a", now).await);
    assert!(l.check(Bucket::ApiSession, "b", now).await);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn session_limit_applies_only_with_sk(pool: PgPool) {
    let (key, _) = hbfm::apps::register(&pool, "t").await.unwrap();
    let app = TestApp::with_limits(pool, limits(&[(Bucket::ApiSession, 1)]));
    let m = ("method", "auth.getToken");
    for _ in 0..3 {
        assert_eq!(api(&app, &key, &[m]).await.0, StatusCode::OK);
        assert_eq!(api(&app, &key, &[m, ("sk", "")]).await.0, StatusCode::OK);
    }
    assert_eq!(api(&app, &key, &[m, ("sk", "x")]).await.0, StatusCode::OK);
    let (s, v) = api(&app, &key, &[m, ("sk", "x")]).await;
    assert_eq!(s, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(v["error"], 29);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn login_limit_by_username_across_ips(pool: PgPool) {
    let app = TestApp::new(pool);
    for i in 0..10 {
        app.set_peer(Some(&format!("192.0.2.{}", i + 1)));
        let r = app
            .post_form_with(
                "/login",
                &[ORIGIN],
                &[("login", "alice"), ("password", "bad"), ("next", "/")],
            )
            .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    }
    let calls = app.login.calls();
    app.set_peer(Some("198.51.100.1"));
    let r = app
        .post_form_with(
            "/login",
            &[ORIGIN],
            &[("login", " ALICE "), ("password", "bad"), ("next", "/")],
        )
        .await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(r.body.contains("Too many login attempts"));
    assert_eq!(app.login.calls(), calls, "provider must not be called");
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn login_limit_by_ip(pool: PgPool) {
    let app = TestApp::with_limits(pool, limits(&[(Bucket::LoginIp, 2)]));
    for (i, want) in [(0, 401), (1, 401), (2, 429)] {
        let name = format!("user{i}");
        let r = app
            .post_form_with(
                "/login",
                &[ORIGIN],
                &[("login", &name), ("password", "x"), ("next", "/")],
            )
            .await;
        assert_eq!(r.status.as_u16(), want);
    }
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn mobile_session_limit_is_29(pool: PgPool) {
    let (key, secret) = hbfm::apps::register(&pool, "t").await.unwrap();
    let app = TestApp::with_limits(pool, limits(&[(Bucket::LoginName, 2)]));
    for i in 0..3 {
        let q = format!("api_key={key}&method=auth.getMobileSession&username=Bob&password=pw");
        let sig = sign(&Params::from_request(&q, None), &secret);
        let (s, v) = api(
            &app,
            &key,
            &[
                ("method", "auth.getMobileSession"),
                ("username", "Bob"),
                ("password", "pw"),
                ("api_sig", &sig),
            ],
        )
        .await;
        if i < 2 {
            assert_eq!(v["error"], 4, "{v}");
            assert_eq!(s, StatusCode::FORBIDDEN);
        } else {
            assert_eq!(v["error"], 29, "{v}");
            assert_eq!(s, StatusCode::TOO_MANY_REQUESTS);
        }
    }
    assert_eq!(
        app.login.calls(),
        2,
        "the limited attempt never reaches the provider"
    );
}

#[test]
fn forwarded_ip_is_used_when_trusted() {
    let mut h = HeaderMap::new();
    h.insert(
        "x-forwarded-for",
        HeaderValue::from_static("203.0.113.9, 198.51.100.7"),
    );
    let peer = Some("192.0.2.1:5000".parse().unwrap());
    assert_eq!(
        client_ip(&h, peer, true),
        Some("198.51.100.7".parse().unwrap())
    );
    assert_eq!(
        client_ip(&h, peer, false),
        Some("192.0.2.1".parse().unwrap())
    );
    assert_eq!(client_ip(&h, None, false), None);
    assert_eq!(
        client_ip(&HeaderMap::new(), peer, true),
        Some("192.0.2.1".parse().unwrap())
    );
}

#[test]
fn config_debug_redacts_new_secrets() {
    let mut c = common::test_config();
    c.smtp_url = Some("smtps://mailer:smtppass@smtp.example.org:465".into());
    c.lastfm_api_key = Some("lfmkey123".into());
    let shown = format!("{c:?}");
    assert!(!shown.contains("smtppass"), "{shown}");
    assert!(!shown.contains("lfmkey123"), "{shown}");
}
