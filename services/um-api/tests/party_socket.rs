//! The live watch-party socket (`/api/party/ws`) end to end: real sockets against the real
//! router on a test database, two members, every kind of message the players send.
//!
//! One test, in its own binary: the live party server is one per process, as it is in
//! production, so a second test in this binary would share its state.

mod common;

use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use sqlx::SqlitePool;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use um_db::testing::TestDb;

use common::*;

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn user(pool: &SqlitePool, id: &str, display_name: &str) -> String {
    sqlx::query("INSERT INTO users (id, username, password_hash, role, created_at, updated_at, is_active, display_name) VALUES (?, ?, '', 'user', 0, 0, 1, ?)")
        .bind(id)
        .bind(id)
        .bind(display_name)
        .execute(pool)
        .await
        .expect("insert user");
    let session_id = format!("session-{id}");
    let now = now_ms();
    sqlx::query("INSERT INTO sessions (id, user_id, created_at, expires_at, last_seen) VALUES (?, ?, ?, ?, ?)")
        .bind(&session_id)
        .bind(id)
        .bind(now)
        .bind(now + 86_400_000)
        .bind(now)
        .execute(pool)
        .await
        .expect("insert session");
    format!("unified-session={session_id}")
}

async fn item(pool: &SqlitePool, id: &str) {
    sqlx::query("INSERT INTO media_items (id, type, title, file_path, added_at, updated_at) VALUES (?, 'movie', ?, ?, 0, 0)")
        .bind(id)
        .bind(format!("Title {id}"))
        .bind(format!("/media/{id}.mkv"))
        .execute(pool)
        .await
        .expect("insert media item");
}

async fn member(pool: &SqlitePool, party: &str, user: &str, host: bool) {
    sqlx::query("INSERT INTO watch_party_members (party_id, user_id, joined_at, left_at, is_host) VALUES (?, ?, ?, NULL, ?)")
        .bind(party)
        .bind(user)
        .bind(now_ms())
        .bind(i64::from(host))
        .execute(pool)
        .await
        .expect("insert member");
}

async fn connect(addr: std::net::SocketAddr, cookie: &str) -> Ws {
    let mut req = format!("ws://{addr}/api/party/ws")
        .into_client_request()
        .expect("request");
    req.headers_mut()
        .insert("cookie", cookie.parse().expect("cookie"));
    let (ws, _) = tokio_tungstenite::connect_async(req)
        .await
        .expect("socket opens");
    ws
}

async fn say(ws: &mut Ws, msg: Value) {
    ws.send(Message::Text(msg.to_string().into()))
        .await
        .expect("send");
}

/// The next message of `kind`, skipping others (keepalive state, pings).
async fn next_of(ws: &mut Ws, kind: &str) -> Value {
    let wait = async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Text(t))) => {
                    let v: Value = serde_json::from_str(t.as_str()).expect("json");
                    if v["type"] == kind {
                        return v;
                    }
                }
                Some(Ok(_)) => {}
                other => panic!("socket ended waiting for {kind}: {other:?}"),
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(5), wait)
        .await
        .unwrap_or_else(|_| panic!("no {kind} within 5s"))
}

fn names(state: &Value) -> Vec<String> {
    state["members"]
        .as_array()
        .expect("members")
        .iter()
        .map(|m| m["displayName"].as_str().unwrap_or_default().to_owned())
        .collect()
}

#[tokio::test]
async fn two_members_share_a_party() {
    let db = TestDb::new().await.expect("test db");
    let pool = db.pool().clone();
    let alice = user(&pool, "alice", "Alice").await;
    let bob = user(&pool, "bob", "Bob").await;
    let carol = user(&pool, "carol", "Carol").await;
    item(&pool, "m1").await;
    item(&pool, "m2").await;
    let now = now_ms();
    sqlx::query("INSERT INTO watch_parties (id, join_code, host_user_id, media_id, status, created_at, updated_at, last_position_ticks, last_paused) VALUES ('p1', 'ABC123', 'alice', 'm1', 'active', ?, ?, 0, 1)")
        .bind(now)
        .bind(now)
        .execute(&pool)
        .await
        .expect("insert party");
    member(&pool, "p1", "alice", true).await;
    member(&pool, "p1", "bob", false).await;

    let app = app(pool.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let served = app.clone();
    tokio::spawn(async move { axum::serve(listener, served).await.expect("serve") });

    // No session, no socket; a foreign origin, no socket.
    assert!(
        tokio_tungstenite::connect_async(format!("ws://{addr}/api/party/ws"))
            .await
            .is_err()
    );
    let mut foreign = format!("ws://{addr}/api/party/ws")
        .into_client_request()
        .expect("request");
    foreign
        .headers_mut()
        .insert("cookie", alice.parse().expect("cookie"));
    foreign
        .headers_mut()
        .insert("origin", "https://evil.example".parse().expect("origin"));
    assert!(tokio_tungstenite::connect_async(foreign).await.is_err());

    // Joining: the joiner gets state, the chat backlog and the queue; everyone gets the new state.
    let mut a = connect(addr, &alice).await;
    say(&mut a, json!({ "type": "join", "partyId": "p1" })).await;
    let state = next_of(&mut a, "state").await;
    assert_eq!(names(&state), ["Alice"]);
    assert_eq!(state["paused"], true);
    assert_eq!(next_of(&mut a, "chat_backlog").await["messages"], json!([]));
    assert_eq!(next_of(&mut a, "queue").await["items"], json!([]));
    let mut b = connect(addr, &bob).await;
    say(&mut b, json!({ "type": "join", "partyId": "p1" })).await;
    assert_eq!(names(&next_of(&mut b, "state").await), ["Alice", "Bob"]);
    // The joiner hears its own join twice (directly, then in the broadcast), as in the reference.
    while names(&next_of(&mut a, "state").await).len() < 2 {}

    // Someone who is not a member is refused, and anything before a join is refused.
    let mut c = connect(addr, &carol).await;
    say(&mut c, json!({ "type": "join", "partyId": "p1" })).await;
    assert_eq!(next_of(&mut c, "error").await["code"], "not_member");
    say(
        &mut c,
        json!({ "type": "chat", "partyId": "p1", "text": "hi" }),
    )
    .await;
    assert_eq!(next_of(&mut c, "error").await["code"], "not_member");
    say(
        &mut c,
        json!({ "type": "control", "partyId": "p1", "action": "jump", "positionTicks": 0 }),
    )
    .await;
    assert_eq!(
        next_of(&mut c, "error").await["message"],
        "Invalid control action"
    );
    say(&mut c, json!("not an object")).await;
    assert_eq!(next_of(&mut c, "error").await["code"], "bad_message");

    // A play waits until everyone connected has buffered, then starts for both.
    say(&mut a, json!({ "type": "control", "partyId": "p1", "action": "play", "positionTicks": 0, "clientTime": 1 })).await;
    let waiting = next_of(&mut b, "waiting").await;
    assert_eq!(waiting["waitingFor"].as_array().map(Vec::len), Some(2));
    say(
        &mut a,
        json!({ "type": "ready", "partyId": "p1", "ready": true }),
    )
    .await;
    say(
        &mut b,
        json!({ "type": "ready", "partyId": "p1", "ready": true }),
    )
    .await;
    let playing = loop {
        let s = next_of(&mut b, "state").await;
        if s["paused"] == false {
            break s;
        }
    };
    assert_eq!(playing["lastActor"]["displayName"], "Alice");
    assert_eq!(playing["lastActor"]["action"], "play");
    assert!(
        playing["effectiveAt"].as_i64().unwrap() >= playing["serverTime"].as_i64().unwrap() + 1000
    );

    // A pause from the other member reaches the first, at the position it was sent with.
    say(&mut b, json!({ "type": "control", "partyId": "p1", "action": "pause", "positionTicks": 50_000_000, "clientTime": 1 })).await;
    let paused = loop {
        let s = next_of(&mut a, "state").await;
        if s["paused"] == true {
            break s;
        }
    };
    assert_eq!(paused["positionTicks"], 50_000_000);
    assert_eq!(paused["lastActor"]["displayName"], "Bob");
    let (pos, was_paused): (i64, i64) = sqlx::query_as(
        "SELECT last_position_ticks, last_paused FROM watch_parties WHERE id = 'p1'",
    )
    .fetch_one(&pool)
    .await
    .expect("checkpoint");
    assert_eq!((pos, was_paused), (50_000_000, 1));

    // Chat and reactions.
    say(
        &mut b,
        json!({ "type": "chat", "partyId": "p1", "text": "  hello  " }),
    )
    .await;
    let chat = next_of(&mut a, "chat").await;
    assert_eq!(
        (chat["text"].as_str(), chat["from"]["displayName"].as_str()),
        (Some("hello"), Some("Bob"))
    );
    say(
        &mut a,
        json!({ "type": "reaction", "partyId": "p1", "emoji": "👍" }),
    )
    .await;
    assert_eq!(next_of(&mut b, "reaction").await["emoji"], "👍");
    say(
        &mut a,
        json!({ "type": "reaction", "partyId": "p1", "emoji": "x" }),
    )
    .await;
    assert_eq!(next_of(&mut a, "error").await["code"], "bad_reaction");

    // Ping answers with the server clock.
    say(
        &mut a,
        json!({ "type": "ping", "partyId": "p1", "clientTime": 123 }),
    )
    .await;
    let pong = next_of(&mut a, "pong").await;
    assert_eq!(pong["clientTime"], 123);
    assert!(pong["serverTime"].as_i64().unwrap() > 0);

    // The queue: add, then move on to it; the advance carries the join code, and is saved.
    say(
        &mut a,
        json!({ "type": "queue_add", "partyId": "p1", "mediaId": "m2" }),
    )
    .await;
    let queue = next_of(&mut b, "queue").await;
    assert_eq!(queue["items"][0]["title"], "Title m2");
    assert_eq!(queue["items"][0]["addedBy"]["displayName"], "Alice");
    say(
        &mut a,
        json!({ "type": "queue_add", "partyId": "p1", "mediaId": "nope" }),
    )
    .await;
    assert_eq!(next_of(&mut a, "error").await["code"], "bad_media");
    say(
        &mut b,
        json!({ "type": "queue_advance", "partyId": "p1", "fromMediaId": "m1" }),
    )
    .await;
    let advance = next_of(&mut a, "queue_advance").await;
    assert_eq!(
        (advance["mediaId"].as_str(), advance["joinCode"].as_str()),
        (Some("m2"), Some("ABC123"))
    );
    let media: String = sqlx::query_scalar("SELECT media_id FROM watch_parties WHERE id = 'p1'")
        .fetch_one(&pool)
        .await
        .expect("media");
    assert_eq!(media, "m2");

    // Host-only controls.
    say(
        &mut b,
        json!({ "type": "control_lock", "partyId": "p1", "locked": true }),
    )
    .await;
    assert_eq!(next_of(&mut b, "error").await["code"], "not_host");
    say(
        &mut a,
        json!({ "type": "control_lock", "partyId": "p1", "locked": true }),
    )
    .await;
    assert_eq!(next_of(&mut b, "control_locked").await["locked"], true);
    say(&mut b, json!({ "type": "control", "partyId": "p1", "action": "seek", "positionTicks": 1, "clientTime": 1 })).await;
    assert_eq!(next_of(&mut b, "error").await["code"], "control_locked");
    say(
        &mut a,
        json!({ "type": "start_countdown", "partyId": "p1" }),
    )
    .await;
    let countdown = next_of(&mut b, "countdown").await;
    assert!(countdown["endsAt"].as_i64().unwrap() > now_ms());

    // A kick: everyone hears it, the kicked socket closes, the kick is saved.
    say(
        &mut a,
        json!({ "type": "kick", "partyId": "p1", "targetUserId": "bob" }),
    )
    .await;
    assert_eq!(next_of(&mut a, "member_kicked").await["userId"], "bob");
    assert_eq!(names(&next_of(&mut a, "state").await), ["Alice"]);
    let kicked: Option<i64> = sqlx::query_scalar(
        "SELECT kicked_at FROM watch_party_members WHERE party_id = 'p1' AND user_id = 'bob'",
    )
    .fetch_one(&pool)
    .await
    .expect("kick");
    assert!(kicked.is_some());

    // The host ends it through the REST half; the live half tells the room.
    let end = Request::builder()
        .method("DELETE")
        .uri("/api/party/p1")
        .header("origin", ORIGIN)
        .header("x-forwarded-for", ADMIN_IP)
        .header("cookie", &alice)
        .body(Body::empty())
        .expect("request");
    let (status, _) = send(&app, end).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(next_of(&mut a, "party_ended").await["partyId"], "p1");
}
