mod common;

use axum::http::StatusCode;
use chrono::{Duration, TimeZone, Utc};
use common::{TestApp, TestResponse};
use hbfm::login::ProviderUser;
use hbfm::nowplaying::NowPlayingEntry;
use hbfm::scrobbles::{store, NewScrobble, Source};
use hbfm::Clock;
use sqlx::PgPool;

const FOREIGN: (&str, &str) = ("origin", "http://evil.example");

fn provider(id: i64, slug: &str) -> ProviderUser {
    ProviderUser {
        id,
        email: format!("{slug}@example.com"),
        name: None,
        slug: Some(slug.into()),
    }
}

/// A user plus a web session cookie header value.
async fn user_with_cookie(app: &TestApp, id: i64, slug: &str) -> (i64, String) {
    let u = hbfm::users::find_or_create(&app.db, &provider(id, slug), slug)
        .await
        .unwrap();
    let sid = hbfm::web::session::create(&app.db, u.id, app.clock.now())
        .await
        .unwrap();
    (u.id, format!("hbfm_session={sid}"))
}

fn scrobble(minute: i64, artist: &str, track: &str, album: Option<&str>) -> NewScrobble {
    NewScrobble {
        played_at: Utc.with_ymd_and_hms(2025, 12, 1, 0, 0, 0).unwrap() + Duration::minutes(minute),
        artist: artist.into(),
        track: track.into(),
        album: album.map(String::from),
        album_artist: None,
        track_number: None,
        duration_secs: None,
        mbid: None,
        chosen_by_user: true,
    }
}

async fn add(app: &TestApp, user: i64, s: NewScrobble) {
    store(&app.db, user, None, Source::Api, &s).await.unwrap();
}

/// Track names listed on the page, in order ("T<n>" markers).
fn tracks(body: &str) -> Vec<String> {
    let mut out = vec![];
    let mut rest = body;
    while let Some(i) = rest.find("data-track=\"") {
        rest = &rest[i + 12..];
        let end = rest.find('"').unwrap();
        out.push(rest[..end].to_string());
        rest = &rest[end..];
    }
    out
}

/// The href of the "Older" link, HTML-unescaped.
fn older(body: &str) -> Option<String> {
    let i = body.find("class=\"older\" href=\"")?;
    let rest = &body[i + 20..];
    Some(
        rest[..rest.find('"')?]
            .replace("&amp;", "&")
            .replace("&#38;", "&"),
    )
}

async fn page(app: &TestApp, cookie: &str, uri: &str) -> TestResponse {
    app.get_with(uri, &[("cookie", cookie)]).await
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn history_newest_first_and_pages(pool: PgPool) {
    let app = TestApp::new(pool);
    let (uid, cookie) = user_with_cookie(&app, 1, "alice").await;
    for i in 0..120 {
        add(&app, uid, scrobble(i, "Artist", &format!("T{i:03}"), None)).await;
    }
    let p1 = page(&app, &cookie, "/").await;
    assert_eq!(p1.status, StatusCode::OK);
    let t1 = tracks(&p1.body);
    assert_eq!(t1.len(), 50);
    assert_eq!(t1[0], "T119");
    assert!(p1.body.contains("2025-12-01 01:59"), "UTC time format");
    let l1 = older(&p1.body).expect("older link on page 1");
    let p2 = page(&app, &cookie, &l1).await;
    let t2 = tracks(&p2.body);
    assert_eq!(t2.len(), 50);
    assert_eq!(t2[0], "T069");
    let l2 = older(&p2.body).expect("older link on page 2");
    let p3 = page(&app, &cookie, &l2).await;
    let t3 = tracks(&p3.body);
    assert_eq!(t3.len(), 20);
    assert_eq!(t3[19], "T000");
    assert!(older(&p3.body).is_none());
    let all: Vec<String> = [t1, t2, t3].concat();
    let expected: Vec<String> = (0..120).rev().map(|i| format!("T{i:03}")).collect();
    assert_eq!(all, expected, "no repeats, no gaps");
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn history_is_private(pool: PgPool) {
    let app = TestApp::new(pool);
    let (a, cookie_a) = user_with_cookie(&app, 1, "alice").await;
    let (b, _) = user_with_cookie(&app, 2, "bob").await;
    add(&app, a, scrobble(0, "X", "AliceSong", None)).await;
    add(&app, b, scrobble(1, "Y", "BobSong", None)).await;
    let r = page(&app, &cookie_a, "/").await;
    assert!(r.body.contains("AliceSong"));
    assert!(!r.body.contains("BobSong"));
    let r = page(&app, &cookie_a, "/?q=BobSong").await;
    assert!(!r.body.contains("BobSong</"), "{}", r.body);
    assert!(tracks(&r.body).is_empty());
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn search_matches_album_and_escapes_wildcards(pool: PgPool) {
    let app = TestApp::new(pool);
    let (uid, cookie) = user_with_cookie(&app, 1, "alice").await;
    add(&app, uid, scrobble(0, "A", "Literal", Some("100%"))).await;
    add(&app, uid, scrobble(1, "A", "Wild", Some("1000 hits"))).await;
    add(&app, uid, scrobble(2, "A", "Under", Some("a_b"))).await;
    add(&app, uid, scrobble(3, "A", "NotUnder", Some("axb"))).await;
    assert_eq!(
        tracks(&page(&app, &cookie, "/?q=100%25").await.body),
        ["Literal"]
    );
    assert_eq!(
        tracks(&page(&app, &cookie, "/?q=a_b").await.body),
        ["Under"]
    );
    // Case-insensitive, album is searched.
    assert_eq!(
        tracks(&page(&app, &cookie, "/?q=HITS").await.body),
        ["Wild"]
    );
    // Blank query means no filter.
    assert_eq!(
        tracks(&page(&app, &cookie, "/?q=%20%20").await.body).len(),
        4
    );
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn search_is_kept_in_older_link(pool: PgPool) {
    let app = TestApp::new(pool);
    let (uid, cookie) = user_with_cookie(&app, 1, "alice").await;
    for i in 0..60 {
        add(&app, uid, scrobble(i, "Findme", &format!("T{i:03}"), None)).await;
    }
    let r = page(&app, &cookie, "/?q=findme").await;
    assert!(older(&r.body).unwrap().contains("q=findme"));
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn malformed_cursor_is_first_page(pool: PgPool) {
    let app = TestApp::new(pool);
    let (uid, cookie) = user_with_cookie(&app, 1, "alice").await;
    add(&app, uid, scrobble(0, "A", "T000", None)).await;
    for bad in ["junk", "2025-13-99,1", "2025-12-01T00:00:00Z,x", ","] {
        let r = page(&app, &cookie, &format!("/?before={bad}")).await;
        assert_eq!(r.status, StatusCode::OK, "cursor {bad}");
        assert_eq!(tracks(&r.body), ["T000"], "cursor {bad}");
    }
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn loved_tracks_are_marked(pool: PgPool) {
    let app = TestApp::new(pool);
    let (uid, cookie) = user_with_cookie(&app, 1, "alice").await;
    add(&app, uid, scrobble(0, "A", "Loved", None)).await;
    add(&app, uid, scrobble(1, "A", "Plain", None)).await;
    hbfm::scrobbles::love(&app.db, uid, "a", "LOVED", app.clock.now())
        .await
        .unwrap();
    let r = page(&app, &cookie, "/").await;
    assert_eq!(r.body.matches("class=\"loved\"").count(), 1);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn history_requires_login(pool: PgPool) {
    let app = TestApp::new(pool);
    let r = app.get("/").await;
    assert!(r.status.is_redirection());
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn now_playing_shown(pool: PgPool) {
    let app = TestApp::new(pool);
    let (uid, cookie) = user_with_cookie(&app, 1, "alice").await;
    let now = app.clock.now();
    app.now_playing
        .set(
            uid,
            NowPlayingEntry {
                artist: "Playing Artist".into(),
                track: "Playing Track".into(),
                album: None,
                started: now,
                expires: now + Duration::minutes(5),
            },
        )
        .await;
    let r = page(&app, &cookie, "/").await;
    assert!(r.body.contains("Now playing"));
    assert!(r.body.contains("Playing Track"));
    app.clock.advance(Duration::minutes(6));
    let r = page(&app, &cookie, "/").await;
    assert!(!r.body.contains("Playing Track"));
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn page_escapes_html(pool: PgPool) {
    let app = TestApp::new(pool);
    let (uid, cookie) = user_with_cookie(&app, 1, "alice").await;
    add(
        &app,
        uid,
        scrobble(0, "<script>alert(1)</script>", "T", None),
    )
    .await;
    let r = page(&app, &cookie, "/").await;
    assert!(!r.body.contains("<script>alert"));
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn pages_link_each_other_and_offer_logout(pool: PgPool) {
    let app = TestApp::new(pool);
    let (_, cookie) = user_with_cookie(&app, 1, "alice").await;
    let r = page(&app, &cookie, "/").await;
    assert!(r.body.contains("href=\"/account\""));
    assert!(r.body.contains("action=\"/logout\""));
    let r = page(&app, &cookie, "/account").await;
    assert!(r.body.contains("href=\"/\""));
}

/// Create an API session for `user` under an application; returns the key.
async fn api_session(app: &TestApp, user: i64, app_name: Option<&str>, api_key: &str) -> String {
    let a = hbfm::apps::resolve(&app.db, &hbfm::cache::Caches::default(), api_key)
        .await
        .unwrap();
    if let Some(n) = app_name {
        sqlx::query("UPDATE applications SET name = $2 WHERE id = $1")
            .bind(a.id)
            .bind(n)
            .execute(&app.db)
            .await
            .unwrap();
    }
    hbfm::api::auth::create_session(&app.db, user, a.id, app.clock.now())
        .await
        .unwrap()
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn account_lists_devices(pool: PgPool) {
    let app = TestApp::new(pool);
    let (uid, cookie) = user_with_cookie(&app, 1, "alice").await;
    let named = api_session(&app, uid, Some("My Player"), "key-one").await;
    let unnamed = api_session(&app, uid, None, "key-two-unnamed").await;
    let r = page(&app, &cookie, "/account").await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("alice"));
    assert!(r.body.contains("My Player"));
    assert!(r.body.contains("key-two-unnamed"));
    for k in [&named, &unnamed] {
        // Only the first 8 characters are shown; the full key never is.
        assert!(!r.body.contains(k.as_str()), "{}", r.body);
        assert!(r.body.contains(&k[..8]));
        let id = handle(&app, k).await;
        assert!(
            r.body
                .contains(&format!("action=\"/account/sessions/{id}/revoke\"")),
            "{}",
            r.body
        );
    }
}

/// The non-secret handle the account page uses for a session.
async fn handle(app: &TestApp, sk: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM api_sessions WHERE session_key = $1")
        .bind(sk)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

async fn revoke(app: &TestApp, cookie: &str, id: &str) -> TestResponse {
    app.post_form_with(
        &format!("/account/sessions/{id}/revoke"),
        &[("cookie", cookie)],
        &[],
    )
    .await
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn revoke_by_full_key_or_unknown_handle_is_404(pool: PgPool) {
    let app = TestApp::new(pool);
    let (uid, cookie) = user_with_cookie(&app, 1, "alice").await;
    let sk = api_session(&app, uid, Some("P"), "k1").await;
    let id = handle(&app, &sk).await;
    for bad in [sk.clone(), (id + 1000).to_string(), "x".into()] {
        let r = revoke(&app, &cookie, &bad).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{bad}");
    }
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM api_sessions")
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(n, 1);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn revoke_own_session(pool: PgPool) {
    let app = TestApp::new(pool);
    let (uid, cookie) = user_with_cookie(&app, 1, "alice").await;
    let sk = api_session(&app, uid, Some("P"), "k1").await;
    let id = handle(&app, &sk).await;
    let r = revoke(&app, &cookie, &id.to_string()).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(r.headers.get("location").unwrap(), "/account");
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM api_sessions")
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(n, 0);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn revoke_other_users_session_is_404(pool: PgPool) {
    let app = TestApp::new(pool);
    let (_, cookie_a) = user_with_cookie(&app, 1, "alice").await;
    let (b, _) = user_with_cookie(&app, 2, "bob").await;
    let sk = api_session(&app, b, Some("P"), "k1").await;
    let id = handle(&app, &sk).await;
    let r = revoke(&app, &cookie_a, &id.to_string()).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM api_sessions")
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(n, 1);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn foreign_origin_posts_are_403(pool: PgPool) {
    let app = TestApp::new(pool);
    let (uid, cookie) = user_with_cookie(&app, 1, "alice").await;
    let sk = api_session(&app, uid, Some("P"), "k1").await;
    let r = app
        .post_form_with(
            "/account/username",
            &[("cookie", &cookie), FOREIGN],
            &[("username", "mallory")],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let id = handle(&app, &sk).await;
    let r = app
        .post_form_with(
            &format!("/account/sessions/{id}/revoke"),
            &[("cookie", &cookie), FOREIGN],
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let name: String = sqlx::query_scalar("SELECT username FROM users WHERE id = $1")
        .bind(uid)
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(name, "alice");
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM api_sessions")
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(n, 1);
}

async fn rename(app: &TestApp, cookie: &str, name: &str) -> TestResponse {
    app.post_form_with(
        "/account/username",
        &[("cookie", cookie)],
        &[("username", name)],
    )
    .await
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn rename_works_and_shows_cleaned_name(pool: PgPool) {
    let app = TestApp::new(pool);
    let (uid, cookie) = user_with_cookie(&app, 1, "alice").await;
    let r = rename(&app, &cookie, "Bob  The_Builder!").await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("bob-the_builder"));
    let name: String = sqlx::query_scalar("SELECT username FROM users WHERE id = $1")
        .bind(uid)
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(name, "bob-the_builder");
    // Renaming to the current name is fine.
    assert_eq!(
        rename(&app, &cookie, "bob-the_builder").await.status,
        StatusCode::OK
    );
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn rename_taken_is_409(pool: PgPool) {
    let app = TestApp::new(pool);
    let (uid, cookie) = user_with_cookie(&app, 1, "alice").await;
    user_with_cookie(&app, 2, "bob").await;
    let r = rename(&app, &cookie, "Bob").await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert!(r.body.contains("That name is taken."));
    let name: String = sqlx::query_scalar("SELECT username FROM users WHERE id = $1")
        .bind(uid)
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(name, "alice");
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn rename_deleted_prefix_refused(pool: PgPool) {
    let app = TestApp::new(pool);
    let (_, cookie) = user_with_cookie(&app, 1, "alice").await;
    let r = rename(&app, &cookie, "deleted-42").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = rename(&app, &cookie, "Deleted-Someone").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn rename_too_short_or_empty_refused(pool: PgPool) {
    let app = TestApp::new(pool);
    let (_, cookie) = user_with_cookie(&app, 1, "alice").await;
    for bad in ["a", "", "!!!", "  "] {
        assert_eq!(
            rename(&app, &cookie, bad).await.status,
            StatusCode::BAD_REQUEST,
            "{bad:?}"
        );
    }
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn rename_long_is_cut_to_32(pool: PgPool) {
    let app = TestApp::new(pool);
    let (uid, cookie) = user_with_cookie(&app, 1, "alice").await;
    let r = rename(&app, &cookie, &"x".repeat(50)).await;
    assert_eq!(r.status, StatusCode::OK);
    let name: String = sqlx::query_scalar("SELECT username FROM users WHERE id = $1")
        .bind(uid)
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(name, "x".repeat(32));
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn rename_of_deleted_account_changes_nothing(pool: PgPool) {
    let app = TestApp::new(pool);
    let (uid, cookie) = user_with_cookie(&app, 1, "alice").await;
    sqlx::query("UPDATE users SET deleted_at = now() WHERE id = $1")
        .bind(uid)
        .execute(&app.db)
        .await
        .unwrap();
    // The race itself (deleted after the session lookup) is exercised on the
    // store function; the HTTP path must not succeed either.
    assert_eq!(
        hbfm::users::rename(&app.db, uid, "mallory").await.unwrap(),
        0
    );
    let r = rename(&app, &cookie, "mallory").await;
    assert!(r.status.is_redirection(), "status {}", r.status);
    assert!(r
        .headers
        .get("location")
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("/login"));
    let name: String = sqlx::query_scalar("SELECT username FROM users WHERE id = $1")
        .bind(uid)
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(name, "alice");
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn session_lookup_database_error_is_503_not_logged_out(pool: PgPool) {
    let app = TestApp::new(pool);
    let (_, cookie) = user_with_cookie(&app, 1, "alice").await;
    app.db.close().await;
    for uri in ["/", "/account"] {
        let r = page(&app, &cookie, uri).await;
        assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{uri}");
        assert!(r.body.contains("try again later"), "{}", r.body);
    }
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn web_pages_refuse_framing_and_caching(pool: PgPool) {
    let app = TestApp::new(pool);
    let (_, cookie) = user_with_cookie(&app, 1, "alice").await;
    let a = hbfm::apps::resolve(&app.db, &hbfm::cache::Caches::default(), "k")
        .await
        .unwrap();
    let token = "0123456789abcdef0123456789abcdef";
    sqlx::query("INSERT INTO auth_tokens (token, application_id, created_at) VALUES ($1, $2, $3)")
        .bind(token)
        .bind(a.id)
        .bind(app.clock.now())
        .execute(&app.db)
        .await
        .unwrap();
    let approval = format!("/api/auth/?api_key=k&token={token}");
    let header =
        |r: &TestResponse, name: &str| r.headers.get(name).map(|v| v.to_str().unwrap().to_string());
    for (uri, with_cookie) in [
        ("/login", false),
        ("/", false),
        ("/", true),
        ("/account", true),
        (approval.as_str(), true),
    ] {
        let r = if with_cookie {
            page(&app, &cookie, uri).await
        } else {
            app.get(uri).await
        };
        assert_eq!(
            header(&r, "x-frame-options").as_deref(),
            Some("DENY"),
            "{uri}"
        );
        assert_eq!(
            header(&r, "content-security-policy").as_deref(),
            Some("frame-ancestors 'none'"),
            "{uri}"
        );
        if with_cookie {
            assert_eq!(r.status, StatusCode::OK, "{uri}");
            assert_eq!(
                header(&r, "cache-control").as_deref(),
                Some("no-store"),
                "{uri}"
            );
        }
    }
    // A logged-in POST answer is not cached either.
    let r = rename(&app, &cookie, "alicia").await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(header(&r, "cache-control").as_deref(), Some("no-store"));
    // The API is not a web page.
    let r = app
        .get("/2.0/?method=auth.getToken&api_key=k&format=json")
        .await;
    assert!(header(&r, "x-frame-options").is_none());
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn logged_out_post_redirects_to_plain_login(pool: PgPool) {
    let app = TestApp::new(pool);
    let r = app
        .post_form("/account/username", &[("username", "x")])
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    // Coming back to a POST-only path after login would be a 405.
    let to = r.headers.get("location").unwrap().to_str().unwrap();
    assert!(to == "/login" || to == "/login?next=%2F", "{to}");
    // A GET still comes back to where it was.
    let r = app.get("/account").await;
    assert_eq!(r.headers.get("location").unwrap(), "/login?next=%2Faccount");
}
