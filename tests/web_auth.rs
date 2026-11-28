mod common;

use axum::http::{header, StatusCode};
use chrono::Duration;
use common::{TestApp, TestResponse};
use hbfm::api::auth::approve_token;
use hbfm::login::ProviderUser;
use serde_json::Value;
use sqlx::PgPool;

const ORIGIN: (&str, &str) = ("origin", "http://localhost:8080");

fn alice() -> ProviderUser {
    ProviderUser {
        id: 1,
        email: "alice@example.com".into(),
        name: Some("Alice".into()),
        slug: Some("alice".into()),
    }
}

fn location(r: &TestResponse) -> String {
    r.headers
        .get(header::LOCATION)
        .unwrap_or_else(|| panic!("no Location, status {}", r.status))
        .to_str()
        .unwrap()
        .to_string()
}

/// The `name=value` part of the Set-Cookie header.
fn cookie_pair(r: &TestResponse) -> String {
    let c = r.headers.get(header::SET_COOKIE).expect("no Set-Cookie");
    c.to_str().unwrap().split(';').next().unwrap().to_string()
}

/// A fresh auth token for `api_key` (the application is created if needed).
async fn make_token(app: &TestApp, api_key: &str) -> String {
    let a = hbfm::apps::resolve(&app.db, &hbfm::cache::Caches::default(), api_key)
        .await
        .unwrap();
    let token = hbfm::apps::random_hex();
    sqlx::query("INSERT INTO auth_tokens (token, application_id, created_at) VALUES ($1, $2, $3)")
        .bind(&token)
        .bind(a.id)
        .bind(hbfm::Clock::now(&*app.clock))
        .execute(&app.db)
        .await
        .unwrap();
    token
}

async fn login(app: &TestApp, next: &str) -> TestResponse {
    app.post_form_with(
        "/login",
        &[ORIGIN],
        &[("login", "alice"), ("password", "pw"), ("next", next)],
    )
    .await
}

async fn logged_in(app: &TestApp) -> String {
    app.login.add("alice", "pw", alice());
    let r = login(app, "/").await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    cookie_pair(&r)
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn login_sets_cookie_and_redirects(pool: PgPool) {
    let app = TestApp::new(pool);
    app.login.add("alice", "pw", alice());
    let r = login(&app, "/account").await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(location(&r), "/account");
    let cookie = r
        .headers
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let (name, rest) = cookie.split_once('=').unwrap();
    assert_eq!(name, "hbfm_session");
    let id = rest.split(';').next().unwrap();
    assert_eq!(id.len(), 32);
    assert!(id.chars().all(|c| c.is_ascii_hexdigit()), "{id}");
    for attr in ["HttpOnly", "SameSite=Lax", "Path=/", "Max-Age=2592000"] {
        assert!(cookie.contains(attr), "{attr} missing in {cookie}");
    }
    assert!(!cookie.contains("Secure"), "{cookie}");
    let stored: (i64,) = sqlx::query_as("SELECT count(*) FROM web_sessions WHERE id = $1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(stored.0, 1);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn login_wrong_password_401(pool: PgPool) {
    let app = TestApp::new(pool);
    app.login.add("alice", "pw", alice());
    let r = app
        .post_form_with(
            "/login",
            &[ORIGIN],
            &[("login", "alice"), ("password", "nope"), ("next", "/")],
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert!(r.body.contains("Wrong username or password."), "{}", r.body);
    assert!(r.headers.get(header::SET_COOKIE).is_none());
    assert!(!r.body.contains("nope"), "the password is echoed");
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn login_provider_down_503(pool: PgPool) {
    let app = TestApp::new(pool);
    app.login.add("alice", "pw", alice());
    app.login.set_down(true);
    let r = login(&app, "/").await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(
        r.body
            .contains("Login is unavailable right now, try again later."),
        "{}",
        r.body
    );
    assert!(r.headers.get(header::SET_COOKIE).is_none());
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn open_redirect_refused(pool: PgPool) {
    let app = TestApp::new(pool);
    app.login.add("alice", "pw", alice());
    for bad in [
        "//evil.example",
        "https://evil.example/",
        "/\\evil.example",
        "",
        "x",
        "/\t/evil.example",
        "/\n/x",
        "/\\\\evil.example",
    ] {
        let r = login(&app, bad).await;
        assert_eq!(r.status, StatusCode::SEE_OTHER, "{bad}");
        assert_eq!(location(&r), "/", "{bad}");
    }
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn approval_survives_login_redirect(pool: PgPool) {
    let app = TestApp::new(pool);
    app.login.add("alice", "pw", alice());
    let t = make_token(&app, "k").await;
    let url = format!("/api/auth/?api_key=k&token={t}");
    let r = app.get(&url).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    let to = location(&r);
    assert_eq!(
        to,
        format!("/login?next=%2Fapi%2Fauth%2F%3Fapi_key%3Dk%26token%3D{t}")
    );

    // The login page carries `next` along.
    let page = app.get(&to).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(
        page.body.contains(&format!(
            r#"name="next" value="/api/auth/?api_key=k&#38;token={t}""#
        )),
        "{}",
        page.body
    );

    let r = login(&app, &url).await;
    assert_eq!(location(&r), url);
    let cookie = cookie_pair(&r);
    let page = app.get_with(&url, &[("cookie", &cookie)]).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("alice"), "{}", page.body);
    assert!(
        page.body.contains("Allow an application to scrobble"),
        "{}",
        page.body
    );
    assert!(page.body.contains(&format!(r#"name="token" value="{t}""#)));
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn approval_page_shows_app_name_escaped(pool: PgPool) {
    let app = TestApp::new(pool);
    let cookie = logged_in(&app).await;
    sqlx::query("INSERT INTO applications (api_key, name) VALUES ('named', '<b>Player</b>')")
        .execute(&app.db)
        .await
        .unwrap();
    let t = make_token(&app, "named").await;
    let r = app
        .get_with(
            &format!("/api/auth?api_key=named&token={t}"),
            &[("cookie", &cookie)],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(!r.body.contains("<b>Player</b>"), "{}", r.body);
    assert!(r.body.contains("&#60;b&#62;Player"), "{}", r.body);
}

async fn call_json(app: &TestApp, form: &[(&str, &str)]) -> Value {
    let r = app.post_form("/2.0/", form).await;
    serde_json::from_str(&r.body).unwrap_or_else(|_| panic!("not json: {}", r.body))
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn approve_then_get_session_succeeds(pool: PgPool) {
    let app = TestApp::new(pool);
    let (key, secret) = hbfm::apps::register(&app.db, "Player").await.unwrap();
    let cookie = logged_in(&app).await;

    let v = call_json(
        &app,
        &[
            ("method", "auth.getToken"),
            ("api_key", &key),
            ("format", "json"),
        ],
    )
    .await;
    let token = v["token"].as_str().unwrap().to_string();

    let page = app
        .get_with(
            &format!("/api/auth?api_key={key}&token={token}"),
            &[("cookie", &cookie)],
        )
        .await;
    assert!(
        page.body
            .contains("Allow Player to scrobble to your hbfm account alice?"),
        "{}",
        page.body
    );

    let done = app
        .post_form_with(
            "/api/auth/approve",
            &[ORIGIN, ("cookie", &cookie)],
            &[("token", &token)],
        )
        .await;
    assert_eq!(done.status, StatusCode::OK);
    assert!(
        done.body
            .contains("Done. You can close this window and return to your player."),
        "{}",
        done.body
    );

    let sig = hbfm::api::signature::sign(
        &hbfm::api::Params::from_request(
            &format!("api_key={key}&method=auth.getSession&token={token}"),
            None,
        ),
        &secret,
    );
    let v = call_json(
        &app,
        &[
            ("method", "auth.getSession"),
            ("api_key", &key),
            ("token", &token),
            ("api_sig", &sig),
            ("format", "json"),
        ],
    )
    .await;
    assert_eq!(v["session"]["name"], "alice", "{v}");
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn approve_unknown_or_expired_token_400(pool: PgPool) {
    let app = TestApp::new(pool);
    let (key, _) = hbfm::apps::register(&app.db, "Player").await.unwrap();
    let cookie = logged_in(&app).await;
    let expired = "ab".repeat(16);
    let app_id: (i64,) = sqlx::query_as("SELECT id FROM applications WHERE api_key = $1")
        .bind(&key)
        .fetch_one(&app.db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO auth_tokens (token, application_id, created_at) VALUES ($1, $2, $3)")
        .bind(&expired)
        .bind(app_id.0)
        .bind(hbfm::Clock::now(&*app.clock))
        .execute(&app.db)
        .await
        .unwrap();
    app.clock.advance(Duration::minutes(61));
    for token in ["unknown", expired.as_str()] {
        let r = app
            .post_form_with(
                "/api/auth/approve",
                &[ORIGIN, ("cookie", &cookie)],
                &[("token", token)],
            )
            .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{token}");
        assert!(
            r.body
                .contains("This link has expired. Start the connection again from your player."),
            "{}",
            r.body
        );
    }
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn foreign_origin_post_is_403(pool: PgPool) {
    let app = TestApp::new(pool);
    app.login.add("alice", "pw", alice());
    let form = [("login", "alice"), ("password", "pw"), ("next", "/")];
    for origin in [
        "http://evil.example",
        "null",
        "https://localhost:8080",
        "http://localhost:9999",
        "http://localhost",
    ] {
        let r = app
            .post_form_with("/login", &[("origin", origin)], &form)
            .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{origin}");
        assert!(r.headers.get(header::SET_COOKIE).is_none(), "{origin}");
    }
    // Approve and logout check it too.
    let cookie = logged_in(&app).await;
    let r = app
        .post_form_with(
            "/api/auth/approve",
            &[("origin", "http://evil.example"), ("cookie", &cookie)],
            &[("token", "t")],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = app
        .post_form_with(
            "/logout",
            &[("origin", "http://evil.example"), ("cookie", &cookie)],
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // The same origin, and no Origin header at all, are accepted.
    let r = app.post_form_with("/login", &[ORIGIN], &form).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    let r = app.post_form("/login", &form).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn logout_deletes_session(pool: PgPool) {
    let app = TestApp::new(pool);
    let cookie = logged_in(&app).await;
    let r = app
        .post_form_with("/logout", &[ORIGIN, ("cookie", &cookie)], &[])
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(location(&r), "/login");
    let n: (i64,) = sqlx::query_as("SELECT count(*) FROM web_sessions")
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(n.0, 0);
    let r = app
        .get_with("/api/auth?api_key=k&token=t", &[("cookie", &cookie)])
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert!(location(&r).starts_with("/login?next="));
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn web_session_expires_after_30_days(pool: PgPool) {
    let app = TestApp::new(pool);
    let cookie = logged_in(&app).await;
    app.clock.advance(Duration::days(30) - Duration::minutes(1));
    let t = make_token(&app, "k").await;
    let url = format!("/api/auth?api_key=k&token={t}");
    let r = app.get_with(&url, &[("cookie", &cookie)]).await;
    assert_eq!(r.status, StatusCode::OK);
    app.clock.advance(Duration::minutes(2));
    let r = app.get_with(&url, &[("cookie", &cookie)]).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert!(location(&r).starts_with("/login?next="));
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn secure_cookie_flag_follows_config(pool: PgPool) {
    use std::sync::Arc;
    let clock = Arc::new(common::ManualClock::new(chrono::Utc::now()));
    let login = Arc::new(common::FakeLogin::default());
    login.add("alice", "pw", alice());
    let mut config = common::test_config();
    config.secure_cookies = true;
    let router = hbfm::router(hbfm::AppState {
        db: pool,
        config: Arc::new(config),
        clock,
        login,
        caches: hbfm::cache::Caches::default(),
        now_playing: hbfm::nowplaying::NowPlaying::default(),
        limits: Default::default(),
        lastfm: None,
        mailer: None,
        exports: Default::default(),
    });
    let req = axum::http::Request::post("/login")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(axum::body::Body::from("login=alice&password=pw&next=%2F"))
        .unwrap();
    let resp = tower::ServiceExt::oneshot(router, req).await.unwrap();
    let c = resp
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(c.contains("; Secure"), "{c}");
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn approving_does_not_leak_to_other_users(pool: PgPool) {
    // Keeps the Task 5 guarantee visible at the web level: a second user
    // cannot approve a token the first one approved.
    let app = TestApp::new(pool);
    let (key, _) = hbfm::apps::register(&app.db, "Player").await.unwrap();
    let cookie = logged_in(&app).await;
    let v = call_json(
        &app,
        &[
            ("method", "auth.getToken"),
            ("api_key", &key),
            ("format", "json"),
        ],
    )
    .await;
    let token = v["token"].as_str().unwrap().to_string();
    let bob = hbfm::users::find_or_create(
        &app.db,
        &ProviderUser {
            id: 2,
            email: "b@example.com".into(),
            name: None,
            slug: Some("bob".into()),
        },
        "bob",
    )
    .await
    .unwrap();
    app.post_form_with(
        "/api/auth/approve",
        &[ORIGIN, ("cookie", &cookie)],
        &[("token", &token)],
    )
    .await;
    assert!(approve_token(&app.db, &*app.clock, &token, bob.id)
        .await
        .is_err());
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn login_with_hbfm_username_uses_stored_email(pool: PgPool) {
    let app = TestApp::new(pool);
    // The provider knows alice by email only; her hbfm username is "alice".
    app.login.add("alice@example.com", "pw", alice());
    hbfm::users::find_or_create(&app.db, &alice(), "alice")
        .await
        .unwrap();
    let r = login(&app, "/").await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert!(r.headers.get(header::SET_COOKIE).is_some());
    // A wrong password still fails.
    let r = app
        .post_form_with(
            "/login",
            &[ORIGIN],
            &[("login", "alice"), ("password", "bad"), ("next", "/")],
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn approval_page_names_the_tokens_own_app(pool: PgPool) {
    let app = TestApp::new(pool);
    let (key_a, _) = hbfm::apps::register(&app.db, "Player A").await.unwrap();
    let (key_b, _) = hbfm::apps::register(&app.db, "Evil B").await.unwrap();
    let cookie = logged_in(&app).await;
    let t = make_token(&app, &key_a).await;
    let r = app
        .get_with(
            &format!("/api/auth?api_key={key_b}&token={t}"),
            &[("cookie", &cookie)],
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(
        r.body
            .contains("This link has expired. Start the connection again from your player."),
        "{}",
        r.body
    );
    assert!(!r.body.contains("Evil B"), "{}", r.body);
    // The matching key works and names app A.
    let r = app
        .get_with(
            &format!("/api/auth?api_key={key_a}&token={t}"),
            &[("cookie", &cookie)],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("Allow Player A to scrobble"), "{}", r.body);
    // Unknown and expired tokens are refused too.
    let r = app
        .get_with(
            &format!("/api/auth?api_key={key_a}&token=nope"),
            &[("cookie", &cookie)],
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    app.clock.advance(Duration::minutes(61));
    let r = app
        .get_with(
            &format!("/api/auth?api_key={key_a}&token={t}"),
            &[("cookie", &cookie)],
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn logged_out_foreign_origin_approve_is_403(pool: PgPool) {
    let app = TestApp::new(pool);
    let r = app
        .post_form_with(
            "/api/auth/approve",
            &[("origin", "http://evil.example")],
            &[("token", "t")],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // Logged out with an acceptable origin still goes to the login page.
    let r = app
        .post_form_with("/api/auth/approve", &[ORIGIN], &[("token", "t")])
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
}
