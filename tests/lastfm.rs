use hbfm::lastfm::{HttpLastfm, LastfmError, LastfmSource};
use serde_json::json;
use wiremock::matchers::{method, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn client(server: &MockServer) -> HttpLastfm {
    HttpLastfm::new("KEY".into(), Some(server.uri()))
}

async fn serve(server: &MockServer, template: ResponseTemplate) {
    Mock::given(method("GET"))
        .respond_with(template)
        .mount(server)
        .await;
}

fn recent_body(tracks: serde_json::Value, total_pages: &str) -> serde_json::Value {
    json!({"recenttracks": {"track": tracks,
        "@attr": {"user":"u","totalPages":total_pages,"page":"1","perPage":"200","total":"3"}}})
}

#[tokio::test]
async fn parses_nowplaying_missing_album_unicode() {
    let server = MockServer::start().await;
    let tracks = json!([
        {"artist":{"mbid":"","#text":"Now"},"name":"Playing","album":{"mbid":"","#text":"x"},
         "@attr":{"nowplaying":"true"}},
        {"artist":{"mbid":"","#text":"Artist"},"name":"Song","album":{"mbid":"","#text":""},
         "mbid":"","date":{"uts":"1108315320","#text":"13 Feb 2005, 17:22"}},
        {"artist":{"mbid":"","#text":"Sigur Rós"},"name":"Hoppípolla","album":{"mbid":"","#text":"Takk"},
         "mbid":"abc","date":{"uts":1108315400,"#text":"x"}},
        {"artist":{"mbid":"","#text":"  "},"name":"Blank","date":{"uts":"1108315500"}}
    ]);
    serve(
        &server,
        ResponseTemplate::new(200).set_body_json(recent_body(tracks, "761")),
    )
    .await;
    let page = client(&server).await.recent("u", 1, 1).await.unwrap();
    assert_eq!(page.total_pages, 761);
    assert_eq!(page.plays.len(), 2);
    assert_eq!(page.plays[0].album, None);
    assert_eq!(page.plays[0].mbid, None);
    assert_eq!(page.plays[1].artist, "Sigur Rós");
    assert_eq!(page.plays[1].track, "Hoppípolla");
    assert_eq!(page.plays[1].album.as_deref(), Some("Takk"));
    assert_eq!(page.plays[1].mbid.as_deref(), Some("abc"));
    assert_eq!(page.plays[1].played_at.timestamp(), 1108315400);
}

#[tokio::test]
async fn single_object_track_is_accepted() {
    let server = MockServer::start().await;
    let one = json!({"artist":{"#text":"A"},"name":"T","date":{"uts":"100"}});
    serve(
        &server,
        ResponseTemplate::new(200).set_body_json(recent_body(one, "1")),
    )
    .await;
    let page = client(&server).await.recent("u", 1, 1).await.unwrap();
    assert_eq!(page.plays.len(), 1);
}

#[tokio::test]
async fn sends_pinned_to_and_limit_200() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("method", "user.getrecenttracks"))
        .and(query_param("user", "some user"))
        .and(query_param("limit", "200"))
        .and(query_param("page", "7"))
        .and(query_param("to", "1700000000"))
        .and(query_param("format", "json"))
        .and(query_param("api_key", "KEY"))
        .respond_with(ResponseTemplate::new(200).set_body_json(recent_body(json!([]), "7")))
        .expect(1)
        .mount(&server)
        .await;
    client(&server)
        .await
        .recent("some user", 7, 1_700_000_000)
        .await
        .unwrap();
}

async fn error_of(template: ResponseTemplate) -> LastfmError {
    let server = MockServer::start().await;
    serve(&server, template).await;
    client(&server).await.recent("u", 1, 1).await.unwrap_err()
}

#[tokio::test]
async fn maps_error_17_to_private() {
    let t = ResponseTemplate::new(200)
        .set_body_json(json!({"error":17,"message":"Login: User required to be logged in"}));
    assert_eq!(error_of(t).await, LastfmError::Private);
}

#[tokio::test]
async fn maps_user_not_found() {
    let t = ResponseTemplate::new(404).set_body_json(json!({"error":6,"message":"User not found"}));
    assert_eq!(error_of(t).await, LastfmError::NotFound);
    let t =
        ResponseTemplate::new(200).set_body_json(json!({"error":6,"message":"Invalid parameters"}));
    assert!(matches!(error_of(t).await, LastfmError::Other(6, _)));
}

#[tokio::test]
async fn maps_29_and_http_429_to_rate_limited() {
    let t = ResponseTemplate::new(200)
        .set_body_json(json!({"error":29,"message":"Rate limit exceeded"}));
    assert_eq!(error_of(t).await, LastfmError::RateLimited);
    assert_eq!(
        error_of(ResponseTemplate::new(429)).await,
        LastfmError::RateLimited
    );
}

#[tokio::test]
async fn maps_5xx_to_temporary() {
    assert!(matches!(
        error_of(ResponseTemplate::new(503)).await,
        LastfmError::Temporary(_)
    ));
    let t =
        ResponseTemplate::new(200).set_body_json(json!({"error":8,"message":"Operation failed"}));
    assert!(matches!(error_of(t).await, LastfmError::Temporary(_)));
    let t = ResponseTemplate::new(200).set_body_string("<html>oops</html>");
    assert!(matches!(error_of(t).await, LastfmError::Temporary(_)));
}

#[tokio::test]
async fn empty_page_past_end_is_ok() {
    let server = MockServer::start().await;
    let body = json!({"recenttracks": {"track": [],
        "@attr": {"user":"u","totalPages":"761","page":"900","perPage":"200","total":"152144"}}});
    serve(&server, ResponseTemplate::new(200).set_body_json(body)).await;
    let page = client(&server).await.recent("u", 900, 1).await.unwrap();
    assert!(page.plays.is_empty());
    assert_eq!(page.total_pages, 761);
}

#[tokio::test]
async fn loved_tracks_parse() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("method", "user.getlovedtracks"))
        .and(query_param("limit", "200"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"lovedtracks":{
            "track":[
              {"name":" Hoppípolla ","artist":{"name":"Sigur Rós","mbid":"","url":"u"},"date":{"uts":"1500000000"}},
              {"name":"","artist":{"name":"X"},"date":{"uts":"1500000001"}}],
            "@attr":{"user":"u","totalPages":"2","page":"1","perPage":"200","total":"300"}}})))
        .mount(&server)
        .await;
    let page = client(&server).await.loved("u", 1).await.unwrap();
    assert_eq!(page.total_pages, 2);
    assert_eq!(page.loved.len(), 1);
    assert_eq!(page.loved[0].0, "Sigur Rós");
    assert_eq!(page.loved[0].1, "Hoppípolla");
    assert_eq!(page.loved[0].2.timestamp(), 1_500_000_000);
}

#[test]
fn debug_redacts_key() {
    let c = HttpLastfm::new("SECRETKEY".into(), None);
    assert!(!format!("{c:?}").contains("SECRETKEY"));
}

#[test]
fn source_is_object_safe() {
    let _: std::sync::Arc<dyn LastfmSource> =
        std::sync::Arc::new(HttpLastfm::new("k".into(), None));
}

#[tokio::test]
async fn nul_characters_are_stripped() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("method", "user.getrecenttracks"))
        .respond_with(ResponseTemplate::new(200).set_body_json(recent_body(
            json!([
                {"artist":{"#text":"Ar\u{0}tist"},"name":" Song\u{0} ",
                 "album":{"#text":"\u{0}Album"},"mbid":"m\u{0}b","date":{"uts":"1108315320"}},
                {"artist":{"#text":"\u{0}"},"name":"Only NUL artist","date":{"uts":"1108315321"}},
                {"artist":{"#text":"A"},"name":" \u{0} ","date":{"uts":"1108315322"}},
                {"artist":{"#text":"A"},"name":"B","album":{"#text":"\u{0}"},"mbid":"\u{0}",
                 "date":{"uts":"1108315323"}}
            ]),
            "1",
        )))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("method", "user.getlovedtracks"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"lovedtracks":{
            "track":[
              {"name":"Lo\u{0}ved","artist":{"name":"\u{0} Band"},"date":{"uts":"1500000000"}},
              {"name":"\u{0}","artist":{"name":"X"},"date":{"uts":"1500000001"}}],
            "@attr":{"totalPages":"1","page":"1"}}})),
        )
        .mount(&server)
        .await;
    let c = client(&server).await;
    let page = c.recent("u", 1, 1).await.unwrap();
    assert_eq!(page.plays.len(), 2);
    let p = &page.plays[0];
    assert_eq!((p.artist.as_str(), p.track.as_str()), ("Artist", "Song"));
    assert_eq!(p.album.as_deref(), Some("Album"));
    assert_eq!(p.mbid.as_deref(), Some("mb"));
    assert_eq!(
        (
            page.plays[1].album.as_deref(),
            page.plays[1].mbid.as_deref()
        ),
        (None, None)
    );
    let loved = c.loved("u", 1).await.unwrap();
    assert_eq!(loved.loved.len(), 1);
    assert_eq!(
        (loved.loved[0].0.as_str(), loved.loved[0].1.as_str()),
        ("Band", "Loved")
    );
}
