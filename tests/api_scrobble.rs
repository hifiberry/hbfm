mod common;

use chrono::Duration;
use common::TestApp;
use hbfm::api::{auth, signature::sign, Params};
use hbfm::login::ProviderUser;
use hbfm::Clock;
use serde_json::Value;
use sqlx::PgPool;

fn urlenc(s: &str) -> String {
    form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

struct Ctx {
    app: TestApp,
    key: String,
    secret: String,
    sk: String,
    app_id: i64,
    user_id: i64,
}

async fn setup(pool: PgPool) -> Ctx {
    let (key, secret) = hbfm::apps::register(&pool, "test").await.unwrap();
    let app = TestApp::new(pool);
    let user = hbfm::users::find_or_create(
        &app.db,
        &ProviderUser {
            id: 1,
            email: "a@example.com".into(),
            name: None,
            slug: Some("alice".into()),
        },
        "alice",
    )
    .await
    .unwrap();
    let (app_id,): (i64,) = sqlx::query_as("SELECT id FROM applications WHERE api_key = $1")
        .bind(&key)
        .fetch_one(&app.db)
        .await
        .unwrap();
    let sk = auth::create_session(&app.db, user.id, app_id, app.clock.now())
        .await
        .unwrap();
    Ctx {
        app,
        key,
        secret,
        sk,
        app_id,
        user_id: user.id,
    }
}

impl Ctx {
    async fn raw(&self, extra: &[(&str, String)], fmt: &str, sk: Option<&str>) -> (u16, String) {
        let mut pairs: Vec<(String, String)> = vec![
            ("api_key".into(), self.key.clone()),
            ("method".into(), "track.scrobble".into()),
        ];
        if let Some(sk) = sk {
            pairs.push(("sk".into(), sk.into()));
        }
        pairs.extend(extra.iter().map(|(k, v)| (k.to_string(), v.clone())));
        let q = pairs
            .iter()
            .map(|(k, v)| format!("{k}={}", urlenc(v)))
            .collect::<Vec<_>>()
            .join("&");
        let sig = sign(&Params::from_request(&q, None), &self.secret);
        pairs.push(("api_sig".into(), sig));
        if fmt == "json" {
            pairs.push(("format".into(), "json".into()));
        }
        let form: Vec<(&str, &str)> = pairs
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let r = self.app.post_form("/2.0/", &form).await;
        (r.status.as_u16(), r.body)
    }

    async fn json(&self, extra: &[(&str, String)]) -> Value {
        let (_, body) = self.raw(extra, "json", Some(&self.sk)).await;
        serde_json::from_str(&body).unwrap_or_else(|_| panic!("not json: {body}"))
    }

    async fn count(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM scrobbles")
            .fetch_one(&self.app.db)
            .await
            .unwrap()
    }

    fn ts(&self, ago: Duration) -> String {
        (self.app.clock.now() - ago).timestamp().to_string()
    }
}

fn single(artist: &str, track: &str, ts: &str) -> Vec<(&'static str, String)> {
    vec![
        ("artist", artist.into()),
        ("track", track.into()),
        ("timestamp", ts.into()),
    ]
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
#[allow(clippy::type_complexity)]
async fn single_scrobble_stored_and_acknowledged(pool: PgPool) {
    let c = setup(pool).await;
    let mut p = single(" ABBA ", "Waterloo", &c.ts(Duration::minutes(5)));
    p.push(("album", "Waterloo".into()));
    p.push(("trackNumber", "1".into()));
    p.push(("duration", "164".into()));
    let v = c.json(&p).await;
    assert_eq!(v["scrobbles"]["@attr"]["accepted"], "1", "{v}");
    assert_eq!(v["scrobbles"]["@attr"]["ignored"], "0");
    let s = &v["scrobbles"]["scrobble"];
    assert_eq!(s["artist"]["#text"], "ABBA");
    assert_eq!(s["artist"]["corrected"], "0");
    assert_eq!(s["albumArtist"]["#text"], "");
    assert_eq!(s["ignoredMessage"]["code"], "0");
    let row: (
        String,
        String,
        Option<String>,
        Option<String>,
        Option<i32>,
        Option<i32>,
        bool,
        String,
        Option<i64>,
        i64,
    ) = sqlx::query_as(
        "SELECT artist, artist_norm, album, album_artist, track_number, duration_secs,
                    chosen_by_user, source, application_id, user_id FROM scrobbles",
    )
    .fetch_one(&c.app.db)
    .await
    .unwrap();
    assert_eq!(row.0, "ABBA");
    assert_eq!(row.1, "abba");
    assert_eq!(row.2.as_deref(), Some("Waterloo"));
    assert_eq!(row.3, None);
    assert_eq!((row.4, row.5), (Some(1), Some(164)));
    assert!(row.6);
    assert_eq!(row.7, "api");
    assert_eq!(row.8, Some(c.app_id));
    assert_eq!(row.9, c.user_id);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn optional_fields_parse_leniently(pool: PgPool) {
    let c = setup(pool).await;
    let mut p = single("A", "T", &c.ts(Duration::minutes(5)));
    p.push(("trackNumber", "x".into()));
    p.push(("duration", "".into()));
    p.push(("chosenByUser", "0".into()));
    let v = c.json(&p).await;
    assert_eq!(v["scrobbles"]["@attr"]["accepted"], "1", "{v}");
    let row: (Option<i32>, Option<i32>, bool) =
        sqlx::query_as("SELECT track_number, duration_secs, chosen_by_user FROM scrobbles")
            .fetch_one(&c.app.db)
            .await
            .unwrap();
    assert_eq!(row, (None, None, false));
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn duplicate_scrobble_is_accepted_once(pool: PgPool) {
    let c = setup(pool).await;
    let p = single("ABBA", "Waterloo", &c.ts(Duration::minutes(5)));
    for _ in 0..2 {
        let v = c.json(&p).await;
        assert_eq!(v["scrobbles"]["@attr"]["accepted"], "1", "{v}");
    }
    assert_eq!(c.count().await, 1);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn case_variant_is_duplicate(pool: PgPool) {
    let c = setup(pool).await;
    let ts = c.ts(Duration::minutes(5));
    c.json(&single("ABBA", "Waterloo", &ts)).await;
    let v = c.json(&single("abba", "WATERLOO", &ts)).await;
    assert_eq!(v["scrobbles"]["@attr"]["accepted"], "1");
    assert_eq!(c.count().await, 1);
}

fn batch(entries: &[(&str, &str, String)]) -> Vec<(&'static str, String)> {
    batch_at(
        &entries
            .iter()
            .enumerate()
            .map(|(i, e)| (i, e.clone()))
            .collect::<Vec<_>>(),
    )
}

fn batch_at(entries: &[(usize, (&str, &str, String))]) -> Vec<(&'static str, String)> {
    let mut out: Vec<(&'static str, String)> = vec![];
    for (i, (a, t, ts)) in entries {
        // Leak: names must be &'static for the helper's type; test-only.
        out.push((
            Box::leak(format!("artist[{i}]").into_boxed_str()),
            a.to_string(),
        ));
        out.push((
            Box::leak(format!("track[{i}]").into_boxed_str()),
            t.to_string(),
        ));
        out.push((
            Box::leak(format!("timestamp[{i}]").into_boxed_str()),
            ts.clone(),
        ));
    }
    out
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn batch_mixed_counts_and_codes(pool: PgPool) {
    let c = setup(pool).await;
    let p = batch(&[
        ("A", "ok", c.ts(Duration::minutes(5))),
        ("A", "old", c.ts(Duration::days(15))),
        ("A", "", c.ts(Duration::minutes(6))),
    ]);
    let v = c.json(&p).await;
    assert_eq!(v["scrobbles"]["@attr"]["accepted"], "1", "{v}");
    assert_eq!(v["scrobbles"]["@attr"]["ignored"], "2");
    let codes: Vec<&str> = v["scrobbles"]["scrobble"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["ignoredMessage"]["code"].as_str().unwrap())
        .collect();
    assert_eq!(codes, ["0", "3", "2"]);
    let msgs: Vec<&str> = v["scrobbles"]["scrobble"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["ignoredMessage"]["#text"].as_str().unwrap())
        .collect();
    assert_eq!(msgs, ["", "Timestamp too old", "Track name failed filter"]);
    assert_eq!(c.count().await, 1);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn future_and_empty_artist_codes(pool: PgPool) {
    let c = setup(pool).await;
    let p = batch(&[
        (
            "A",
            "future",
            (c.app.clock.now() + Duration::minutes(11))
                .timestamp()
                .to_string(),
        ),
        (
            "A",
            "edge",
            (c.app.clock.now() + Duration::minutes(10))
                .timestamp()
                .to_string(),
        ),
        ("  ", "t", c.ts(Duration::minutes(1))),
        ("A", "edge-old", c.ts(Duration::days(14))),
    ]);
    let v = c.json(&p).await;
    let codes: Vec<&str> = v["scrobbles"]["scrobble"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["ignoredMessage"]["code"].as_str().unwrap())
        .collect();
    assert_eq!(codes, ["4", "0", "1", "0"], "{v}");
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn batch_over_50_is_error_6(pool: PgPool) {
    let c = setup(pool).await;
    let ts = c.ts(Duration::minutes(5));
    let entries: Vec<_> = (0..51)
        .map(|i| ("A", "t", (ts.parse::<i64>().unwrap() - i).to_string()))
        .collect();
    let v = c.json(&batch(&entries)).await;
    assert_eq!(v["error"], 6, "{v}");
    assert_eq!(c.count().await, 0);
    let entries: Vec<_> = (0..50)
        .map(|i| ("A", "t", (ts.parse::<i64>().unwrap() - i).to_string()))
        .collect();
    let v = c.json(&batch(&entries)).await;
    assert_eq!(v["scrobbles"]["@attr"]["accepted"], "50", "{v}");
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn batch_index_gap_is_error_6(pool: PgPool) {
    let c = setup(pool).await;
    let ts = c.ts(Duration::minutes(5));
    let v = c
        .json(&batch_at(&[
            (0, ("A", "t", ts.clone())),
            (2, ("A", "u", ts.clone())),
        ]))
        .await;
    assert_eq!(v["error"], 6, "{v}");
    assert_eq!(c.count().await, 0);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn mixing_forms_and_bad_timestamps_are_error_6(pool: PgPool) {
    let c = setup(pool).await;
    let ts = c.ts(Duration::minutes(5));
    let mut p = single("A", "t", &ts);
    p.extend(batch(&[("A", "u", ts.clone())]));
    assert_eq!(c.json(&p).await["error"], 6);
    // No entries at all.
    assert_eq!(c.json(&[]).await["error"], 6);
    // Missing and non-integer timestamps reject the whole request.
    let mut p = batch(&[("A", "ok", ts.clone())]);
    p.push(("artist[1]", "A".into()));
    p.push(("track[1]", "bad".into()));
    assert_eq!(c.json(&p).await["error"], 6);
    let p = single("A", "t", "yesterday");
    assert_eq!(c.json(&p).await["error"], 6);
    assert_eq!(c.count().await, 0);
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn no_session_is_9(pool: PgPool) {
    let c = setup(pool).await;
    let p = single("A", "t", &c.ts(Duration::minutes(5)));
    let (_, body) = c.raw(&p, "json", None).await;
    assert!(body.contains("\"error\":9"), "{body}");
    let (status, body) = c.raw(&p, "json", Some("nope")).await;
    assert_eq!(status, 403);
    assert!(body.contains("\"error\":9"), "{body}");
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn xml_scrobble_shape(pool: PgPool) {
    let c = setup(pool).await;
    let p = single("A\u{1}<B>", "t", &c.ts(Duration::minutes(5)));
    let (status, body) = c.raw(&p, "xml", Some(&c.sk)).await;
    assert_eq!(status, 200);
    assert!(
        body.contains(r#"<scrobbles accepted="1" ignored="0">"#),
        "{body}"
    );
    assert!(
        body.contains(r#"<artist corrected="0">A&lt;B&gt;</artist>"#),
        "{body}"
    );
    assert!(
        body.contains(r#"<ignoredMessage code="0"></ignoredMessage>"#),
        "{body}"
    );
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn nul_in_text_is_stripped_not_fatal(pool: PgPool) {
    let c = setup(pool).await;
    let ts = c.ts(Duration::minutes(5));
    let mut p = batch(&[
        ("A\u{0}B", "t\u{0}", ts.clone()),
        ("C", "valid", (ts.parse::<i64>().unwrap() - 1).to_string()),
        (
            "\u{0}\u{0}",
            "x",
            (ts.parse::<i64>().unwrap() - 2).to_string(),
        ),
    ]);
    p.push(("album[0]", "Al\u{0}bum".into()));
    let v = c.json(&p).await;
    assert_eq!(v["scrobbles"]["@attr"]["accepted"], "2", "{v}");
    assert_eq!(v["scrobbles"]["@attr"]["ignored"], "1");
    assert_eq!(v["scrobbles"]["scrobble"][2]["ignoredMessage"]["code"], "1");
    let rows: Vec<(String, String, Option<String>)> =
        sqlx::query_as("SELECT artist, track, album FROM scrobbles ORDER BY played_at DESC")
            .fetch_all(&c.app.db)
            .await
            .unwrap();
    assert_eq!(rows[0], ("AB".into(), "t".into(), Some("Album".into())));
    assert_eq!(rows.len(), 2);
}
