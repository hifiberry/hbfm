//! Replays the request sequence audiocontrol's Last.fm client sends
//! (`make_api_request` in crates/audiocontrol-metadata/src/lastfm.rs) against
//! hbfm and reads every response the way audiocontrol does.

mod common;

use std::collections::BTreeMap;

use axum::http::{header, StatusCode};
use common::acr_types::{
    LastfmArtistInfoResponse, LastfmErrorResponse, LastfmTrackInfoResponse, SessionResponse,
    TokenResponse,
};
use common::TestApp;
use hbfm::login::ProviderUser;
use md5::{Digest, Md5};
use serde::de::DeserializeOwned;
use sqlx::PgPool;

const ORIGIN: (&str, &str) = ("origin", "http://localhost:8080");

struct Client<'a> {
    app: &'a TestApp,
    api_key: String,
    api_secret: String,
}

impl Client<'_> {
    /// Mirrors `make_api_request`: `api_key` and `format=json` are always
    /// added; when `sign` is set, `api_sig` is the MD5 of the sorted
    /// name+value pairs (without `format`) followed by the secret. POST form.
    /// Returns the raw body, as audiocontrol does once it has checked that it
    /// is not an error object.
    async fn request(&self, params: &[(&str, &str)], sign: bool) -> String {
        let mut map: BTreeMap<String, String> = params
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        map.insert("api_key".into(), self.api_key.clone());
        map.insert("format".into(), "json".into());
        if sign {
            let mut s = String::new();
            for (k, v) in &map {
                if k != "format" {
                    s.push_str(k);
                    s.push_str(v);
                }
            }
            s.push_str(&self.api_secret);
            let digest = Md5::digest(s.as_bytes());
            let sig: String = digest.iter().map(|b| format!("{b:02x}")).collect();
            map.insert("api_sig".into(), sig);
        }
        let form: Vec<(&str, &str)> = map.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let r = self.app.post_form("/2.0/", &form).await;
        assert_eq!(r.status, StatusCode::OK, "{params:?}: {}", r.body);
        // audiocontrol tries the error shape first, even on HTTP 200.
        assert!(
            serde_json::from_str::<LastfmErrorResponse>(&r.body).is_err(),
            "{params:?} returned an error body: {}",
            r.body
        );
        r.body
    }

    async fn request_as<T: DeserializeOwned>(&self, params: &[(&str, &str)], sign: bool) -> T {
        let body = self.request(params, sign).await;
        serde_json::from_str(&body).unwrap_or_else(|e| panic!("{params:?}: {e}, body: {body}"))
    }
}

fn cookie_pair(r: &common::TestResponse) -> String {
    let c = r.headers.get(header::SET_COOKIE).expect("no Set-Cookie");
    c.to_str().unwrap().split(';').next().unwrap().to_string()
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn audiocontrol_session_replay(pool: PgPool) {
    // A registered key, so signatures are verified.
    let (api_key, api_secret) = hbfm::apps::register(&pool, "audiocontrol").await.unwrap();
    let app = TestApp::new(pool);
    app.login.add(
        "alice",
        "pw",
        ProviderUser {
            id: 1,
            email: "alice@example.com".into(),
            name: Some("Alice".into()),
            slug: Some("alice".into()),
        },
    );
    let c = Client {
        app: &app,
        api_key: api_key.clone(),
        api_secret,
    };

    // 1. auth.getToken (unsigned)
    let TokenResponse { token } = c.request_as(&[("method", "auth.getToken")], false).await;
    assert!(!token.is_empty());

    // 2. The user approves the token on the web page.
    let login = app
        .post_form_with(
            "/login",
            &[ORIGIN],
            &[("login", "alice"), ("password", "pw"), ("next", "/")],
        )
        .await;
    assert_eq!(login.status, StatusCode::SEE_OTHER);
    let cookie = cookie_pair(&login);
    let page = app
        .get_with(
            &format!("/api/auth/?api_key={api_key}&token={token}"),
            &[("cookie", &cookie)],
        )
        .await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    let done = app
        .post_form_with(
            "/api/auth/approve",
            &[ORIGIN, ("cookie", &cookie)],
            &[("token", &token)],
        )
        .await;
    assert_eq!(done.status, StatusCode::OK, "{}", done.body);

    // 3. auth.getSession
    let SessionResponse { session } = c
        .request_as(&[("method", "auth.getSession"), ("token", &token)], true)
        .await;
    assert_eq!(session.name, "alice");
    assert!(!session.key.is_empty());
    let sk = session.key.as_str();

    let artist = "Sigur Rós";
    let track = "Hoppípolla";
    let ts = (hbfm::Clock::now(&*app.clock).timestamp() - 60).to_string();

    // 4. track.updateNowPlaying
    c.request(
        &[
            ("method", "track.updateNowPlaying"),
            ("sk", sk),
            ("artist", artist),
            ("track", track),
            ("album", "Takk..."),
            ("albumArtist", artist),
            ("trackNumber", "5"),
            ("duration", "268"),
        ],
        true,
    )
    .await;

    // 5. track.scrobble
    c.request(
        &[
            ("method", "track.scrobble"),
            ("sk", sk),
            ("artist", artist),
            ("track", track),
            ("timestamp", &ts),
            ("album", "Takk..."),
            ("albumArtist", artist),
            ("trackNumber", "5"),
            ("duration", "268"),
        ],
        true,
    )
    .await;

    // 6. track.love
    c.request(
        &[
            ("method", "track.love"),
            ("sk", sk),
            ("artist", artist),
            ("track", track),
        ],
        true,
    )
    .await;

    // 7. track.getInfo with sk and autocorrect=1 (signed, as audiocontrol does)
    let info: LastfmTrackInfoResponse = c
        .request_as(
            &[
                ("method", "track.getInfo"),
                ("artist", artist),
                ("track", track),
                ("sk", sk),
                ("autocorrect", "1"),
            ],
            true,
        )
        .await;
    assert_eq!(info.track.name, track);
    assert_eq!(info.track.artist.name, artist);
    assert!(info.track.userloved);
    assert_eq!(info.track.user_playcount.as_deref(), Some("1"));

    // 8. artist.getInfo with autocorrect=0 (unsigned)
    let ai: LastfmArtistInfoResponse = c
        .request_as(
            &[
                ("method", "artist.getInfo"),
                ("artist", artist),
                ("autocorrect", "0"),
            ],
            false,
        )
        .await;
    assert_eq!(ai.artist.name, artist);

    // 9. track.unlove
    c.request(
        &[
            ("method", "track.unlove"),
            ("sk", sk),
            ("artist", artist),
            ("track", track),
        ],
        true,
    )
    .await;
}
