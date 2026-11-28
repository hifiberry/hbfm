mod common;

use chrono::Duration;
use common::TestApp;
use hbfm::api::{auth, signature::sign, Params};
use hbfm::login::ProviderUser;
use hbfm::Clock;
use serde_json::Value;
use sqlx::PgPool;

fn provider_user(id: i64, email: &str, slug: &str) -> ProviderUser {
    ProviderUser {
        id,
        email: email.into(),
        name: Some("Test User".into()),
        slug: Some(slug.into()),
    }
}

fn urlenc(s: &str) -> String {
    form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

/// Call a method as JSON, signing with `secret` when given.
async fn call(app: &TestApp, key: &str, secret: Option<&str>, extra: &[(&str, &str)]) -> Value {
    let mut pairs: Vec<(String, String)> = vec![("api_key".into(), key.into())];
    pairs.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    if let Some(secret) = secret {
        let q = pairs
            .iter()
            .map(|(k, v)| format!("{k}={}", urlenc(v)))
            .collect::<Vec<_>>()
            .join("&");
        let sig = sign(&Params::from_request(&q, None), secret);
        pairs.push(("api_sig".into(), sig));
    }
    pairs.push(("format".into(), "json".into()));
    let form: Vec<(&str, &str)> = pairs
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let r = app.post_form("/2.0/", &form).await;
    serde_json::from_str(&r.body).unwrap_or_else(|_| panic!("not json: {}", r.body))
}

async fn setup(pool: PgPool) -> (TestApp, String, String) {
    let (key, secret) = hbfm::apps::register(&pool, "test").await.unwrap();
    (TestApp::new(pool), key, secret)
}

async fn new_user(app: &TestApp, id: i64, email: &str, slug: &str) -> hbfm::users::User {
    hbfm::users::find_or_create(&app.db, &provider_user(id, email, slug), slug)
        .await
        .unwrap()
}

async fn token(app: &TestApp, key: &str) -> String {
    let v = call(app, key, None, &[("method", "auth.getToken")]).await;
    v["token"].as_str().unwrap().to_string()
}

fn is_hex32(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn state_of(app: &TestApp) -> hbfm::AppState {
    hbfm::AppState {
        db: app.db.clone(),
        config: std::sync::Arc::new(common::test_config()),
        clock: app.clock.clone(),
        login: app.login.clone(),
        caches: hbfm::cache::Caches::default(),
        now_playing: hbfm::nowplaying::NowPlaying::default(),
        limits: Default::default(),
        lastfm: None,
        mailer: None,
        exports: Default::default(),
    }
}

async fn get_session(app: &TestApp, key: &str, secret: &str, t: &str) -> Value {
    call(
        app,
        key,
        Some(secret),
        &[("method", "auth.getSession"), ("token", t)],
    )
    .await
}

async fn mobile(app: &TestApp, key: &str, secret: &str, name: &str, pw: &str) -> Value {
    call(
        app,
        key,
        Some(secret),
        &[
            ("method", "auth.getMobileSession"),
            ("username", name),
            ("password", pw),
        ],
    )
    .await
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn token_flow(pool: PgPool) {
    let (app, key, secret) = setup(pool).await;
    let user = new_user(&app, 1, "a@example.com", "alice").await;
    let t = token(&app, &key).await;
    assert!(is_hex32(&t), "{t}");
    auth::approve_token(&app.db, &*app.clock, &t, user.id)
        .await
        .unwrap();
    let v = get_session(&app, &key, &secret, &t).await;
    assert_eq!(v["session"]["name"], "alice", "{v}");
    let sk = v["session"]["key"].as_str().unwrap();
    assert!(is_hex32(sk), "{sk}");
    let app_id: i64 = sqlx::query_scalar("SELECT id FROM applications WHERE api_key = $1")
        .bind(&key)
        .fetch_one(&app.db)
        .await
        .unwrap();
    let resolved = auth::session_user(&state_of(&app), sk, app_id)
        .await
        .unwrap();
    assert_eq!(resolved.id, user.id);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn unapproved_token_is_14(pool: PgPool) {
    let (app, key, secret) = setup(pool).await;
    let t = token(&app, &key).await;
    let v = get_session(&app, &key, &secret, &t).await;
    assert_eq!(v["error"], 14, "{v}");
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn expired_token_is_15(pool: PgPool) {
    let (app, key, secret) = setup(pool).await;
    let user = new_user(&app, 1, "a@example.com", "alice").await;
    let t = token(&app, &key).await;
    auth::approve_token(&app.db, &*app.clock, &t, user.id)
        .await
        .unwrap();
    app.clock.advance(Duration::minutes(61));
    let v = get_session(&app, &key, &secret, &t).await;
    assert_eq!(v["error"], 15, "{v}");
    // Approving an expired token is refused too.
    assert_eq!(
        auth::approve_token(&app.db, &*app.clock, &t, user.id).await,
        Err(auth::ApproveError::Expired)
    );
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn approve_unknown_token(pool: PgPool) {
    let (app, _, _) = setup(pool).await;
    assert_eq!(
        auth::approve_token(&app.db, &*app.clock, "nope", 1).await,
        Err(auth::ApproveError::Unknown)
    );
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn token_valid_just_before_an_hour(pool: PgPool) {
    let (app, key, secret) = setup(pool).await;
    let user = new_user(&app, 1, "a@example.com", "alice").await;
    let t = token(&app, &key).await;
    auth::approve_token(&app.db, &*app.clock, &t, user.id)
        .await
        .unwrap();
    app.clock.advance(Duration::minutes(59));
    let v = get_session(&app, &key, &secret, &t).await;
    assert!(v["session"]["key"].is_string(), "{v}");
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn token_is_single_use(pool: PgPool) {
    let (app, key, secret) = setup(pool).await;
    let user = new_user(&app, 1, "a@example.com", "alice").await;
    let t = token(&app, &key).await;
    auth::approve_token(&app.db, &*app.clock, &t, user.id)
        .await
        .unwrap();
    let first = get_session(&app, &key, &secret, &t).await;
    assert!(first["session"]["key"].is_string(), "{first}");
    let second = get_session(&app, &key, &secret, &t).await;
    assert_eq!(second["error"], 4, "{second}");
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM api_sessions")
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(n, 1);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn unknown_token_is_4(pool: PgPool) {
    let (app, key, secret) = setup(pool).await;
    let v = get_session(&app, &key, &secret, "deadbeef").await;
    assert_eq!(v["error"], 4, "{v}");
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn token_of_another_app_is_4(pool: PgPool) {
    let (app, key, _) = setup(pool.clone()).await;
    let (key2, secret2) = hbfm::apps::register(&pool, "other").await.unwrap();
    let user = new_user(&app, 1, "a@example.com", "alice").await;
    let t = token(&app, &key).await;
    auth::approve_token(&app.db, &*app.clock, &t, user.id)
        .await
        .unwrap();
    let v = get_session(&app, &key2, &secret2, &t).await;
    assert_eq!(v["error"], 4, "{v}");
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn get_session_requires_signature(pool: PgPool) {
    let (app, key, _) = setup(pool).await;
    let t = token(&app, &key).await;
    let v = call(
        &app,
        &key,
        None,
        &[("method", "auth.getSession"), ("token", &t)],
    )
    .await;
    assert_eq!(v["error"], 13, "{v}");
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn get_token_unsigned_works(pool: PgPool) {
    let (app, key, _) = setup(pool).await;
    let r = app
        .get(&format!(
            "/2.0/?method=auth.getToken&api_key={key}&format=json"
        ))
        .await;
    let v: Value = serde_json::from_str(&r.body).unwrap();
    assert!(is_hex32(v["token"].as_str().unwrap()), "{}", r.body);
    let r = app
        .get(&format!("/2.0/?method=auth.getToken&api_key={key}"))
        .await;
    assert!(r.body.contains("<token>"), "{}", r.body);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn mobile_session_by_login(pool: PgPool) {
    let (app, key, secret) = setup(pool).await;
    app.login
        .add("alice", "pw", provider_user(1, "a@example.com", "alice"));
    let v = mobile(&app, &key, &secret, "alice", "pw").await;
    assert_eq!(v["session"]["name"], "alice", "{v}");
    assert!(is_hex32(v["session"]["key"].as_str().unwrap()));
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn mobile_session_by_email(pool: PgPool) {
    let (app, key, secret) = setup(pool).await;
    app.login.add(
        "a@example.com",
        "pw",
        provider_user(1, "a@example.com", "alice"),
    );
    let v = mobile(&app, &key, &secret, "a@example.com", "pw").await;
    assert_eq!(v["session"]["name"], "alice", "{v}");
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn mobile_session_by_hbfm_username(pool: PgPool) {
    let (app, key, secret) = setup(pool).await;
    // The provider knows only the email; the account already exists here.
    new_user(&app, 1, "a@example.com", "alice").await;
    app.login.add(
        "a@example.com",
        "pw",
        provider_user(1, "a@example.com", "alice"),
    );
    let v = mobile(&app, &key, &secret, "alice", "pw").await;
    assert_eq!(v["session"]["name"], "alice", "{v}");
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn mobile_session_creates_account_on_first_use(pool: PgPool) {
    let (app, key, secret) = setup(pool).await;
    app.login
        .add("bob", "pw", provider_user(7, "b@example.com", "bob"));
    assert!(hbfm::users::by_username(&app.db, "bob")
        .await
        .unwrap()
        .is_none());
    mobile(&app, &key, &secret, "bob", "pw").await;
    let u = hbfm::users::by_username(&app.db, "bob")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(u.email.as_deref(), Some("b@example.com"));
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn mobile_session_wrong_password_is_4(pool: PgPool) {
    let (app, key, secret) = setup(pool).await;
    new_user(&app, 1, "a@example.com", "alice").await;
    app.login.add(
        "a@example.com",
        "pw",
        provider_user(1, "a@example.com", "alice"),
    );
    for name in ["alice", "nobody"] {
        let v = mobile(&app, &key, &secret, name, "wrong").await;
        assert_eq!(v["error"], 4, "{v}");
    }
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn mobile_session_provider_down_is_8(pool: PgPool) {
    let (app, key, secret) = setup(pool).await;
    app.login.set_down(true);
    let v = mobile(&app, &key, &secret, "alice", "pw").await;
    assert_eq!(v["error"], 8, "{v}");
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn mobile_session_requires_signature(pool: PgPool) {
    let (app, key, _) = setup(pool).await;
    let v = call(
        &app,
        &key,
        None,
        &[
            ("method", "auth.getMobileSession"),
            ("username", "alice"),
            ("password", "pw"),
        ],
    )
    .await;
    assert_eq!(v["error"], 13, "{v}");
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn json_session_shape(pool: PgPool) {
    let (app, key, secret) = setup(pool).await;
    app.login
        .add("alice", "pw", provider_user(1, "a@example.com", "alice"));
    let v = mobile(&app, &key, &secret, "alice", "pw").await;
    let sk = v["session"]["key"].as_str().unwrap();
    assert_eq!(
        v,
        serde_json::json!({"session":{"name":"alice","key":sk,"subscriber":0}})
    );
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn session_user_unknown_deleted_and_last_used(pool: PgPool) {
    let (app, key, _) = setup(pool).await;
    let state = state_of(&app);
    assert_eq!(
        auth::session_user(&state, "nope", 1)
            .await
            .unwrap_err()
            .code,
        9
    );
    let user = new_user(&app, 1, "a@example.com", "alice").await;
    let app_id: i64 = sqlx::query_scalar("SELECT id FROM applications WHERE api_key = $1")
        .bind(&key)
        .fetch_one(&app.db)
        .await
        .unwrap();
    let sk = auth::create_session(&app.db, user.id, app_id, app.clock.now())
        .await
        .unwrap();
    app.clock.advance(Duration::minutes(5));
    auth::session_user(&state, &sk, app_id).await.unwrap();
    let used: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT last_used_at FROM api_sessions WHERE session_key = $1")
            .bind(&sk)
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert_eq!(used, Some(app.clock.now()));
    sqlx::query("UPDATE users SET deleted_at = now() WHERE id = $1")
        .bind(user.id)
        .execute(&app.db)
        .await
        .unwrap();
    // Anonymisation drops the user's cached sessions (see `Caches`).
    state.caches.forget_user_sessions(user.id).await;
    assert_eq!(
        auth::session_user(&state, &sk, app_id)
            .await
            .unwrap_err()
            .code,
        9
    );
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn session_user_database_error_is_8_not_9(pool: PgPool) {
    let (app, _, _) = setup(pool).await;
    let state = state_of(&app);
    app.db.close().await;
    assert_eq!(
        auth::session_user(&state, "any", 1).await.unwrap_err().code,
        8
    );
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn token_approved_by_one_user_cannot_be_taken_over(pool: PgPool) {
    let (app, key, secret) = setup(pool).await;
    let alice = new_user(&app, 1, "a@example.com", "alice").await;
    let bob = new_user(&app, 2, "b@example.com", "bob").await;
    let t = token(&app, &key).await;
    auth::approve_token(&app.db, &*app.clock, &t, alice.id)
        .await
        .unwrap();
    assert_eq!(
        auth::approve_token(&app.db, &*app.clock, &t, bob.id).await,
        Err(auth::ApproveError::Unknown)
    );
    // The same user approving again is harmless.
    auth::approve_token(&app.db, &*app.clock, &t, alice.id)
        .await
        .unwrap();
    let v = get_session(&app, &key, &secret, &t).await;
    assert_eq!(v["session"]["name"], "alice", "{v}");
}

/// Resolve `key` once so the application is cached and survives a closed pool.
async fn warm_app_cache(app: &TestApp, key: &str) {
    token(app, key).await;
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn get_session_closed_pool_is_8(pool: PgPool) {
    let (app, key, secret) = setup(pool).await;
    warm_app_cache(&app, &key).await;
    app.db.close().await;
    let v = get_session(&app, &key, &secret, "whatever").await;
    assert_eq!(v["error"], 8, "{v}");
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn get_session_user_lookup_error_is_8_not_4(pool: PgPool) {
    let (app, key, secret) = setup(pool).await;
    let user = new_user(&app, 1, "a@example.com", "alice").await;
    let t = token(&app, &key).await;
    auth::approve_token(&app.db, &*app.clock, &t, user.id)
        .await
        .unwrap();
    // The token row is readable, but the user lookup fails.
    sqlx::query("ALTER TABLE users RENAME TO users_unavailable")
        .execute(&app.db)
        .await
        .unwrap();
    let v = get_session(&app, &key, &secret, &t).await;
    assert_eq!(v["error"], 8, "{v}");
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn get_mobile_session_closed_pool_is_8_not_4(pool: PgPool) {
    let (app, key, secret) = setup(pool).await;
    warm_app_cache(&app, &key).await;
    app.db.close().await;
    // The provider rejects the typed name, so hbfm looks the name up itself.
    let v = mobile(&app, &key, &secret, "alice", "pw").await;
    assert_eq!(v["error"], 8, "{v}");
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn session_key_only_works_with_its_own_application(pool: PgPool) {
    let (app, key_a, secret_a) = setup(pool).await;
    let (key_b, secret_b) = hbfm::apps::register(&app.db, "other").await.unwrap();
    let user = new_user(&app, 1, "a@example.com", "alice").await;
    let app_a: i64 = sqlx::query_scalar("SELECT id FROM applications WHERE api_key = $1")
        .bind(&key_a)
        .fetch_one(&app.db)
        .await
        .unwrap();
    let sk = auth::create_session(&app.db, user.id, app_a, app.clock.now())
        .await
        .unwrap();
    let now_playing = |key: &'static str| {
        [
            ("method", "track.updateNowPlaying"),
            ("artist", "A"),
            ("track", key),
            ("sk", sk.as_str()),
        ]
    };
    // Uncached: the wrong application is refused.
    let v = call(&app, &key_b, Some(&secret_b), &now_playing("t")).await;
    assert_eq!(v["error"], 9, "{v}");
    // The right one works (and caches the session) ...
    let v = call(&app, &key_a, Some(&secret_a), &now_playing("t")).await;
    assert!(v.get("nowplaying").is_some(), "{v}");
    // ... and the cached session is still refused to the wrong one.
    let v = call(&app, &key_b, Some(&secret_b), &now_playing("t")).await;
    assert_eq!(v["error"], 9, "{v}");
    let v = call(
        &app,
        &key_b,
        None,
        &[
            ("method", "track.getInfo"),
            ("artist", "A"),
            ("track", "t"),
            ("sk", &sk),
        ],
    )
    .await;
    assert_eq!(v["error"], 9, "{v}");
}
