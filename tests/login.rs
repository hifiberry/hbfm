use hbfm::login::{HttpLoginProvider, LoginProvider};
use serde_json::json;
use wiremock::{
    matchers::{body_json, header, method, path},
    Mock, MockServer, ResponseTemplate,
};

fn provider(server: &MockServer) -> HttpLoginProvider {
    HttpLoginProvider::new(
        format!("{}/verify", server.uri()),
        None,
        "X-Login-Secret".into(),
        "s3cret".into(),
    )
}

#[tokio::test]
async fn http_provider_success() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/verify"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 42, "email": "a@example.com", "name": "Ann", "slug": "ann",
            "extra": {"ignored": true}
        })))
        .mount(&server)
        .await;
    let user = provider(&server)
        .authenticate("ann", "pw")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(user.id, 42);
    assert_eq!(user.email, "a@example.com");
    assert_eq!(user.name.as_deref(), Some("Ann"));
    assert_eq!(user.slug.as_deref(), Some("ann"));
}

#[tokio::test]
async fn http_provider_optional_fields_may_be_absent() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"id": 1, "email": "b@example.com"})),
        )
        .mount(&server)
        .await;
    let user = provider(&server)
        .authenticate("b", "pw")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(user.name, None);
    assert_eq!(user.slug, None);
}

#[tokio::test]
async fn http_provider_wrong_password_is_none() {
    let server = MockServer::start().await;
    for status in [401, 403] {
        server.reset().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(status))
            .mount(&server)
            .await;
        assert!(provider(&server)
            .authenticate("ann", "bad")
            .await
            .unwrap()
            .is_none());
    }
}

#[tokio::test]
async fn http_provider_500_is_err() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    let err = provider(&server)
        .authenticate("ann", "hunter2")
        .await
        .unwrap_err();
    assert!(!err.to_string().contains("hunter2"));
}

#[tokio::test]
async fn http_provider_garbage_200_is_err() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_string("not json"))
        .mount(&server)
        .await;
    assert!(provider(&server).authenticate("ann", "pw").await.is_err());
}

#[tokio::test]
async fn http_provider_unreachable_is_err_without_password() {
    let p = HttpLoginProvider::new(
        "http://127.0.0.1:1/verify".into(),
        None,
        "X-S".into(),
        "s".into(),
    );
    let err = p.authenticate("ann", "hunter2").await.unwrap_err();
    assert!(!err.to_string().contains("hunter2"));
    assert!(!format!("{err:?}").contains("hunter2"));
}

#[tokio::test]
async fn http_provider_sends_secret_header() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/verify"))
        .and(header("X-Login-Secret", "s3cret"))
        .and(body_json(json!({"username": "ann", "password": "pw"})))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"id": 1, "email": "a@example.com"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    assert!(provider(&server)
        .authenticate("ann", "pw")
        .await
        .unwrap()
        .is_some());
}

#[test]
fn provider_debug_hides_secret() {
    let p = HttpLoginProvider::new(
        "http://x/verify".into(),
        None,
        "X-S".into(),
        "s3cret".into(),
    );
    assert!(!format!("{p:?}").contains("s3cret"));
}
