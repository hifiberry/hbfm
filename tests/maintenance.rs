mod common;

use chrono::Duration;
use common::{Existence, TestApp};
use hbfm::login::{HttpLoginProvider, LoginProvider, ProviderUser};
use hbfm::maintenance::daily;
use hbfm::Clock;
use sqlx::PgPool;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn app(pool: PgPool) -> TestApp {
    let mut config = common::test_config();
    config.login_user_url = Some("http://localhost:0/users/{id}".into());
    TestApp::with_config(pool, config)
}

async fn user(app: &TestApp, id: i64, name: &str) -> i64 {
    hbfm::users::find_or_create(
        &app.db,
        &ProviderUser {
            id,
            email: format!("{name}@example.com"),
            name: Some(name.into()),
            slug: Some(name.into()),
        },
        name,
    )
    .await
    .unwrap()
    .id
}

async fn app_id(app: &TestApp) -> i64 {
    sqlx::query_scalar("INSERT INTO applications (api_key) VALUES ($1) RETURNING id")
        .bind(hbfm::apps::random_hex())
        .fetch_one(&app.db)
        .await
        .unwrap()
}

async fn add_api_session(app: &TestApp, uid: i64) {
    let aid = app_id(app).await;
    sqlx::query(
        "INSERT INTO api_sessions (session_key, user_id, application_id, created_at)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(hbfm::apps::random_hex())
    .bind(uid)
    .bind(aid)
    .bind(app.clock.now())
    .execute(&app.db)
    .await
    .unwrap();
}

async fn count(app: &TestApp, sql: &'static str, uid: i64) -> i64 {
    sqlx::query_scalar(sql)
        .bind(uid)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

const API: &str = "SELECT COUNT(*) FROM api_sessions WHERE user_id = $1";
const WEB: &str = "SELECT COUNT(*) FROM web_sessions WHERE user_id = $1";

#[sqlx::test]
async fn gone_account_revoked_and_notified(pool: PgPool) {
    let app = app(pool);
    let uid = user(&app, 1, "alice").await;
    add_api_session(&app, uid).await;
    hbfm::web::session::create(&app.db, uid, app.clock.now())
        .await
        .unwrap();
    let aid = app_id(&app).await;
    sqlx::query("INSERT INTO auth_tokens (token, application_id, user_id, created_at) VALUES ($1, $2, $3, $4)")
        .bind("pending")
        .bind(aid)
        .bind(uid)
        .bind(app.clock.now())
        .execute(&app.db)
        .await
        .unwrap();
    app.login.set_existence(1, Existence::Gone);

    let s = daily(&app.state).await.unwrap();
    assert_eq!((s.checked, s.gone, s.anonymised, s.errors), (1, 1, 0, 0));
    assert_eq!(
        count(
            &app,
            "SELECT COUNT(*) FROM auth_tokens WHERE user_id = $1",
            uid
        )
        .await,
        0
    );
    assert_eq!(count(&app, API, uid).await, 0);
    assert_eq!(count(&app, WEB, uid).await, 0);
    let sent = app.mailer.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, "alice@example.com");
    assert_eq!(sent[0].1, "Your hbfm listening history will be anonymised");
    assert_eq!(
        sent[0].2,
        "The hifiberry.com account this hbfm account belongs to no longer exists. \
Your connected devices have been disconnected. On 2026-01-31 your hbfm account will be \
anonymised: your plays are kept without anything that identifies you. If this is a \
mistake, contact HiFiBerry support before then."
    );
    let (since, notice): (
        Option<chrono::DateTime<chrono::Utc>>,
        Option<chrono::DateTime<chrono::Utc>>,
    ) = sqlx::query_as("SELECT missing_since, deletion_notice_sent_at FROM users WHERE id = $1")
        .bind(uid)
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(since, Some(app.clock.now()));
    assert!(notice.is_some());

    // A second run the next day does not mail again.
    app.clock.advance(Duration::days(1));
    daily(&app.state).await.unwrap();
    assert_eq!(app.mailer.sent().len(), 1);
}

#[sqlx::test]
async fn anonymised_after_30_days(pool: PgPool) {
    let app = app(pool);
    let uid = user(&app, 1, "alice").await;
    app.login.set_existence(1, Existence::Gone);
    daily(&app.state).await.unwrap();

    app.clock.advance(Duration::days(29));
    let s = daily(&app.state).await.unwrap();
    assert_eq!(s.anonymised, 0);
    let deleted: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT deleted_at FROM users WHERE id = $1")
            .bind(uid)
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert!(deleted.is_none());

    app.clock.advance(Duration::days(1));
    let s = daily(&app.state).await.unwrap();
    assert_eq!(s.anonymised, 1);
    let (deleted, email): (Option<chrono::DateTime<chrono::Utc>>, Option<String>) =
        sqlx::query_as("SELECT deleted_at, email FROM users WHERE id = $1")
            .bind(uid)
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert!(deleted.is_some());
    assert!(email.is_none());
}

#[sqlx::test]
async fn account_back_clears_missing(pool: PgPool) {
    let app = app(pool);
    let uid = user(&app, 1, "alice").await;
    app.login.set_existence(1, Existence::Gone);
    daily(&app.state).await.unwrap();
    app.login.set_existence(1, Existence::Exists);
    app.clock.advance(Duration::days(5));
    daily(&app.state).await.unwrap();
    let (since, notice): (
        Option<chrono::DateTime<chrono::Utc>>,
        Option<chrono::DateTime<chrono::Utc>>,
    ) = sqlx::query_as("SELECT missing_since, deletion_notice_sent_at FROM users WHERE id = $1")
        .bind(uid)
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert!(since.is_none() && notice.is_none());
}

async fn flags(
    app: &TestApp,
    uid: i64,
) -> (
    Option<chrono::DateTime<chrono::Utc>>,
    Option<chrono::DateTime<chrono::Utc>>,
) {
    sqlx::query_as("SELECT missing_since, deletion_notice_sent_at FROM users WHERE id = $1")
        .bind(uid)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

fn alice_provider() -> ProviderUser {
    ProviderUser {
        id: 1,
        email: "alice@example.com".into(),
        name: Some("alice".into()),
        slug: Some("alice".into()),
    }
}

#[sqlx::test]
async fn login_during_grace_clears_missing(pool: PgPool) {
    let app = app(pool);
    let uid = user(&app, 1, "alice").await;
    app.login.set_existence(1, Existence::Gone);
    daily(&app.state).await.unwrap();
    let (since, notice) = flags(&app, uid).await;
    assert!(since.is_some() && notice.is_some());

    app.clock.advance(Duration::days(10));
    let again = hbfm::users::find_or_create(&app.db, &alice_provider(), "alice")
        .await
        .unwrap();
    assert_eq!(again.id, uid);
    assert_eq!(flags(&app, uid).await, (None, None));
}

/// The act step re-reads the user: a login between the lookups and the act
/// (which clears the flags) keeps the account.
#[sqlx::test]
async fn login_between_lookup_and_act_prevents_anonymisation(pool: PgPool) {
    let app = app(pool);
    let alice = user(&app, 1, "alice").await;
    user(&app, 2, "bob").await;
    app.login.set_existence(1, Existence::Gone);
    daily(&app.state).await.unwrap();
    app.clock.advance(Duration::days(31));

    // Pass 1 has read alice's row once bob's lookup is reached.
    let (reached, resume) = app.login.pause_lookup(2);
    let state = app.state.clone();
    let run = tokio::spawn(async move { daily(&state).await });
    reached.await.unwrap();
    hbfm::users::find_or_create(&app.db, &alice_provider(), "alice")
        .await
        .unwrap();
    resume.send(()).unwrap();
    let s = run.await.unwrap().unwrap();

    assert_eq!(s.anonymised, 0);
    let (deleted, email): (Option<chrono::DateTime<chrono::Utc>>, Option<String>) =
        sqlx::query_as("SELECT deleted_at, email FROM users WHERE id = $1")
            .bind(alice)
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert!(deleted.is_none());
    assert_eq!(email.as_deref(), Some("alice@example.com"));
}

#[sqlx::test]
async fn provider_error_skips_user(pool: PgPool) {
    let app = app(pool);
    let uid = user(&app, 1, "alice").await;
    add_api_session(&app, uid).await;
    app.login.set_existence(1, Existence::Error);
    let s = daily(&app.state).await.unwrap();
    assert_eq!((s.checked, s.gone, s.errors), (0, 0, 1));
    assert_eq!(count(&app, API, uid).await, 1);
    let since: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT missing_since FROM users WHERE id = $1")
            .bind(uid)
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert!(since.is_none());
    assert!(app.mailer.sent().is_empty());
}

#[sqlx::test]
async fn notice_retried_when_mail_failed(pool: PgPool) {
    let app = app(pool);
    let uid = user(&app, 1, "alice").await;
    app.login.set_existence(1, Existence::Gone);
    app.mailer.set_failing(true);
    daily(&app.state).await.unwrap();
    assert!(app.mailer.sent().is_empty());
    let notice: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT deletion_notice_sent_at FROM users WHERE id = $1")
            .bind(uid)
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert!(notice.is_none());

    app.mailer.set_failing(false);
    app.clock.advance(Duration::days(1));
    daily(&app.state).await.unwrap();
    let sent = app.mailer.sent();
    assert_eq!(sent.len(), 1);
    // The date counts from the day the notice goes out.
    assert!(sent[0].2.contains("On 2026-02-01 "));
}

#[sqlx::test]
async fn old_tokens_and_expired_sessions_deleted(pool: PgPool) {
    // No lookup URL: the cleanup still runs.
    let app = TestApp::new(pool);
    let uid = user(&app, 1, "alice").await;
    let aid = app_id(&app).await;
    let now = app.clock.now();
    for (tok, age) in [("old", 61), ("fresh", 59)] {
        sqlx::query(
            "INSERT INTO auth_tokens (token, application_id, created_at) VALUES ($1, $2, $3)",
        )
        .bind(tok)
        .bind(aid)
        .bind(now - Duration::minutes(age))
        .execute(&app.db)
        .await
        .unwrap();
    }
    for (id, exp) in [("expired", -1), ("live", 1)] {
        sqlx::query("INSERT INTO web_sessions (id, user_id, expires_at) VALUES ($1, $2, $3)")
            .bind(id)
            .bind(uid)
            .bind(now + Duration::hours(exp))
            .execute(&app.db)
            .await
            .unwrap();
    }
    // Leftovers of a deleted user.
    let dead = user(&app, 2, "bob").await;
    add_api_session(&app, dead).await;
    sqlx::query("UPDATE users SET deleted_at = $2 WHERE id = $1")
        .bind(dead)
        .bind(now)
        .execute(&app.db)
        .await
        .unwrap();

    daily(&app.state).await.unwrap();
    let tokens: Vec<String> = sqlx::query_scalar("SELECT token FROM auth_tokens")
        .fetch_all(&app.db)
        .await
        .unwrap();
    assert_eq!(tokens, vec!["fresh".to_string()]);
    let sessions: Vec<String> = sqlx::query_scalar("SELECT id FROM web_sessions")
        .fetch_all(&app.db)
        .await
        .unwrap();
    assert_eq!(sessions, vec!["live".to_string()]);
    assert_eq!(count(&app, API, dead).await, 0);
}

#[tokio::test]
async fn http_user_exists_contract() {
    let server = MockServer::start().await;
    for (id, status) in [(1, 200), (2, 404), (3, 500), (4, 302)] {
        Mock::given(method("GET"))
            .and(path(format!("/users/{id}")))
            .and(header("X-Login-Secret", "s3"))
            .respond_with(ResponseTemplate::new(status).insert_header("Location", "/users/1"))
            .mount(&server)
            .await;
    }
    let p = HttpLoginProvider::new(
        format!("{}/verify", server.uri()),
        Some(format!("{}/users/{{id}}", server.uri())),
        "X-Login-Secret".into(),
        "s3".into(),
    );
    assert!(p.user_exists(1).await.unwrap());
    assert!(!p.user_exists(2).await.unwrap());
    assert!(p.user_exists(3).await.is_err());
    // A redirect is not followed and is an error.
    assert!(p.user_exists(4).await.is_err());
}

#[sqlx::test]
async fn grace_period_counts_from_the_notice(pool: PgPool) {
    let app = app(pool);
    let uid = user(&app, 1, "alice").await;
    app.login.set_existence(1, Existence::Gone);
    app.mailer.set_failing(true);
    daily(&app.state).await.unwrap();
    app.clock.advance(Duration::days(40));
    let s = daily(&app.state).await.unwrap();
    // Missing for 40 days but never notified: not anonymised.
    assert_eq!((s.anonymised, s.unnotified), (0, 1));
    app.mailer.set_failing(false);
    daily(&app.state).await.unwrap();
    assert_eq!(app.mailer.sent().len(), 1);
    app.clock.advance(Duration::days(29));
    assert_eq!(daily(&app.state).await.unwrap().anonymised, 0);
    app.clock.advance(Duration::days(1));
    assert_eq!(daily(&app.state).await.unwrap().anonymised, 1);
    let deleted: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT deleted_at FROM users WHERE id = $1")
            .bind(uid)
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert!(deleted.is_some());
}

#[sqlx::test]
async fn no_mailer_never_anonymises(pool: PgPool) {
    let app = app(pool);
    let uid = user(&app, 1, "alice").await;
    add_api_session(&app, uid).await;
    let mut state = app.state.clone();
    state.mailer = None;
    app.login.set_existence(1, Existence::Gone);
    let s = daily(&state).await.unwrap();
    assert_eq!(s.unnotified, 1);
    assert_eq!(count(&app, API, uid).await, 0);
    app.clock.advance(Duration::days(90));
    let s = daily(&state).await.unwrap();
    assert_eq!((s.anonymised, s.unnotified), (0, 1));
    let deleted: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT deleted_at FROM users WHERE id = $1")
            .bind(uid)
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert!(deleted.is_none());
}

#[sqlx::test]
async fn provider_error_on_day_30_does_not_anonymise(pool: PgPool) {
    let app = app(pool);
    let uid = user(&app, 1, "alice").await;
    app.login.set_existence(1, Existence::Gone);
    daily(&app.state).await.unwrap();
    app.clock.advance(Duration::days(30));
    app.login.set_existence(1, Existence::Error);
    let s = daily(&app.state).await.unwrap();
    assert_eq!((s.anonymised, s.errors), (0, 1));
    let deleted: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT deleted_at FROM users WHERE id = $1")
            .bind(uid)
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert!(deleted.is_none());
}

async fn missing_count(app: &TestApp) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE missing_since IS NOT NULL")
        .fetch_one(&app.db)
        .await
        .unwrap()
}

#[sqlx::test]
async fn mass_disappearance_is_refused(pool: PgPool) {
    let app = app(pool);
    for i in 1..=10 {
        let uid = user(&app, i, &format!("u{i}")).await;
        add_api_session(&app, uid).await;
    }
    for i in 1..=8 {
        app.login.set_existence(i, Existence::Gone);
    }
    let s = daily(&app.state).await.unwrap();
    assert!(s.refused);
    assert_eq!(s.gone, 8);
    assert_eq!(missing_count(&app).await, 0);
    let sessions: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM api_sessions")
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(sessions, 10);
    assert!(app.mailer.sent().is_empty());
}

#[sqlx::test]
async fn a_few_gone_among_many_are_handled(pool: PgPool) {
    let app = app(pool);
    for i in 1..=100 {
        user(&app, i, &format!("u{i}")).await;
    }
    app.login.set_existence(1, Existence::Gone);
    app.login.set_existence(2, Existence::Gone);
    let s = daily(&app.state).await.unwrap();
    assert!(!s.refused);
    assert_eq!(s.checked, 100);
    assert_eq!(missing_count(&app).await, 2);
    assert_eq!(app.mailer.sent().len(), 2);
}

#[sqlx::test]
async fn known_missing_users_do_not_trigger_refusal(pool: PgPool) {
    let app = app(pool);
    for i in 1..=100 {
        user(&app, i, &format!("u{i}")).await;
    }
    let mut state = app.state.clone();
    state.mailer = None;
    for i in 1..=10 {
        app.login.set_existence(i, Existence::Gone);
    }
    daily(&state).await.unwrap();
    // 10 new at once on 100 users is refused.
    assert_eq!(missing_count(&app).await, 0);
    // Make them known missing by hand, as an earlier accepted run would have.
    sqlx::query("UPDATE users SET missing_since = $1 WHERE provider_user_id <= 10")
        .bind(app.clock.now())
        .execute(&app.db)
        .await
        .unwrap();
    app.clock.advance(Duration::days(1));
    app.login.set_existence(11, Existence::Gone);
    let s = daily(&state).await.unwrap();
    assert!(!s.refused);
    assert_eq!((s.gone, s.new_gone), (11, 1));
    assert_eq!(missing_count(&app).await, 11);
}
