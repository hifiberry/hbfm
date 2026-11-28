mod common;

use hbfm::login::ProviderUser;
use hbfm::users::{self, base_username};
use sqlx::PgPool;

fn pu(id: i64, email: &str, name: Option<&str>, slug: Option<&str>) -> ProviderUser {
    ProviderUser {
        id,
        email: email.into(),
        name: name.map(Into::into),
        slug: slug.map(Into::into),
    }
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn first_login_creates_user_with_slug_name(db: PgPool) {
    let p = pu(1, "d@example.com", Some("Daniel M"), Some("Daniel M"));
    let u = users::find_or_create(&db, &p, "d@example.com")
        .await
        .unwrap();
    assert_eq!(u.username, "daniel-m");
    assert_eq!(u.email.as_deref(), Some("d@example.com"));
    assert_eq!(u.display_name.as_deref(), Some("Daniel M"));
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn email_login_without_slug_uses_local_part(db: PgPool) {
    let p = pu(2, "x.y@example.com", None, None);
    let u = users::find_or_create(&db, &p, "x.y@example.com")
        .await
        .unwrap();
    assert_eq!(u.username, "x-y");
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn username_collision_gets_suffix(db: PgPool) {
    let a = users::find_or_create(&db, &pu(1, "a@example.com", None, Some("foo")), "a")
        .await
        .unwrap();
    let b = users::find_or_create(&db, &pu(2, "b@example.com", None, Some("foo")), "b")
        .await
        .unwrap();
    let c = users::find_or_create(&db, &pu(3, "c@example.com", None, Some("foo")), "c")
        .await
        .unwrap();
    assert_eq!(a.username, "foo");
    assert_eq!(b.username, "foo-2");
    assert_eq!(c.username, "foo-3");
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn second_login_refreshes_email_keeps_username(db: PgPool) {
    let first = users::find_or_create(
        &db,
        &pu(7, "old@example.com", Some("Old"), Some("sam")),
        "sam",
    )
    .await
    .unwrap();
    let second = users::find_or_create(
        &db,
        &pu(7, "new@example.com", Some("New"), Some("different")),
        "different",
    )
    .await
    .unwrap();
    assert_eq!(first.id, second.id);
    assert_eq!(second.username, "sam");
    assert_eq!(second.email.as_deref(), Some("new@example.com"));
    assert_eq!(second.display_name.as_deref(), Some("New"));
    let stored = users::by_id(&db, first.id).await.unwrap().unwrap();
    assert_eq!(stored.email.as_deref(), Some("new@example.com"));
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn lookups_skip_deleted_users(db: PgPool) {
    let u = users::find_or_create(&db, &pu(1, "a@example.com", None, Some("gone")), "a")
        .await
        .unwrap();
    assert_eq!(
        users::by_username(&db, "gone").await.unwrap().unwrap().id,
        u.id
    );
    assert_eq!(
        users::by_id(&db, u.id).await.unwrap().unwrap().username,
        "gone"
    );
    sqlx::query("UPDATE users SET deleted_at = now() WHERE id = $1")
        .bind(u.id)
        .execute(&db)
        .await
        .unwrap();
    assert!(users::by_username(&db, "gone").await.unwrap().is_none());
    assert!(users::by_id(&db, u.id).await.unwrap().is_none());
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn never_derives_deleted_prefix(db: PgPool) {
    let u = users::find_or_create(&db, &pu(1, "a@example.com", None, Some("deleted-5")), "a")
        .await
        .unwrap();
    assert!(!u.username.starts_with("deleted-"), "{}", u.username);
}

#[test]
fn base_username_rules() {
    let p = |slug: Option<&str>, email: &str| pu(1, email, None, slug);
    assert_eq!(
        base_username(&p(Some("Daniel M"), "e@x.org"), "e@x.org"),
        "daniel-m"
    );
    assert_eq!(
        base_username(&p(None, "e@x.org"), "Plain_Name"),
        "plain_name"
    );
    assert_eq!(
        base_username(&p(None, "x.y@example.com"), "x.y@example.com"),
        "x-y"
    );
    assert_eq!(
        base_username(&p(Some("--a  b!!c--"), "e@x.org"), ""),
        "a-b-c"
    );
    assert_eq!(
        base_username(&p(Some(&"a".repeat(40)), "e@x.org"), ""),
        "a".repeat(32)
    );
    assert_eq!(base_username(&p(Some("x"), "e@x.org"), ""), "user");
    assert_eq!(base_username(&p(Some("!!!"), "e@x.org"), ""), "user");
    assert_eq!(base_username(&p(Some("Ünï"), "e@x.org"), ""), "user");
    assert_eq!(
        base_username(&p(Some("deleted-9"), "e@x.org"), ""),
        "deleted-9"
    );
}

#[sqlx::test(migrator = "hbfm::MIGRATOR")]
async fn lookups_report_database_errors(db: PgPool) {
    db.close().await;
    assert!(users::by_id(&db, 1).await.is_err());
    assert!(users::by_username(&db, "anyone").await.is_err());
}
