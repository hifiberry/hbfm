mod common;

use common::acr_types::{LastfmArtistInfoResponse, LastfmTrackInfoResponse};
use common::TestApp;
use hbfm::api::auth;
use hbfm::login::ProviderUser;
use hbfm::scrobbles::{love, store, NewScrobble, Source};
use hbfm::Clock;
use serde_json::Value;
use sqlx::PgPool;

struct Ctx {
    app: TestApp,
    key: String,
    sk: String,
    alice: i64,
    bob: i64,
}

fn scrobble(artist: &str, track: &str, at: i64) -> NewScrobble {
    NewScrobble {
        played_at: chrono::DateTime::from_timestamp(at, 0).unwrap(),
        artist: artist.into(),
        track: track.into(),
        album: None,
        album_artist: None,
        track_number: None,
        duration_secs: None,
        mbid: None,
        chosen_by_user: true,
    }
}

async fn setup(pool: PgPool) -> Ctx {
    let (key, _secret) = hbfm::apps::register(&pool, "test").await.unwrap();
    let app = TestApp::new(pool);
    let mut ids = vec![];
    for (n, name) in [(1, "alice"), (2, "bob")] {
        let u = hbfm::users::find_or_create(
            &app.db,
            &ProviderUser {
                id: n,
                email: format!("{name}@example.com"),
                name: None,
                slug: Some(name.into()),
            },
            name,
        )
        .await
        .unwrap();
        ids.push(u.id);
    }
    let (app_id,): (i64,) = sqlx::query_as("SELECT id FROM applications WHERE api_key = $1")
        .bind(&key)
        .fetch_one(&app.db)
        .await
        .unwrap();
    let sk = auth::create_session(&app.db, ids[0], app_id, app.clock.now())
        .await
        .unwrap();
    Ctx {
        app,
        key,
        sk,
        alice: ids[0],
        bob: ids[1],
    }
}

impl Ctx {
    async fn scrobble(&self, user: i64, artist: &str, track: &str, at: i64) {
        store(
            &self.app.db,
            user,
            None,
            Source::Import,
            &scrobble(artist, track, at),
        )
        .await
        .unwrap();
    }

    /// Unsigned GET, as the getInfo methods are not signed.
    async fn get(&self, extra: &[(&str, &str)]) -> (u16, String) {
        let mut q = format!("api_key={}&format=json", self.key);
        for (k, v) in extra {
            let enc: String = form_urlencoded::byte_serialize(v.as_bytes()).collect();
            q.push_str(&format!("&{k}={enc}"));
        }
        let r = self.app.get(&format!("/2.0/?{q}")).await;
        (r.status.as_u16(), r.body)
    }

    async fn json(&self, extra: &[(&str, &str)]) -> Value {
        let (_, body) = self.get(extra).await;
        serde_json::from_str(&body).unwrap_or_else(|_| panic!("not json: {body}"))
    }
}

async fn seeded(pool: PgPool) -> Ctx {
    let c = setup(pool).await;
    for t in [1000, 2000, 3000] {
        c.scrobble(c.alice, "ABBA", "Waterloo", t).await;
    }
    c.scrobble(c.bob, "abba", "WATERLOO", 4000).await;
    c.scrobble(c.bob, "ABBA", "Fernando", 5000).await;
    love(&c.app.db, c.alice, "ABBA", "Waterloo", c.app.clock.now())
        .await
        .unwrap();
    c
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn track_info_with_session(pool: PgPool) {
    let c = seeded(pool).await;
    let v = c
        .json(&[
            ("method", "track.getInfo"),
            ("artist", "abba"),
            ("track", "waterloo"),
            ("sk", &c.sk),
        ])
        .await;
    let t = &v["track"];
    assert_eq!(t["listeners"], "2", "{v}");
    assert_eq!(t["playcount"], "4");
    assert_eq!(t["userplaycount"], "3");
    assert_eq!(t["userloved"], "1");
    // Names as most recently scrobbled (bob's, at 4000), not normalised.
    assert_eq!(t["name"], "WATERLOO");
    assert_eq!(t["artist"]["name"], "abba");
    assert_eq!(t["url"], "http://localhost:8080/music/abba/_/WATERLOO");
    assert!(t.get("album").is_none() && t.get("wiki").is_none());

    // A username naming the session's own user is honoured.
    let v = c
        .json(&[
            ("method", "track.getInfo"),
            ("artist", "ABBA"),
            ("track", "Waterloo"),
            ("sk", &c.sk),
            ("username", "alice"),
        ])
        .await;
    assert_eq!(v["track"]["userplaycount"], "3", "{v}");
    assert_eq!(v["track"]["userloved"], "1");

    // Another user's figures are not given out: by username alone, or
    // naming someone other than the session's user, they are omitted.
    for extra in [
        vec![("username", "bob")],
        vec![("user", "bob")],
        vec![("sk", c.sk.as_str()), ("username", "bob")],
    ] {
        let mut q = vec![
            ("method", "track.getInfo"),
            ("artist", "ABBA"),
            ("track", "Waterloo"),
        ];
        q.extend(extra);
        let v = c.json(&q).await;
        assert_eq!(v["track"]["playcount"], "4", "{v}");
        assert!(v["track"].get("userplaycount").is_none(), "{v}");
        assert!(v["track"].get("userloved").is_none(), "{v}");
    }

    // No user: user-specific fields are omitted.
    let v = c
        .json(&[
            ("method", "track.getInfo"),
            ("artist", "ABBA"),
            ("track", "Waterloo"),
        ])
        .await;
    assert!(v["track"].get("userplaycount").is_none(), "{v}");
    assert!(v["track"].get("userloved").is_none());
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn track_info_parses_like_audiocontrol(pool: PgPool) {
    let c = seeded(pool).await;
    for extra in [
        vec![],
        vec![("sk", c.sk.as_str())],
        vec![("username", "alice")],
    ] {
        let mut q = vec![
            ("method", "track.getInfo"),
            ("artist", "ABBA"),
            ("track", "Waterloo"),
        ];
        q.extend(extra);
        let (_, body) = c.get(&q).await;
        let r: LastfmTrackInfoResponse =
            serde_json::from_str(&body).unwrap_or_else(|e| panic!("{e}: {body}"));
        assert_eq!(r.track.playcount, "4");
        assert_eq!(r.track.artist.name, "abba");
    }
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn artist_info_parses_like_audiocontrol(pool: PgPool) {
    let c = seeded(pool).await;
    let (_, body) = c
        .get(&[
            ("method", "artist.getInfo"),
            ("artist", "Abba"),
            ("sk", &c.sk),
        ])
        .await;
    let r: LastfmArtistInfoResponse =
        serde_json::from_str(&body).unwrap_or_else(|e| panic!("{e}: {body}"));
    assert_eq!(r.artist.name, "ABBA");
    assert_eq!(r.artist.streamable, "0");
    let stats = r.artist.stats.expect("stats");
    assert_eq!(stats["listeners"], "2");
    assert_eq!(stats["playcount"], "5");
    assert_eq!(stats["userplaycount"], "3");
    assert!(r.artist.similar.is_some_and(|s| s.artists.is_empty()));
    assert!(r.artist.tags.is_some_and(|t| t.tags.is_empty()));
    assert!(r.artist.bio.is_none() && r.artist.image.is_empty());

    let v = c
        .json(&[("method", "artist.getInfo"), ("artist", "Abba")])
        .await;
    assert_eq!(v["artist"]["url"], "http://localhost:8080/music/ABBA");
    assert!(v["artist"]["stats"].get("userplaycount").is_none(), "{v}");
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn unknown_track_is_6(pool: PgPool) {
    let c = seeded(pool).await;
    let v = c
        .json(&[
            ("method", "track.getInfo"),
            ("artist", "ABBA"),
            ("track", "Nope"),
        ])
        .await;
    assert_eq!(
        (v["error"].as_i64(), v["message"].as_str()),
        (Some(6), Some("Track not found"))
    );
    let v = c
        .json(&[("method", "artist.getInfo"), ("artist", "Nobody")])
        .await;
    assert_eq!(
        (v["error"].as_i64(), v["message"].as_str()),
        (Some(6), Some("Artist not found"))
    );
    // Missing or empty parameters are 6 too.
    for q in [
        vec![("method", "track.getInfo"), ("artist", "ABBA")],
        vec![("method", "track.getInfo"), ("artist", " "), ("track", "x")],
        vec![("method", "artist.getInfo")],
    ] {
        assert_eq!(c.json(&q).await["error"], 6);
    }
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn unknown_username_is_not_an_error(pool: PgPool) {
    let c = seeded(pool).await;
    let v = c
        .json(&[
            ("method", "track.getInfo"),
            ("artist", "ABBA"),
            ("track", "Waterloo"),
            ("username", "nobody"),
        ])
        .await;
    assert_eq!(v["track"]["playcount"], "4", "{v}");
    assert!(v["track"].get("userplaycount").is_none(), "{v}");
    let v = c
        .json(&[
            ("method", "artist.getInfo"),
            ("artist", "ABBA"),
            ("user", "nobody"),
        ])
        .await;
    assert_eq!(v["artist"]["stats"]["playcount"], "5", "{v}");
    assert!(v["artist"]["stats"].get("userplaycount").is_none(), "{v}");
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn invalid_sk_is_9_and_username_must_match_sk(pool: PgPool) {
    let c = seeded(pool).await;
    let v = c
        .json(&[
            ("method", "artist.getInfo"),
            ("artist", "ABBA"),
            ("sk", "bogus"),
            ("username", "bob"),
        ])
        .await;
    assert_eq!(v["error"], 9);
    let v = c
        .json(&[
            ("method", "artist.getInfo"),
            ("artist", "ABBA"),
            ("sk", &c.sk),
            ("username", "bob"),
        ])
        .await;
    assert_eq!(v["artist"]["stats"]["playcount"], "5", "{v}");
    assert!(v["artist"]["stats"].get("userplaycount").is_none(), "{v}");
    let v = c
        .json(&[
            ("method", "artist.getInfo"),
            ("artist", "ABBA"),
            ("sk", &c.sk),
            ("user", "ALICE"),
        ])
        .await;
    assert_eq!(v["artist"]["stats"]["userplaycount"], "3", "{v}");
    let _ = c.bob;
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn loved_but_never_scrobbled_track_is_known_to_its_lover(pool: PgPool) {
    let c = seeded(pool).await;
    love(
        &c.app.db,
        c.alice,
        "Queen",
        "Bohemian Rhapsody",
        c.app.clock.now(),
    )
    .await
    .unwrap();
    let (_, body) = c
        .get(&[
            ("method", "track.getInfo"),
            ("artist", "queen"),
            ("track", "bohemian rhapsody"),
            ("sk", &c.sk),
        ])
        .await;
    let r: LastfmTrackInfoResponse =
        serde_json::from_str(&body).unwrap_or_else(|e| panic!("{e}: {body}"));
    assert!(r.track.userloved, "{body}");
    assert_eq!(r.track.user_playcount.as_deref(), Some("0"));
    assert_eq!(r.track.playcount, "0");
    // Display names come from the love.
    assert_eq!(r.track.name, "Bohemian Rhapsody");
    assert_eq!(r.track.artist.name, "Queen");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["track"]["listeners"], "0", "{v}");

    // Nobody else learns of it: without a session, or as another user, it
    // is still unknown.
    let v = c
        .json(&[
            ("method", "track.getInfo"),
            ("artist", "Queen"),
            ("track", "Bohemian Rhapsody"),
        ])
        .await;
    assert_eq!(v["error"], 6, "{v}");
    let v = c
        .json(&[
            ("method", "track.getInfo"),
            ("artist", "Queen"),
            ("track", "Bohemian Rhapsody"),
            ("username", "alice"),
        ])
        .await;
    assert_eq!(v["error"], 6, "{v}");
}
