mod common;

use common::TestApp;
use hbfm::api::{signature::sign, Params};
use sqlx::PgPool;

fn code_of_xml(body: &str) -> Option<u16> {
    let rest = body.split("<error code=\"").nth(1)?;
    rest.split('"').next()?.parse().ok()
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn unknown_method_is_error_3(pool: PgPool) {
    let app = TestApp::new(pool);
    let r = app.get("/2.0/?method=nope.nothing&api_key=k1").await;
    assert_eq!(code_of_xml(&r.body), Some(3), "{}", r.body);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn missing_api_key_is_error_10(pool: PgPool) {
    let app = TestApp::new(pool);
    let r = app.get("/2.0/?method=auth.getToken").await;
    assert_eq!(code_of_xml(&r.body), Some(10), "{}", r.body);
    let r = app.get("/2.0/?method=auth.getToken&api_key=").await;
    assert_eq!(code_of_xml(&r.body), Some(10), "{}", r.body);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn unknown_key_is_recorded(pool: PgPool) {
    let app = TestApp::new(pool.clone());
    app.get("/2.0/?method=nope&api_key=newkey").await;
    app.get("/2.0/?method=nope&api_key=newkey").await;
    let rows: Vec<(Option<String>,)> =
        sqlx::query_as("SELECT secret FROM applications WHERE api_key = 'newkey'")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].0.is_none());
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn blocked_key_is_error_26(pool: PgPool) {
    let app = TestApp::new(pool.clone());
    let (key, _) = hbfm::apps::register(&pool, "x").await.unwrap();
    assert!(hbfm::apps::block(&pool, &key).await.unwrap());
    assert!(!hbfm::apps::block(&pool, "no-such-key").await.unwrap());
    let r = app
        .get(&format!("/2.0/?method=auth.getToken&api_key={key}"))
        .await;
    assert_eq!(code_of_xml(&r.body), Some(26), "{}", r.body);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn registered_key_rejects_bad_signature(pool: PgPool) {
    let app = TestApp::new(pool.clone());
    let (key, secret) = hbfm::apps::register(&pool, "x").await.unwrap();
    assert_eq!(key.len(), 32);
    assert_eq!(secret.len(), 32);
    let r = app
        .post_form(
            "/2.0/",
            &[
                ("method", "track.love"),
                ("api_key", &key),
                ("api_sig", "bad"),
            ],
        )
        .await;
    assert_eq!(code_of_xml(&r.body), Some(13), "{}", r.body);

    // A correct signature passes the check (and fails later: unimplemented, 3).
    let q = format!("method=track.love&api_key={key}");
    let sig = sign(&Params::from_request(&q, None), &secret);
    let r = app.get(&format!("/2.0/?{q}&api_sig={sig}")).await;
    assert_eq!(code_of_xml(&r.body), Some(3), "{}", r.body);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn unregistered_key_needs_sig_present_but_unverified(pool: PgPool) {
    let app = TestApp::new(pool);
    let r = app.get("/2.0/?method=track.love&api_key=free").await;
    assert_eq!(code_of_xml(&r.body), Some(13), "{}", r.body);
    // Past the signature check; track.love is not implemented yet, so 3.
    let r = app
        .get("/2.0/?method=track.love&api_key=free&api_sig=anything")
        .await;
    assert_eq!(code_of_xml(&r.body), Some(3), "{}", r.body);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn get_and_post_both_work(pool: PgPool) {
    let app = TestApp::new(pool);
    let g = app.get("/2.0/?method=nope&api_key=k").await;
    let p = app
        .post_form("/2.0/", &[("method", "nope"), ("api_key", "k")])
        .await;
    assert_eq!(g.body, p.body);
    assert_eq!(code_of_xml(&g.body), Some(3));
    // The path without a trailing slash is served too.
    let g2 = app.get("/2.0?method=nope&api_key=k").await;
    assert_eq!(g.body, g2.body);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn method_is_case_insensitive(pool: PgPool) {
    let app = TestApp::new(pool);
    let r = app.get("/2.0/?method=TRACK.LOVE&api_key=k").await;
    assert_eq!(code_of_xml(&r.body), Some(13), "{}", r.body);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn xml_by_default(pool: PgPool) {
    let app = TestApp::new(pool);
    let r = app.get("/2.0/?method=nope&api_key=k").await;
    assert!(r.body.starts_with("<?xml"), "{}", r.body);
    assert!(r.body.contains("status=\"failed\""), "{}", r.body);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn json_errors_are_json(pool: PgPool) {
    let app = TestApp::new(pool);
    for uri in [
        "/2.0/?method=nope&api_key=k&format=json",
        "/2.0/?method=nope&format=json",
        "/2.0/?method=track.love&api_key=k&format=json",
    ] {
        let r = app.get(uri).await;
        let v: serde_json::Value = serde_json::from_str(&r.body).expect(&r.body);
        assert!(v["error"].is_number(), "{uri}: {}", r.body);
        assert!(v["message"].is_string(), "{uri}: {}", r.body);
    }
}
