mod common;

use chrono::Duration;
use common::TestApp;
use hbfm::api::{auth, signature::sign, Params};
use hbfm::login::ProviderUser;
use hbfm::scrobbles::{is_loved, love, unlove};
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
        user_id: user.id,
    }
}

impl Ctx {
    async fn call(&self, method: &str, extra: &[(&str, &str)], fmt: &str) -> (u16, String) {
        let mut pairs: Vec<(String, String)> = vec![
            ("api_key".into(), self.key.clone()),
            ("method".into(), method.into()),
            ("sk".into(), self.sk.clone()),
        ];
        pairs.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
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

    async fn json(&self, method: &str, extra: &[(&str, &str)]) -> Value {
        let (_, body) = self.call(method, extra, "json").await;
        serde_json::from_str(&body).unwrap_or_else(|_| panic!("not json: {body}"))
    }

    async fn playing(&self) -> Option<hbfm::nowplaying::NowPlayingEntry> {
        self.app
            .now_playing
            .get(self.user_id, self.app.clock.now())
            .await
    }
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn now_playing_set_and_expires(pool: PgPool) {
    let c = setup(pool).await;
    let v = c
        .json(
            "track.updateNowPlaying",
            &[
                ("artist", " ABBA "),
                ("track", "Waterloo"),
                ("album", "Waterloo"),
                ("duration", "180"),
            ],
        )
        .await;
    assert_eq!(v["nowplaying"]["artist"]["#text"], "ABBA", "{v}");
    assert_eq!(v["nowplaying"]["track"]["#text"], "Waterloo");
    assert_eq!(v["nowplaying"]["album"]["#text"], "Waterloo");
    assert_eq!(v["nowplaying"]["ignoredMessage"]["code"], "0");
    let e = c.playing().await.expect("set");
    assert_eq!((e.artist.as_str(), e.track.as_str()), ("ABBA", "Waterloo"));
    assert_eq!(e.album.as_deref(), Some("Waterloo"));
    c.app.clock.advance(Duration::seconds(179));
    assert!(c.playing().await.is_some());
    c.app.clock.advance(Duration::seconds(2));
    assert!(c.playing().await.is_none());
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn now_playing_without_duration_lasts_ten_minutes(pool: PgPool) {
    let c = setup(pool).await;
    c.json(
        "track.updateNowPlaying",
        &[("artist", "A"), ("track", "T"), ("duration", "abc")],
    )
    .await;
    c.app.clock.advance(Duration::minutes(9));
    assert!(c.playing().await.is_some());
    c.app.clock.advance(Duration::minutes(2));
    assert!(c.playing().await.is_none());
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn now_playing_requires_artist_and_track(pool: PgPool) {
    let c = setup(pool).await;
    let v = c
        .json("track.updateNowPlaying", &[("artist", " "), ("track", "T")])
        .await;
    assert_eq!(v["error"], 6, "{v}");
    let v = c.json("track.updateNowPlaying", &[("artist", "A")]).await;
    assert_eq!(v["error"], 6, "{v}");
    assert!(c.playing().await.is_none());
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn scrobble_clears_matching_now_playing(pool: PgPool) {
    let c = setup(pool).await;
    let ts = (c.app.clock.now() - Duration::minutes(1))
        .timestamp()
        .to_string();
    c.json(
        "track.updateNowPlaying",
        &[("artist", "ABBA"), ("track", "Waterloo")],
    )
    .await;
    // A different track does not clear it.
    c.json(
        "track.scrobble",
        &[("artist", "ABBA"), ("track", "Other"), ("timestamp", &ts)],
    )
    .await;
    assert!(c.playing().await.is_some());
    // A match (normalised) does.
    c.json(
        "track.scrobble",
        &[
            ("artist", "abba"),
            ("track", " WATERLOO "),
            ("timestamp", &ts),
        ],
    )
    .await;
    assert!(c.playing().await.is_none());
    // A duplicate-accepted scrobble clears it too.
    c.json(
        "track.updateNowPlaying",
        &[("artist", "ABBA"), ("track", "Waterloo")],
    )
    .await;
    c.json(
        "track.scrobble",
        &[
            ("artist", "ABBA"),
            ("track", "Waterloo"),
            ("timestamp", &ts),
        ],
    )
    .await;
    assert!(c.playing().await.is_none());
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn love_unlove_round_trip(pool: PgPool) {
    let c = setup(pool).await;
    let now = c.app.clock.now();
    love(&c.app.db, c.user_id, "Sigur Rós", "Hoppípolla", now)
        .await
        .unwrap();
    assert!(is_loved(&c.app.db, c.user_id, "Sigur Rós", "Hoppípolla")
        .await
        .unwrap());
    unlove(&c.app.db, c.user_id, "sigur rós", "hoppípolla")
        .await
        .unwrap();
    assert!(!is_loved(&c.app.db, c.user_id, "Sigur Rós", "Hoppípolla")
        .await
        .unwrap());
    // Unloving a track that is not loved is fine.
    unlove(&c.app.db, c.user_id, "Nobody", "Nothing")
        .await
        .unwrap();
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn love_twice_is_ok(pool: PgPool) {
    let c = setup(pool).await;
    let now = c.app.clock.now();
    love(&c.app.db, c.user_id, "ABBA", "Waterloo", now)
        .await
        .unwrap();
    love(
        &c.app.db,
        c.user_id,
        " abba",
        "waterloo",
        now + Duration::hours(1),
    )
    .await
    .unwrap();
    let rows: Vec<(String, String, chrono::DateTime<chrono::Utc>)> =
        sqlx::query_as("SELECT artist, track, loved_at FROM loves")
            .fetch_all(&c.app.db)
            .await
            .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].2, now + Duration::hours(1));
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn love_response_is_empty_object(pool: PgPool) {
    let c = setup(pool).await;
    let (status, body) = c
        .call(
            "track.love",
            &[("artist", " Sigur Rós "), ("track", "Hoppípolla")],
            "json",
        )
        .await;
    assert_eq!((status, body.as_str()), (200, "{}"));
    let (artist,): (String,) = sqlx::query_as("SELECT artist FROM loves")
        .fetch_one(&c.app.db)
        .await
        .unwrap();
    assert_eq!(artist, "Sigur Rós");
    let (status, body) = c
        .call(
            "track.unlove",
            &[("artist", "sigur rós"), ("track", "hoppípolla")],
            "json",
        )
        .await;
    assert_eq!((status, body.as_str()), (200, "{}"));
    assert!(!is_loved(&c.app.db, c.user_id, "Sigur Rós", "Hoppípolla")
        .await
        .unwrap());
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn love_xml_and_validation(pool: PgPool) {
    let c = setup(pool).await;
    let (status, body) = c
        .call("track.love", &[("artist", "A"), ("track", "T")], "xml")
        .await;
    assert_eq!(status, 200);
    assert_eq!(
        body,
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<lfm status=\"ok\"></lfm>"
    );
    for m in ["track.love", "track.unlove"] {
        let v = c.json(m, &[("artist", ""), ("track", "T")]).await;
        assert_eq!(v["error"], 6, "{m}: {v}");
        let v = c.json(m, &[("artist", "A")]).await;
        assert_eq!(v["error"], 6, "{m}: {v}");
    }
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn now_playing_huge_duration_falls_back_to_default(pool: PgPool) {
    let c = setup(pool).await;
    for d in ["9000000000000", "86401"] {
        let v = c
            .json(
                "track.updateNowPlaying",
                &[("artist", "A"), ("track", "T"), ("duration", d)],
            )
            .await;
        assert_eq!(v["nowplaying"]["ignoredMessage"]["code"], "0", "{v}");
        c.app.clock.advance(Duration::minutes(9));
        assert!(c.playing().await.is_some(), "{d}");
        c.app.clock.advance(Duration::minutes(2));
        assert!(c.playing().await.is_none(), "{d}");
    }
}
