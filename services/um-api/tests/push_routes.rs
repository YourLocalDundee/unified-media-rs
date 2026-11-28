//! Web Push: the three `/api/push/*` routes, and sending through
//! `um_automation::notify::push_to_user` against a wiremock push service.

mod common;

use axum::http::StatusCode;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
use serde_json::json;
use um_clients::webpush::{Notification, Vapid};
use um_db::testing::TestDb;
use wiremock::matchers::{header_exists, method};
use wiremock::{Mock, MockServer, ResponseTemplate};

use common::*;

fn vapid() -> Vapid {
    let rng = SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
    let pair =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng).unwrap();
    Vapid::new(
        &URL_SAFE_NO_PAD.encode(pair.public_key().as_ref()),
        &URL_SAFE_NO_PAD.encode(&pkcs8.as_ref()[36..68]),
        "mailto:test@example.com",
    )
    .unwrap()
}

/// A browser's subscription keys: a real P-256 point and a 16-byte secret.
fn browser_keys() -> (String, String) {
    let rng = SystemRandom::new();
    let key =
        ring::agreement::EphemeralPrivateKey::generate(&ring::agreement::ECDH_P256, &rng).unwrap();
    (
        URL_SAFE_NO_PAD.encode(key.compute_public_key().unwrap().as_ref()),
        URL_SAFE_NO_PAD.encode([7u8; 16]),
    )
}

async fn count(pool: &sqlx::SqlitePool) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM push_subscriptions")
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn subscribe_and_unsubscribe_are_the_callers_own() {
    let db = TestDb::new().await.expect("db");
    seed_admin_and_user(db.pool()).await;
    let app = app(db.pool().clone());
    let sub = r#"{"endpoint":"https://push.example/1","keys":{"p256dh":"k","auth":"a"}}"#;

    let (status, body) = send(
        &app,
        request(
            "POST",
            "/api/push/subscribe",
            Some("s-alice"),
            Some(ORIGIN),
            Some(sub),
        ),
    )
    .await;
    assert_eq!((status, body), (StatusCode::OK, json!({ "ok": true })));
    // The same endpoint again moves it, rather than duplicating it.
    send(
        &app,
        request(
            "POST",
            "/api/push/subscribe",
            Some("s-admin"),
            Some(ORIGIN),
            Some(sub),
        ),
    )
    .await;
    assert_eq!(count(db.pool()).await, 1);

    // Alice no longer owns it, so her unsubscribe removes nothing.
    let unsub = r#"{"endpoint":"https://push.example/1"}"#;
    send(
        &app,
        request(
            "POST",
            "/api/push/unsubscribe",
            Some("s-alice"),
            Some(ORIGIN),
            Some(unsub),
        ),
    )
    .await;
    assert_eq!(count(db.pool()).await, 1);
    send(
        &app,
        request(
            "POST",
            "/api/push/unsubscribe",
            Some("s-admin"),
            Some(ORIGIN),
            Some(unsub),
        ),
    )
    .await;
    assert_eq!(count(db.pool()).await, 0);

    let (status, body) = send(
        &app,
        request(
            "POST",
            "/api/push/subscribe",
            Some("s-alice"),
            Some(ORIGIN),
            Some(r#"{"endpoint":"x","keys":{}}"#),
        ),
    )
    .await;
    assert_eq!(
        (status, body["error"].clone()),
        (StatusCode::BAD_REQUEST, json!("Malformed subscription"))
    );
    let (status, _) = send(
        &app,
        cross_origin("POST", "/api/push/subscribe", Some("s-alice"), Some(sub)),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn the_public_key_is_null_until_push_is_configured() {
    let db = TestDb::new().await.expect("db");
    seed_admin_and_user(db.pool()).await;
    let (status, body) = send(
        &app(db.pool().clone()),
        request(
            "GET",
            "/api/push/vapid-public-key",
            Some("s-alice"),
            None,
            None,
        ),
    )
    .await;
    assert_eq!((status, body), (StatusCode::OK, json!({ "key": null })));

    let key = vapid();
    let expected = key.public_key().to_owned();
    let app = app_with_state(db.pool().clone(), |state| state.with_vapid(Some(key)));
    let (_, body) = send(
        &app,
        request(
            "GET",
            "/api/push/vapid-public-key",
            Some("s-alice"),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(body["key"], expected);
    let (status, _) = send(
        &app,
        request("GET", "/api/push/vapid-public-key", None, None, None),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn sending_encrypts_signs_and_prunes_what_is_gone() {
    let service = MockServer::start().await;
    Mock::given(method("POST"))
        .and(wiremock::matchers::path("/live"))
        .and(header_exists("authorization"))
        .and(wiremock::matchers::header("content-encoding", "aes128gcm"))
        .respond_with(ResponseTemplate::new(201))
        .expect(1)
        .mount(&service)
        .await;
    Mock::given(method("POST"))
        .and(wiremock::matchers::path("/gone"))
        .respond_with(ResponseTemplate::new(410))
        .mount(&service)
        .await;

    let db = TestDb::new().await.expect("db");
    seed_admin_and_user(db.pool()).await;
    for path in ["live", "gone"] {
        let (p256dh, auth) = browser_keys();
        sqlx::query(
            "INSERT INTO push_subscriptions (user_id, endpoint, p256dh, auth, created_at)
             VALUES ('u1', ?, ?, ?, 0)",
        )
        .bind(format!("{}/{path}", service.uri()))
        .bind(p256dh)
        .bind(auth)
        .execute(db.pool())
        .await
        .unwrap();
    }

    let key = vapid();
    let notification = Notification::new("Now available: Film", "Ready to watch.", None);
    um_automation::notify::push_to_user(db.pool(), Some(&key), "u1", &notification).await;

    let left: Vec<String> = sqlx::query_scalar("SELECT endpoint FROM push_subscriptions")
        .fetch_all(db.pool())
        .await
        .unwrap();
    assert_eq!(
        left,
        [format!("{}/live", service.uri())],
        "the 410 one is pruned"
    );
    let sent = service.received_requests().await.unwrap();
    let live = sent.iter().find(|r| r.url.path() == "/live").unwrap();
    let auth = live.headers.get("authorization").unwrap().to_str().unwrap();
    assert!(
        auth.starts_with("vapid t=") && auth.contains(", k="),
        "{auth}"
    );
    assert!(
        live.body.len() > 86,
        "salt, record size, key id and ciphertext"
    );
}
