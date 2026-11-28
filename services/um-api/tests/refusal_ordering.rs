//! One property, checked across every gated route at once: **the origin check runs before the
//! session check.**
//!
//! The reference's handlers call `verifyOrigin()` first, then `requireAuth()` or `requireAdmin()`.
//! Taking `RequireUser` or `RequireAdmin` as an axum extractor inverts that, because an extractor
//! rejection runs before the handler body ever executes. The visible effect is a 401 where the
//! reference answers 403, which tells a cross-origin probe whether the browser it came from is
//! signed in before refusing it.
//!
//! That inversion was live at six call sites across three files, and every one of them passed
//! `clippy -D warnings` and `fmt --check` with the bug in place. The gates cannot see this class,
//! so it is checked here instead, once, over a table.
//!
//! **Adding a gated route means adding it to [`gated_routes`].** A route that is missing from the
//! table is not covered by anything else.

mod common;

use axum::http::StatusCode;
use serde_json::{json, Value};
use um_db::testing::TestDb;

use common::*;

/// Every route that runs `verifyOrigin()` ahead of an auth check, with a body that would
/// otherwise be accepted.
///
/// Deliberately absent, and why:
///
/// * `POST /api/party/guest-session` — reachable without a session, so there is no ordering to
///   get wrong.
/// * `GET /api/party/{id}` — the reference has no `verifyOrigin()` on it, so it serves
///   cross-origin reads and adding a check here would refuse something the reference allows.
/// * `GET /api/admin/users`, `GET /api/admin/users/{id}/monitoring`, `GET /api/admin/stats`,
///   `GET /api/admin/monitoring`, `GET /api/admin/activity`, `GET /api/admin/audit`, both
///   `/export`s, `GET /api/admin/settings` and `GET /api/admin/collections` — reads. The
///   reference guards only its mutating admin handlers with `verifyOrigin()`, so these take
///   `RequireAdmin` as an extractor and there is no ordering to invert.
/// * `GET /api/admin/server-status` — a read, and the same reason. It reaches the download
///   client, but only to ask it its version.
/// * `GET /api/qbit/{path}`, `GET /api/auth/history`, `GET /api/auth/profile/sessions`,
///   `GET /api/media/resume`, `GET /api/requests`, `GET /api/requests/{id}`,
///   `GET /api/quality-profiles`, `GET /api/quality-profiles/{id}`,
///   `GET /api/automation/profiles`, `GET /api/grab/candidates`,
///   `GET /api/requests/{id}/grab-results`, `GET /api/requests/{id}/progress`,
///   `GET /api/jobs/{id}`, `GET /api/grab/season/status` — reads, same reason.
/// * The public account routes (`register`, `forgot-password`, `reset-password`,
///   `verify-email`, `resend-verification`, `check-username`, `register-config`) take no session.
fn gated_routes() -> Vec<(&'static str, &'static str, Option<Value>)> {
    vec![
        // Account — the profile surface.
        (
            "PATCH",
            "/api/auth/profile/display-name",
            Some(json!({ "displayName": "Joe" })),
        ),
        (
            "PATCH",
            "/api/auth/profile/email",
            Some(json!({ "email": "joe@example.test" })),
        ),
        (
            "PATCH",
            "/api/auth/profile/demographics",
            Some(json!({ "bio": "hello" })),
        ),
        (
            "PATCH",
            "/api/auth/profile/default-quality-profile",
            Some(json!({ "profileId": null })),
        ),
        ("DELETE", "/api/auth/profile/sessions/s1", None),
        (
            "POST",
            "/api/auth/profile/sessions/revoke-others",
            Some(json!({})),
        ),
        (
            "POST",
            "/api/auth/change-password",
            Some(json!({ "currentPassword": PASSWORD, "newPassword": "N3w!Passphrase" })),
        ),
        (
            "POST",
            "/api/auth/profile/change-password",
            Some(json!({ "currentPassword": PASSWORD, "newPassword": "N3w!Passphrase" })),
        ),
        // Watch state.
        (
            "POST",
            "/api/media/progress",
            Some(json!({ "mediaId": "m1", "positionTicks": 1 })),
        ),
        // Party play.
        ("POST", "/api/party", Some(json!({ "mediaId": "m1" }))),
        (
            "POST",
            "/api/party/join",
            Some(json!({ "joinCode": "ABCDEF" })),
        ),
        ("DELETE", "/api/party/p1", None),
        ("POST", "/api/party/p1/leave", Some(json!({}))),
        // The download proxy, behind the admin gate rather than the user one.
        ("POST", "/api/qbit/api/v2/torrents/delete", Some(json!({}))),
        // Requests. The body is one the route would otherwise accept, so a 403 here can only be
        // the origin check and not a validation failure standing in for it.
        (
            "POST",
            "/api/requests",
            Some(json!({ "tmdbId": 1, "mediaType": "movie", "title": "A Film", "year": 1999 })),
        ),
        ("DELETE", "/api/requests/1", None),
        // Quality profiles. The `{id}` pair is the reason this table is worth keeping honest:
        // those two check the origin and then read the *row*, so their refusal order differs from
        // every other entry here after the first step — but the first step is the same, and that
        // is what is being asserted.
        (
            "POST",
            "/api/quality-profiles",
            Some(json!({ "name": "Remux" })),
        ),
        (
            "PATCH",
            "/api/quality-profiles/1",
            Some(json!({ "name": "Renamed" })),
        ),
        ("DELETE", "/api/quality-profiles/1", None),
        (
            "POST",
            "/api/automation/profiles",
            Some(json!({ "name": "Mine" })),
        ),
        // Grab confirmation — the only route here where a non-admin can reach the download
        // client, so the order it refuses in is worth pinning twice.
        // The admin queue, and the direct season grab that bypasses it entirely.
        (
            "POST",
            "/api/grab/season",
            Some(json!({ "tmdbId": 55, "title": "A Show", "seasonNumber": 2 })),
        ),
        ("POST", "/api/requests/1/approve", Some(json!({}))),
        ("POST", "/api/requests/1/decline", None),
        ("POST", "/api/requests/1/grab", Some(json!({}))),
        (
            "POST",
            "/api/grab/confirm",
            Some(json!({
                "itemId": 1,
                "release": {
                    "title": "A.Film.1999.1080p",
                    "infoHash": "abc123",
                    "magnetUrl": "magnet:?xt=1",
                    "downloadUrl": "",
                    "size": 1024,
                    "seeders": 5,
                    "indexerName": "Some Indexer",
                },
            })),
        ),
        // The admin user surface. Every write here is destructive to somebody's account, and all
        // six are refused on the origin before the role or the network is looked at — so a
        // cross-origin probe cannot learn whether the browser it came from holds an admin session.
        //
        // `DELETE /api/admin/media/{id}` is in this table by decision rather than by port: the
        // reference runs `requireAdmin()` ahead of `verifyOrigin()` on that one handler, which
        // under this port's JSON refusals would answer 401 to an anonymous cross-origin probe and
        // 403 to a signed-in one. The reference redirects both, so the leak is ours to avoid, not
        // its to have made.
        (
            "POST",
            "/api/admin/users",
            Some(json!({
                "username": "newuser",
                "email": "new@example.test",
                "password": "Str0ng!Passphrase",
            })),
        ),
        (
            "PATCH",
            "/api/admin/users/u1",
            Some(json!({ "role": "user" })),
        ),
        ("DELETE", "/api/admin/users/u1", None),
        ("POST", "/api/admin/users/u1/activate", None),
        ("POST", "/api/admin/users/u1/suspend", None),
        ("POST", "/api/admin/users/u1/reset-password", None),
        (
            "PUT",
            "/api/admin/settings",
            Some(json!({ "auto_approve": "1" })),
        ),
        ("POST", "/api/admin/sessions/revoke-all", None),
        (
            "POST",
            "/api/admin/collections",
            Some(json!({ "tmdb_collection_id": 1241, "name": "A Franchise" })),
        ),
        (
            "PATCH",
            "/api/admin/collections/1",
            Some(json!({ "enabled": false })),
        ),
        ("DELETE", "/api/admin/collections/1", None),
        ("POST", "/api/admin/collections/1/sync", None),
        ("POST", "/api/admin/notify/test", None),
        ("DELETE", "/api/admin/media/m1", None),
        (
            "POST",
            "/api/admin/indexers/compare",
            Some(json!({ "indexerAId": 1, "indexerBId": 2, "q": "x" })),
        ),
        // The two library overrides, admin writes outside `/api/admin`.
        (
            "PATCH",
            "/api/media/display-mode/1399",
            Some(json!({ "mode": "arcs" })),
        ),
        (
            "PATCH",
            "/api/media/series/show/subtitle-numbering",
            Some(json!({ "mode": null })),
        ),
    ]
}

/// A cross-origin request with no session gets the origin's refusal, not the session's.
///
/// 401 here would mean the auth check ran first, which is the bug this file exists for.
#[tokio::test]
async fn a_cross_origin_request_is_refused_before_the_session_is_considered() {
    let db = TestDb::new().await.expect("test db");
    let app = app(db.pool().clone());

    for (method, uri, body) in gated_routes() {
        let body = body.map(|value| value.to_string());
        let response = raw(&app, cross_origin(method, uri, None, body.as_deref())).await;

        assert_eq!(
            response.status(),
            StatusCode::FORBIDDEN,
            "{method} {uri}: expected the origin refusal, got {}",
            response.status(),
        );
    }
}

/// The same holds for a signed-in caller: the origin is still what refuses them.
#[tokio::test]
async fn a_session_does_not_change_which_check_refuses_a_cross_origin_request() {
    let db = TestDb::new().await.expect("test db");
    insert_user(db.pool(), "u1", "joe", 0).await;
    insert_session(db.pool(), "s1", "u1").await;
    let app = app(db.pool().clone());

    for (method, uri, body) in gated_routes() {
        let body = body.map(|value| value.to_string());
        let (status, payload) =
            read(raw(&app, cross_origin(method, uri, Some("s1"), body.as_deref())).await).await;

        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}");
        assert_eq!(payload, json!({ "error": "Forbidden" }), "{method} {uri}");
    }
}

/// And the refusal says nothing a probe could use: the body is identical whether or not the
/// caller holds a session.
#[tokio::test]
async fn the_refusal_is_the_same_whether_or_not_there_is_a_session() {
    let db = TestDb::new().await.expect("test db");
    insert_user(db.pool(), "u1", "joe", 0).await;
    insert_session(db.pool(), "s1", "u1").await;
    let app = app(db.pool().clone());

    for (method, uri, body) in gated_routes() {
        let body = body.map(|value| value.to_string());
        let anonymous =
            read(raw(&app, cross_origin(method, uri, None, body.as_deref())).await).await;
        let signed_in =
            read(raw(&app, cross_origin(method, uri, Some("s1"), body.as_deref())).await).await;

        assert_eq!(anonymous, signed_in, "{method} {uri}");
    }
}
