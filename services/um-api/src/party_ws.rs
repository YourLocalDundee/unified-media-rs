//! Watch parties — the live half: `GET /api/party/ws`, the WebSocket every party member's player
//! holds open, and the in-memory state behind it.
//!
//! A port of the reference's `lib/party/server.ts` (its separate server on :3002, which Caddy
//! routed `/api/party/ws` to). Here it is a route on um-api, so the same origin, cookie and
//! database serve both halves. The protocol, the timings and the limits are the reference's: the
//! same message types and fields, the same validation errors, the same rate windows, readiness
//! gate, drift reconciliation, grace period and idle end.
//!
//! What it keeps in memory, it also checkpoints to `watch_parties` (position, paused, lock) and
//! `watch_party_queue`, and on start it rehydrates every active party from them, as the reference
//! did. The REST half tells it when a party ends ([`ended`]), which is how members see
//! `party_ended` when the host ends it or the last member leaves.
//!
//! One deliberate difference: a party first brought live by a join (rather than by the startup
//! rehydrate) also loads its saved queue. The reference only loaded queues at startup, so a party
//! whose state had been dropped and rebuilt on a join lost its queue until the next restart.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::{mpsc, Mutex};
use um_db::queries::party_live::{self as db, QueueRow};
use um_db::SqlitePool;

use crate::state::AppState;

const TICKS_PER_SECOND: f64 = 10_000_000.0;
const TICKS_PER_MS: f64 = 10_000.0;
const WS_PING_INTERVAL_MS: u64 = 20_000;
const WS_PONG_MISS_LIMIT: u32 = 2;
const KEEPALIVE_STATE_BROADCAST_MS: i64 = 10_000;
const PLAY_LEAD_MS: i64 = 1000;
const CONTROL_LEAD_MS: i64 = 300;
const COMMAND_DEBOUNCE_MS: i64 = 300;
const SEEK_DEADBAND_S: f64 = 0.25;
const DRIFT_HARD_RESEEK_S: f64 = 1.5;
const POST_JOIN_SETTLE_MS: i64 = 8000;
const MEDIAN_OUTLIER_RESEEK_S: f64 = 1.5;
const READINESS_GATE_MAX_WAIT_MS: i64 = 20_000;
const COUNTDOWN_DURATION_MS: i64 = 5000;
const DISCONNECT_GRACE_MS: u64 = 30_000;
const EMPTY_PARTY_IDLE_END_MS: i64 = 60_000;
const CHECKPOINT_THROTTLE_MS: i64 = 12_000;
const CHAT_RING_BUFFER_SIZE: usize = 50;
const ALLOWED_REACTIONS: [&str; 8] = ["😂", "❤️", "😮", "😢", "👍", "🔥", "🎉", "👏"];
const MAX_POSITION_TICKS: f64 = 86_400.0 * TICKS_PER_SECOND;
const MAX_CHAT_LENGTH: usize = 2000;
const WS_RATE_WINDOW_MS: i64 = 10_000;
const WS_CHAT_MAX_PER_WINDOW: u32 = 15;
const WS_REACTION_MAX_PER_WINDOW: u32 = 30;
const WS_CONTROL_MAX_PER_WINDOW: u32 = 30;
const WS_MSG_MAX_PER_WINDOW: u32 = 200;
const WS_MAX_MESSAGE_BYTES: usize = 16_384;
const MAX_SOCKETS_PER_USER: usize = 5;
const MAX_MEMBERS_PER_PARTY: usize = 50;
const MAX_TOTAL_PARTIES: usize = 200;
const MAX_QUEUE_LENGTH: usize = 200;
const SESSION_RECHECK_INTERVAL_MS: i64 = 60_000;
const PERIODIC_TICK_MS: u64 = 2500;

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn new_id() -> String {
    let mut b: [u8; 16] = rand::random();
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

/// Where a playing party is now: its last position advanced by the wall clock since.
pub fn extrapolate(position: f64, paused: bool, rate: f64, last_tick: i64, now: i64) -> f64 {
    if paused {
        return position.max(0.0);
    }
    (position + (now - last_tick) as f64 * TICKS_PER_MS * rate).max(0.0)
}

pub fn median(reports: &[f64]) -> f64 {
    if reports.is_empty() {
        return 0.0;
    }
    let mut s = reports.to_vec();
    s.sort_by(f64::total_cmp);
    let mid = s.len() / 2;
    if s.len() % 2 == 1 {
        s[mid]
    } else {
        (s[mid - 1] + s[mid]) / 2.0
    }
}

/// The browser origins allowed to open the socket: the dev server's, the app URL and any
/// additional ones, as the reference's `allowedWsOrigins`.
fn allowed_origins() -> Vec<String> {
    let mut out = vec![
        "http://localhost:3001".to_owned(),
        "http://127.0.0.1:3001".to_owned(),
    ];
    let primary = std::env::var("NEXT_PUBLIC_APP_URL").unwrap_or_default();
    let extra = std::env::var("ADDITIONAL_ALLOWED_ORIGINS").unwrap_or_default();
    for c in std::iter::once(primary.as_str()).chain(extra.split(',')) {
        if let Some(o) = origin_of(c.trim()) {
            out.push(o);
        }
    }
    out
}

/// `scheme://host[:port]` of a URL, or `None` for something that is not one.
fn origin_of(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    if scheme.is_empty() || rest.is_empty() {
        return None;
    }
    let host = rest.split(['/', '?', '#']).next()?;
    (!host.is_empty()).then(|| {
        format!(
            "{}://{}",
            scheme.to_ascii_lowercase(),
            host.to_ascii_lowercase()
        )
    })
}

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Identity {
    user_id: String,
    display_name: String,
}

enum Out {
    Text(String),
    Ping,
    Close(u16, &'static str),
    Terminate,
}

#[derive(Default)]
struct Rate {
    start: i64,
    total: u32,
    chat: u32,
    reaction: u32,
    control: u32,
    last_error: i64,
}

struct Sock {
    tx: mpsc::UnboundedSender<Out>,
    identity: Identity,
    session_id: String,
    party: Option<String>,
    alive: bool,
    missed: u32,
    rate: Rate,
    last_session_check: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Conn {
    Connected,
    Grace,
}

#[derive(Debug, Clone)]
struct Member {
    user_id: String,
    socket: u64,
    display_name: String,
    ready: bool,
    user_ready: bool,
    last_heartbeat: i64,
    reported: f64,
    conn: Conn,
    joined_at: i64,
}

#[derive(Debug, Clone)]
struct Pending {
    position: f64,
    by_id: String,
    by_name: String,
    at: i64,
}

#[derive(Debug, Clone)]
struct Actor {
    user_id: String,
    display_name: String,
    action: &'static str,
}

#[derive(Debug, Clone)]
struct Chat {
    id: String,
    from_id: String,
    from_name: String,
    text: String,
    ts: i64,
}

struct Party {
    id: String,
    media_id: String,
    position: f64,
    paused: bool,
    rate: f64,
    last_tick: i64,
    seq: i64,
    pending: Option<Pending>,
    actor: Option<Actor>,
    members: Vec<Member>,
    queue: Vec<QueueRow>,
    chat: VecDeque<Chat>,
    empty_since: Option<i64>,
    last_checkpoint: i64,
    locked: bool,
}

impl Party {
    fn new(row: &db::LiveParty, now: i64) -> Self {
        Self {
            id: row.id.clone(),
            media_id: row.media_id.clone(),
            position: row.last_position_ticks as f64,
            paused: row.last_paused,
            rate: 1.0,
            last_tick: now,
            seq: 0,
            pending: None,
            actor: None,
            members: Vec::new(),
            queue: Vec::new(),
            chat: VecDeque::new(),
            empty_since: Some(now),
            last_checkpoint: 0,
            locked: row.control_locked,
        }
    }
    fn at(&self, now: i64) -> f64 {
        extrapolate(self.position, self.paused, self.rate, self.last_tick, now)
    }
    fn member(&self, user: &str) -> Option<&Member> {
        self.members.iter().find(|m| m.user_id == user)
    }
    fn member_mut(&mut self, user: &str) -> Option<&mut Member> {
        self.members.iter_mut().find(|m| m.user_id == user)
    }
    fn remove_member(&mut self, user: &str, now: i64) {
        self.members.retain(|m| m.user_id != user);
        if self.members.is_empty() {
            self.empty_since = Some(now);
        }
    }
    fn not_ready(&self) -> Vec<&Member> {
        self.members
            .iter()
            .filter(|m| m.conn == Conn::Connected && !m.ready)
            .collect()
    }
    fn apply_play(&mut self, position: f64, user_id: &str, display_name: &str, now: i64) -> i64 {
        self.paused = false;
        self.position = position;
        self.last_tick = now;
        self.seq += 1;
        self.actor = Some(Actor {
            user_id: user_id.into(),
            display_name: display_name.into(),
            action: "play",
        });
        self.pending = None;
        now + PLAY_LEAD_MS
    }
    fn state_msg(&self, effective_at: i64, server_time: i64) -> Value {
        json!({
            "type": "state",
            "partyId": self.id,
            "positionTicks": self.position.round() as i64,
            "paused": self.paused,
            "playbackRate": self.rate,
            "commandSeq": self.seq,
            "serverTime": server_time,
            "effectiveAt": effective_at,
            "lastActor": self.actor.as_ref().map(|a| json!({ "userId": a.user_id, "displayName": a.display_name, "action": a.action })),
            "members": self.members.iter().map(|m| json!({
                "userId": m.user_id, "displayName": m.display_name, "ready": m.ready, "userReady": m.user_ready,
                "connectionState": if m.conn == Conn::Connected { "connected" } else { "grace" },
            })).collect::<Vec<_>>(),
        })
    }
    fn queue_dto(&self) -> Vec<Value> {
        self.queue
            .iter()
            .map(|q| json!({ "id": q.id, "mediaId": q.media_id, "title": q.title, "addedBy": { "userId": q.added_by, "displayName": q.added_by_name } }))
            .collect()
    }
    fn waiting_msg(&self) -> Value {
        json!({ "type": "waiting", "partyId": self.id, "waitingFor": self.not_ready().iter().map(|m| json!({ "userId": m.user_id, "displayName": m.display_name })).collect::<Vec<_>>() })
    }
}

#[derive(Clone, Copy)]
struct LastCommand {
    action: &'static str,
    at: i64,
    position: f64,
    paused: bool,
}

#[derive(Default)]
struct Inner {
    next_socket: u64,
    sockets: HashMap<u64, Sock>,
    party_sockets: HashMap<String, HashSet<u64>>,
    parties: HashMap<String, Party>,
    last_command: HashMap<String, LastCommand>,
    keepalive: HashMap<String, i64>,
}

impl Inner {
    fn send(&self, socket: u64, msg: &Value) {
        if let Some(s) = self.sockets.get(&socket) {
            let _ = s.tx.send(Out::Text(msg.to_string()));
        }
    }
    fn error(&self, socket: u64, code: &str, message: &str) {
        self.send(
            socket,
            &json!({ "type": "error", "code": code, "message": message }),
        );
    }
    fn broadcast(&self, party: &str, msg: &Value) {
        if let Some(ids) = self.party_sockets.get(party) {
            let text = msg.to_string();
            for id in ids {
                if let Some(s) = self.sockets.get(id) {
                    let _ = s.tx.send(Out::Text(text.clone()));
                }
            }
        }
    }
    fn broadcast_state(&mut self, party: &str, effective_at: i64) {
        let now = now_ms();
        self.keepalive.insert(party.to_owned(), now);
        if let Some(p) = self.parties.get(party) {
            let msg = p.state_msg(effective_at, now);
            self.broadcast(party, &msg);
        }
    }
    fn send_to_member(&self, party: &str, user: &str, msg: &Value) {
        if let Some(m) = self.parties.get(party).and_then(|p| p.member(user)) {
            self.send(m.socket, msg);
        }
    }
    fn broadcast_queue(&self, party: &str) {
        if let Some(p) = self.parties.get(party) {
            self.broadcast(
                party,
                &json!({ "type": "queue", "partyId": party, "items": p.queue_dto() }),
            );
        }
    }
    fn register(&mut self, socket: u64, party: &str) {
        self.party_sockets
            .entry(party.to_owned())
            .or_default()
            .insert(socket);
        if let Some(s) = self.sockets.get_mut(&socket) {
            s.party = Some(party.to_owned());
        }
    }
    fn detach(&mut self, socket: u64, party: &str) {
        if let Some(set) = self.party_sockets.get_mut(party) {
            set.remove(&socket);
            if set.is_empty() {
                self.party_sockets.remove(party);
            }
        }
    }
    fn is_live_member_on(&self, party: &str, user: &str, socket: u64) -> bool {
        self.parties
            .get(party)
            .and_then(|p| p.member(user))
            .is_some_and(|m| m.socket == socket)
    }
    /// The party is over: tell everyone, close their sockets, forget it.
    fn end(&mut self, party: &str) {
        if self.parties.remove(party).is_none() && !self.party_sockets.contains_key(party) {
            return;
        }
        self.broadcast(party, &json!({ "type": "party_ended", "partyId": party }));
        if let Some(ids) = self.party_sockets.remove(party) {
            for id in ids {
                if let Some(s) = self.sockets.get_mut(&id) {
                    let _ = s.tx.send(Out::Close(1000, "party_ended"));
                    s.party = None;
                }
            }
        }
        self.last_command.remove(party);
        self.keepalive.remove(party);
    }
}

pub struct Hub {
    pool: SqlitePool,
    inner: Mutex<Inner>,
}

static HUB: OnceLock<Arc<Hub>> = OnceLock::new();

/// The live server, started on first call: rehydrates the active parties and starts its timers.
pub fn start(pool: &SqlitePool) -> Arc<Hub> {
    HUB.get_or_init(|| {
        let hub = Arc::new(Hub {
            pool: pool.clone(),
            inner: Mutex::new(Inner::default()),
        });
        let h = hub.clone();
        tokio::spawn(async move {
            h.rehydrate().await;
            let mut periodic = tokio::time::interval(Duration::from_millis(PERIODIC_TICK_MS));
            let mut ping = tokio::time::interval(Duration::from_millis(WS_PING_INTERVAL_MS));
            periodic.tick().await;
            ping.tick().await;
            loop {
                tokio::select! {
                    _ = periodic.tick() => h.periodic().await,
                    _ = ping.tick() => h.ping_sweep().await,
                }
            }
        });
        hub
    })
    .clone()
}

/// A party ended through the REST half (the host ended it, or the last member left). A no-op
/// when the live server has not started.
pub async fn ended(party_id: &str) {
    if let Some(hub) = HUB.get() {
        hub.inner.lock().await.end(party_id);
    }
}

// ---------------------------------------------------------------------------
// The socket
// ---------------------------------------------------------------------------

/// `GET /api/party/ws` — refuses (as the reference destroyed the socket) a foreign origin, a
/// missing or dead session, an account that must change its password, and a sixth socket for the
/// same user.
pub async fn upgrade(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if let Some(origin) = headers.get("origin").and_then(|o| o.to_str().ok()) {
        if !allowed_origins().iter().any(|a| a == origin) {
            return StatusCode::FORBIDDEN.into_response();
        }
    }
    let Some(session_id) = um_auth::cookie::read(&headers, um_auth::cookie::SESSION_COOKIE) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Some(identity) = lookup(&state.pool, &session_id).await else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let hub = start(&state.pool);
    {
        let inner = hub.inner.lock().await;
        if inner
            .sockets
            .values()
            .filter(|s| s.identity.user_id == identity.user_id)
            .count()
            >= MAX_SOCKETS_PER_USER
        {
            return StatusCode::TOO_MANY_REQUESTS.into_response();
        }
    }
    ws.max_message_size(WS_MAX_MESSAGE_BYTES)
        .on_upgrade(move |socket| run(hub, socket, identity, session_id))
}

async fn lookup(pool: &SqlitePool, session_id: &str) -> Option<Identity> {
    let row = um_db::queries::users::session_with_user(pool, session_id, now_ms())
        .await
        .ok()
        .flatten()?;
    if row.force_pw_change.unwrap_or(0) == 1 {
        return None;
    }
    let display_name = row
        .display_name
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| row.username.clone());
    Some(Identity {
        user_id: row.user_id,
        display_name,
    })
}

async fn run(hub: Arc<Hub>, socket: WebSocket, identity: Identity, session_id: String) {
    let (mut sink, mut stream) = socket.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<Out>();
    let now = now_ms();
    let id = {
        let mut inner = hub.inner.lock().await;
        inner.next_socket += 1;
        let id = inner.next_socket;
        inner.sockets.insert(
            id,
            Sock {
                tx,
                identity,
                session_id,
                party: None,
                alive: true,
                missed: 0,
                rate: Rate {
                    start: now,
                    ..Rate::default()
                },
                last_session_check: now,
            },
        );
        id
    };
    let writer = tokio::spawn(async move {
        while let Some(out) = rx.recv().await {
            let sent = match out {
                Out::Text(t) => sink.send(Message::Text(Utf8Bytes::from(t))).await,
                Out::Ping => sink.send(Message::Ping(Default::default())).await,
                Out::Close(code, reason) => {
                    let _ = sink
                        .send(Message::Close(Some(CloseFrame {
                            code,
                            reason: Utf8Bytes::from_static(reason),
                        })))
                        .await;
                    break;
                }
                Out::Terminate => break,
            };
            if sent.is_err() {
                break;
            }
        }
    });
    while let Some(Ok(msg)) = stream.next().await {
        match msg {
            Message::Text(text) => hub.handle(id, text.as_str()).await,
            Message::Binary(bytes) => hub.handle(id, &String::from_utf8_lossy(&bytes)).await,
            Message::Pong(_) => {
                if let Some(s) = hub.inner.lock().await.sockets.get_mut(&id) {
                    s.alive = true;
                    s.missed = 0;
                }
            }
            Message::Close(_) => break,
            Message::Ping(_) => {}
        }
        if writer.is_finished() {
            break;
        }
    }
    writer.abort();
    hub.closed(id).await;
}

// ---------------------------------------------------------------------------
// Messages
// ---------------------------------------------------------------------------

fn is_position(v: &Value) -> bool {
    v.as_f64()
        .is_some_and(|n| n.is_finite() && (0.0..=MAX_POSITION_TICKS).contains(&n))
}

fn is_number(v: &Value) -> bool {
    v.as_f64().is_some_and(f64::is_finite)
}

fn non_empty(v: &Value, max: usize) -> bool {
    v.as_str()
        .is_some_and(|s| !s.is_empty() && s.chars().count() <= max)
}

/// The reference's per-type field checks: `Some((code, message))` for the first that fails.
fn validate(msg: &Value) -> Option<(&'static str, &'static str)> {
    let kind = msg["type"].as_str().unwrap_or_default();
    let known = [
        "join",
        "control",
        "heartbeat",
        "ready",
        "ping",
        "chat",
        "reaction",
        "leave",
        "queue_add",
        "queue_remove",
        "queue_reorder",
        "queue_advance",
        "kick",
        "control_lock",
        "set_user_ready",
        "start_countdown",
    ];
    if !known.contains(&kind) {
        return None;
    }
    if !non_empty(&msg["partyId"], usize::MAX) {
        return Some(("bad_field", "Invalid partyId"));
    }
    let bad = |c: bool, m: &'static str| (!c).then_some(("bad_field", m));
    match kind {
        "control" => {
            let action = msg["action"].as_str();
            bad(
                matches!(action, Some("play" | "pause" | "seek")),
                "Invalid control action",
            )
            .or_else(|| bad(is_position(&msg["positionTicks"]), "Invalid positionTicks"))
            .or_else(|| {
                bad(
                    msg.get("clientTime").is_none() || is_number(&msg["clientTime"]),
                    "Invalid clientTime",
                )
            })
        }
        "heartbeat" => bad(is_position(&msg["positionTicks"]), "Invalid positionTicks")
            .or_else(|| bad(is_number(&msg["playbackRate"]), "Invalid playbackRate"))
            .or_else(|| {
                bad(
                    msg.get("clientTime").is_none() || is_number(&msg["clientTime"]),
                    "Invalid clientTime",
                )
            }),
        "ready" => bad(msg["ready"].is_boolean(), "Invalid ready"),
        "ping" => bad(is_number(&msg["clientTime"]), "Invalid clientTime"),
        "chat" => bad(msg["text"].is_string(), "Invalid chat text"),
        "reaction" => bad(msg["emoji"].is_string(), "Invalid emoji"),
        "queue_add" => bad(non_empty(&msg["mediaId"], 128), "Invalid mediaId").or_else(|| {
            bad(
                msg.get("title").is_none() || msg["title"].is_string(),
                "Invalid title",
            )
        }),
        "queue_remove" => bad(non_empty(&msg["itemId"], 64), "Invalid itemId"),
        "queue_reorder" => bad(non_empty(&msg["itemId"], 64), "Invalid itemId").or_else(|| {
            bad(
                msg["toIndex"].as_f64().is_some_and(|n| {
                    n.fract() == 0.0 && (0.0..=MAX_QUEUE_LENGTH as f64).contains(&n)
                }),
                "Invalid toIndex",
            )
        }),
        "queue_advance" => bad(non_empty(&msg["fromMediaId"], 128), "Invalid fromMediaId"),
        "kick" => bad(
            non_empty(&msg["targetUserId"], usize::MAX),
            "Invalid targetUserId",
        ),
        "control_lock" => bad(msg["locked"].is_boolean(), "Invalid locked"),
        "set_user_ready" => bad(msg["ready"].is_boolean(), "Invalid ready"),
        _ => None,
    }
}

impl Inner {
    /// The per-socket rate windows; refuses (with at most one error a second) past a limit.
    fn allow(&mut self, socket: u64, kind: &str, now: i64) -> bool {
        let Some(s) = self.sockets.get_mut(&socket) else {
            return false;
        };
        let r = &mut s.rate;
        if now - r.start >= WS_RATE_WINDOW_MS {
            *r = Rate {
                start: now,
                last_error: r.last_error,
                ..Rate::default()
            };
        }
        let over = r.total >= WS_MSG_MAX_PER_WINDOW
            || (kind == "chat" && r.chat >= WS_CHAT_MAX_PER_WINDOW)
            || (kind == "reaction" && r.reaction >= WS_REACTION_MAX_PER_WINDOW)
            || (kind == "control" && r.control >= WS_CONTROL_MAX_PER_WINDOW);
        if over {
            if now - r.last_error >= 1000 {
                r.last_error = now;
                let _ = s.tx.send(Out::Text(json!({ "type": "error", "code": "rate_limited", "message": "Too many messages" }).to_string()));
            }
            return false;
        }
        r.total += 1;
        match kind {
            "chat" => r.chat += 1,
            "reaction" => r.reaction += 1,
            "control" => r.control += 1,
            _ => {}
        }
        true
    }
}

impl Hub {
    async fn handle(&self, socket: u64, raw: &str) {
        let Ok(msg) = serde_json::from_str::<Value>(raw) else {
            self.inner
                .lock()
                .await
                .error(socket, "bad_json", "Malformed message");
            return;
        };
        let mut inner = self.inner.lock().await;
        let Some(kind) = msg
            .as_object()
            .and_then(|o| o.get("type"))
            .and_then(Value::as_str)
            .map(str::to_owned)
        else {
            inner.error(socket, "bad_message", "Missing message type");
            return;
        };
        if let Some((code, message)) = validate(&msg) {
            inner.error(socket, code, message);
            return;
        }
        let now = now_ms();
        if !inner.allow(socket, &kind, now) {
            return;
        }
        let Some(identity) = inner.sockets.get(&socket).map(|s| s.identity.clone()) else {
            return;
        };
        let party = msg["partyId"].as_str().unwrap_or_default().to_owned();
        if kind == "join" {
            self.join(&mut inner, socket, &identity, &party).await;
            return;
        }
        if party.is_empty() || !inner.is_live_member_on(&party, &identity.user_id, socket) {
            inner.error(socket, "not_member", "Not a member of this party");
            return;
        }
        match kind.as_str() {
            "control" => self.control(&mut inner, socket, &identity, &party, &msg).await,
            "heartbeat" => {
                if let Some(m) = inner.parties.get_mut(&party).and_then(|p| p.member_mut(&identity.user_id)) {
                    m.reported = msg["positionTicks"].as_f64().unwrap_or(0.0);
                    m.last_heartbeat = now_ms();
                }
                reconcile_drift(&mut inner, &party);
            }
            "ready" => {
                let ready = msg["ready"].as_bool().unwrap_or(false);
                if let Some(m) = inner.parties.get_mut(&party).and_then(|p| p.member_mut(&identity.user_id)) {
                    m.ready = ready;
                }
                if ready {
                    release_pending(&mut inner, &party, false);
                }
            }
            "ping" => inner.send(socket, &json!({ "type": "pong", "partyId": party, "clientTime": msg["clientTime"], "serverTime": now_ms() })),
            "chat" => {
                let text: String = msg["text"].as_str().unwrap_or_default().trim().chars().take(MAX_CHAT_LENGTH).collect();
                if text.is_empty() {
                    return;
                }
                let chat = Chat { id: new_id(), from_id: identity.user_id.clone(), from_name: identity.display_name.clone(), text, ts: now_ms() };
                let out = json!({ "type": "chat", "partyId": party, "from": { "userId": chat.from_id, "displayName": chat.from_name }, "text": chat.text, "ts": chat.ts, "id": chat.id });
                if let Some(p) = inner.parties.get_mut(&party) {
                    p.chat.push_back(chat);
                    while p.chat.len() > CHAT_RING_BUFFER_SIZE {
                        p.chat.pop_front();
                    }
                }
                inner.broadcast(&party, &out);
            }
            "reaction" => {
                let emoji = msg["emoji"].as_str().unwrap_or_default();
                if !ALLOWED_REACTIONS.contains(&emoji) {
                    inner.error(socket, "bad_reaction", "Reaction emoji not allowed");
                    return;
                }
                inner.broadcast(&party, &json!({ "type": "reaction", "partyId": party, "from": { "userId": identity.user_id, "displayName": identity.display_name }, "emoji": emoji, "ts": now_ms() }));
            }
            "leave" => leave(&mut inner, socket, &identity, &party),
            "queue_add" => self.queue_add(&mut inner, &identity, &party, &msg).await,
            "queue_remove" => {
                let item = msg["itemId"].as_str().unwrap_or_default();
                let changed = inner.parties.get_mut(&party).is_some_and(|p| {
                    let before = p.queue.len();
                    p.queue.retain(|q| q.id != item);
                    p.queue.len() != before
                });
                if changed {
                    self.persist_queue(&inner, &party).await;
                    inner.broadcast_queue(&party);
                }
            }
            "queue_reorder" => {
                let item = msg["itemId"].as_str().unwrap_or_default();
                let to_index = msg["toIndex"].as_f64().unwrap_or(0.0) as usize;
                let changed = inner.parties.get_mut(&party).is_some_and(|p| {
                    let Some(idx) = p.queue.iter().position(|q| q.id == item) else { return false };
                    let it = p.queue.remove(idx);
                    let to = to_index.min(p.queue.len());
                    p.queue.insert(to, it);
                    to != idx
                });
                if changed {
                    self.persist_queue(&inner, &party).await;
                    inner.broadcast_queue(&party);
                }
            }
            "queue_advance" => self.queue_advance(&mut inner, &party, msg["fromMediaId"].as_str().unwrap_or_default()).await,
            "kick" => self.kick(&mut inner, socket, &identity, &party, msg["targetUserId"].as_str().unwrap_or_default()).await,
            "control_lock" => {
                let locked = msg["locked"].as_bool().unwrap_or(false);
                if !self.is_host(&party, &identity.user_id).await {
                    inner.error(socket, "not_host", "Only the host can toggle control lock");
                    return;
                }
                if let Some(p) = inner.parties.get_mut(&party) {
                    p.locked = locked;
                }
                if let Err(err) = db::set_control_locked(&self.pool, &party, locked, now_ms()).await {
                    tracing::warn!(%err, "party: saving the control lock");
                }
                inner.broadcast(&party, &json!({ "type": "control_locked", "partyId": party, "locked": locked }));
            }
            "set_user_ready" => {
                let ready = msg["ready"].as_bool().unwrap_or(false);
                if let Some(m) = inner.parties.get_mut(&party).and_then(|p| p.member_mut(&identity.user_id)) {
                    m.user_ready = ready;
                }
                inner.broadcast_state(&party, now_ms());
            }
            "start_countdown" => {
                if !self.is_host(&party, &identity.user_id).await {
                    inner.error(socket, "not_host", "Only the host can start the countdown");
                    return;
                }
                let now = now_ms();
                let Some(p) = inner.parties.get_mut(&party) else {
                    inner.error(socket, "party_not_found", "Party not found");
                    return;
                };
                let start = p.at(now).round() as i64;
                for m in &mut p.members {
                    m.user_ready = false;
                }
                inner.broadcast(&party, &json!({ "type": "countdown", "partyId": party, "endsAt": now + COUNTDOWN_DURATION_MS, "startPositionTicks": start }));
            }
            _ => inner.error(socket, "unknown_type", "Unknown message type"),
        }
    }

    async fn is_host(&self, party: &str, user: &str) -> bool {
        matches!(db::active_party(&self.pool, party).await, Ok(Some(row)) if row.host_user_id == user)
    }

    async fn persist_queue(&self, inner: &Inner, party: &str) {
        if let Some(p) = inner.parties.get(party) {
            if let Err(err) = db::persist_queue(&self.pool, party, &p.queue).await {
                tracing::warn!(%err, "party: saving the queue");
            }
        }
    }

    async fn checkpoint(&self, inner: &mut Inner, party: &str, force: bool) {
        let now = now_ms();
        let Some(p) = inner.parties.get_mut(party) else {
            return;
        };
        if !force && now - p.last_checkpoint < CHECKPOINT_THROTTLE_MS {
            return;
        }
        let pos = p.at(now).round() as i64;
        match db::checkpoint(&self.pool, party, pos, p.paused, now).await {
            Ok(()) => p.last_checkpoint = now,
            Err(err) => tracing::warn!(%err, "party: checkpoint failed (non-fatal)"),
        }
    }

    async fn join(&self, inner: &mut Inner, socket: u64, identity: &Identity, party: &str) {
        if !db::is_active_member(&self.pool, party, &identity.user_id)
            .await
            .unwrap_or(false)
        {
            inner.error(socket, "not_member", "Not a member of this party");
            return;
        }
        if !inner.parties.contains_key(party) {
            if inner.parties.len() >= MAX_TOTAL_PARTIES {
                inner.error(socket, "capacity", "Server party capacity reached");
                return;
            }
            let Ok(Some(row)) = db::active_party(&self.pool, party).await else {
                inner.error(socket, "party_not_found", "Party not found or ended");
                return;
            };
            let mut live = Party::new(&row, now_ms());
            live.queue = db::load_queue(&self.pool, party).await.unwrap_or_default();
            inner.parties.insert(party.to_owned(), live);
        }
        let now = now_ms();
        let Some(p) = inner.parties.get_mut(party) else {
            return;
        };
        if let Some(m) = p.member_mut(&identity.user_id) {
            m.socket = socket;
            m.conn = Conn::Connected;
            m.joined_at = now;
            m.last_heartbeat = now;
        } else {
            if p.members.len() >= MAX_MEMBERS_PER_PARTY {
                inner.error(socket, "party_full", "Party is full");
                return;
            }
            let reported = p.at(now);
            p.members.push(Member {
                user_id: identity.user_id.clone(),
                socket,
                display_name: identity.display_name.clone(),
                ready: false,
                user_ready: false,
                last_heartbeat: now,
                reported,
                conn: Conn::Connected,
                joined_at: now,
            });
            p.empty_since = None;
        }
        inner.register(socket, party);
        let Some(p) = inner.parties.get(party) else {
            return;
        };
        let state = p.state_msg(now, now);
        let backlog: Vec<Value> = p.chat.iter().map(|c| json!({ "from": { "userId": c.from_id, "displayName": c.from_name }, "text": c.text, "ts": c.ts, "id": c.id })).collect();
        let queue = p.queue_dto();
        inner.send(socket, &state);
        inner.send(
            socket,
            &json!({ "type": "chat_backlog", "partyId": party, "messages": backlog }),
        );
        inner.send(
            socket,
            &json!({ "type": "queue", "partyId": party, "items": queue }),
        );
        inner.broadcast_state(party, now);
        self.checkpoint(inner, party, true).await;
    }

    async fn control(
        &self,
        inner: &mut Inner,
        socket: u64,
        identity: &Identity,
        party: &str,
        msg: &Value,
    ) {
        let now = now_ms();
        let locked = inner.parties.get(party).is_some_and(|p| p.locked);
        if locked {
            if let Ok(Some(row)) = db::active_party(&self.pool, party).await {
                if row.host_user_id != identity.user_id {
                    inner.error(
                        socket,
                        "control_locked",
                        "Playback controls are locked to the host",
                    );
                    return;
                }
            }
        }
        let action: &'static str = match msg["action"].as_str() {
            Some("play") => "play",
            Some("pause") => "pause",
            _ => "seek",
        };
        let position = msg["positionTicks"].as_f64().unwrap_or(0.0);
        let prev = inner.last_command.get(party).copied();
        let Some(p) = inner.parties.get_mut(party) else {
            return;
        };
        if let Some(prev) = prev {
            if prev.action == action && now - prev.at < COMMAND_DEBOUNCE_MS {
                let same = (prev.position - position).abs() <= SEEK_DEADBAND_S * TICKS_PER_SECOND;
                if (action == "pause" && prev.paused && same)
                    || (action == "seek" && same)
                    || (action == "play" && !prev.paused && same)
                {
                    return;
                }
            }
        }
        let effective_at = match action {
            "play" => {
                if !p.not_ready().is_empty() {
                    match &mut p.pending {
                        Some(pending) => {
                            pending.position = position;
                            pending.by_id = identity.user_id.clone();
                            pending.by_name = identity.display_name.clone();
                        }
                        None => {
                            p.pending = Some(Pending {
                                position,
                                by_id: identity.user_id.clone(),
                                by_name: identity.display_name.clone(),
                                at: now,
                            })
                        }
                    }
                    let waiting = p.waiting_msg();
                    let paused = p.paused;
                    inner.last_command.insert(
                        party.to_owned(),
                        LastCommand {
                            action: "play",
                            at: now,
                            position,
                            paused,
                        },
                    );
                    inner.broadcast(party, &waiting);
                    return;
                }
                p.apply_play(position, &identity.user_id, &identity.display_name, now)
            }
            "pause" => {
                p.paused = true;
                p.position = position;
                p.last_tick = now;
                p.seq += 1;
                p.actor = Some(Actor {
                    user_id: identity.user_id.clone(),
                    display_name: identity.display_name.clone(),
                    action: "pause",
                });
                p.pending = None;
                now + CONTROL_LEAD_MS
            }
            _ => {
                p.position = position;
                p.last_tick = now;
                p.seq += 1;
                p.actor = Some(Actor {
                    user_id: identity.user_id.clone(),
                    display_name: identity.display_name.clone(),
                    action: "seek",
                });
                now + CONTROL_LEAD_MS
            }
        };
        let paused = p.paused;
        inner.last_command.insert(
            party.to_owned(),
            LastCommand {
                action,
                at: now,
                position,
                paused,
            },
        );
        inner.broadcast_state(party, effective_at);
        if action != "play" {
            self.checkpoint(inner, party, true).await;
        }
    }

    async fn queue_add(&self, inner: &mut Inner, identity: &Identity, party: &str, msg: &Value) {
        let media_id = msg["mediaId"].as_str().unwrap_or_default();
        let Ok(Some((id, title))) = db::playable_media(&self.pool, media_id).await else {
            inner.send_to_member(
                party,
                &identity.user_id,
                &json!({ "type": "error", "code": "bad_media", "message": "Item is not playable" }),
            );
            return;
        };
        let added = inner.parties.get_mut(party).is_some_and(|p| {
            if p.queue.len() >= MAX_QUEUE_LENGTH {
                return false;
            }
            let given: String = msg["title"]
                .as_str()
                .map(str::trim)
                .unwrap_or_default()
                .chars()
                .take(300)
                .collect();
            p.queue.push(QueueRow {
                id: new_id(),
                media_id: id,
                title: if given.is_empty() { title } else { given },
                added_by: identity.user_id.clone(),
                added_by_name: identity.display_name.clone(),
                added_at: now_ms(),
            });
            true
        });
        if added {
            self.persist_queue(inner, party).await;
            inner.broadcast_queue(party);
        } else {
            inner.send_to_member(
                party,
                &identity.user_id,
                &json!({ "type": "error", "code": "queue_full", "message": "Queue is full" }),
            );
        }
    }

    async fn queue_advance(&self, inner: &mut Inner, party: &str, from: &str) {
        let Some(p) = inner.parties.get_mut(party) else {
            return;
        };
        if p.media_id != from || p.queue.is_empty() {
            return;
        }
        let next = p.queue.remove(0);
        p.media_id = next.media_id.clone();
        p.position = 0.0;
        p.paused = false;
        p.rate = 1.0;
        p.last_tick = now_ms();
        p.pending = None;
        p.seq += 1;
        p.actor = None;
        for m in &mut p.members {
            m.ready = false;
        }
        let items = p.queue_dto();
        if let Err(err) = db::set_party_media(&self.pool, party, &next.media_id, now_ms()).await {
            tracing::warn!(%err, "party: saving the next title");
        }
        self.persist_queue(inner, party).await;
        let join_code = db::active_party(&self.pool, party)
            .await
            .ok()
            .flatten()
            .map(|r| r.join_code)
            .unwrap_or_default();
        inner.broadcast(party, &json!({ "type": "queue_advance", "partyId": party, "mediaId": next.media_id, "joinCode": join_code, "items": items }));
    }

    async fn kick(
        &self,
        inner: &mut Inner,
        socket: u64,
        identity: &Identity,
        party: &str,
        target: &str,
    ) {
        if !self.is_host(party, &identity.user_id).await {
            inner.error(socket, "not_host", "Only the host can kick members");
            return;
        }
        if target == identity.user_id {
            inner.error(socket, "bad_field", "Cannot kick yourself");
            return;
        }
        let Some(p) = inner.parties.get(party) else {
            inner.error(socket, "party_not_found", "Party not found");
            return;
        };
        let member = p.member(target).cloned();
        let name = member
            .as_ref()
            .map(|m| m.display_name.clone())
            .unwrap_or_else(|| target.to_owned());
        inner.broadcast(party, &json!({ "type": "member_kicked", "partyId": party, "userId": target, "displayName": name }));
        if let Some(m) = member {
            if let Some(s) = inner.sockets.get(&m.socket) {
                let _ = s.tx.send(Out::Close(4003, "kicked"));
            }
        }
        if let Err(err) = db::kick_member(&self.pool, party, target, now_ms()).await {
            tracing::warn!(%err, "party: recording a kick");
        }
        let now = now_ms();
        if let Some(p) = inner.parties.get_mut(party) {
            p.remove_member(target, now);
        }
        inner.broadcast_state(party, now);
    }

    async fn closed(&self, socket: u64) {
        let mut inner = self.inner.lock().await;
        let Some(sock) = inner.sockets.remove(&socket) else {
            return;
        };
        let Some(party) = sock.party else { return };
        inner.detach(socket, &party);
        let user = sock.identity.user_id;
        let Some(m) = inner
            .parties
            .get_mut(&party)
            .and_then(|p| p.member_mut(&user))
        else {
            return;
        };
        if m.socket != socket {
            return;
        }
        m.conn = Conn::Grace;
        inner.broadcast_state(&party, now_ms());
        drop(inner);
        let hub = HUB.get().cloned();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(DISCONNECT_GRACE_MS)).await;
            let Some(hub) = hub else { return };
            let mut inner = hub.inner.lock().await;
            let still = inner
                .parties
                .get(&party)
                .and_then(|p| p.member(&user))
                .is_some_and(|m| m.conn == Conn::Grace && m.socket == socket);
            if !still {
                return;
            }
            let now = now_ms();
            if let Some(p) = inner.parties.get_mut(&party) {
                p.remove_member(&user, now);
            }
            inner.broadcast_state(&party, now);
        });
    }

    async fn rehydrate(&self) {
        let rows = match db::active_parties(&self.pool).await {
            Ok(rows) => rows,
            Err(err) => {
                tracing::warn!(%err, "party: rehydrate query failed (non-fatal)");
                return;
            }
        };
        let mut inner = self.inner.lock().await;
        let now = now_ms();
        for row in &rows {
            if inner.parties.contains_key(&row.id) {
                continue;
            }
            let mut p = Party::new(row, now);
            p.queue = db::load_queue(&self.pool, &row.id)
                .await
                .unwrap_or_default();
            inner.parties.insert(row.id.clone(), p);
        }
        if !rows.is_empty() {
            tracing::info!(
                count = rows.len(),
                "party: rehydrated active parties from checkpoint"
            );
        }
    }

    async fn periodic(&self) {
        let mut inner = self.inner.lock().await;
        let now = now_ms();
        let ids: Vec<String> = inner.parties.keys().cloned().collect();
        for id in ids {
            let Some(p) = inner.parties.get(&id) else {
                continue;
            };
            if p.pending
                .as_ref()
                .is_some_and(|x| now - x.at >= READINESS_GATE_MAX_WAIT_MS)
            {
                release_pending(&mut inner, &id, true);
            }
            let Some(p) = inner.parties.get(&id) else {
                continue;
            };
            let connected = p
                .members
                .iter()
                .filter(|m| m.conn == Conn::Connected)
                .count();
            if connected == 0
                && p.empty_since
                    .is_some_and(|t| now - t >= EMPTY_PARTY_IDLE_END_MS)
            {
                if let Err(err) = um_db::writes::watch::end_party(&self.pool, &id, now).await {
                    tracing::warn!(%err, "party: ending an idle party (non-fatal)");
                }
                inner.end(&id);
                continue;
            }
            let has_members = !p.members.is_empty();
            let due_checkpoint = now - p.last_checkpoint >= CHECKPOINT_THROTTLE_MS;
            if has_members
                && now - inner.keepalive.get(&id).copied().unwrap_or(0)
                    >= KEEPALIVE_STATE_BROADCAST_MS
            {
                inner.broadcast_state(&id, now);
            }
            if due_checkpoint {
                self.checkpoint(&mut inner, &id, false).await;
            }
        }
    }

    async fn ping_sweep(&self) {
        let now = now_ms();
        let due: Vec<(u64, String)> = {
            let inner = self.inner.lock().await;
            inner
                .sockets
                .iter()
                .filter(|(_, s)| now - s.last_session_check >= SESSION_RECHECK_INTERVAL_MS)
                .map(|(id, s)| (*id, s.session_id.clone()))
                .collect()
        };
        let mut expired = HashSet::new();
        for (id, session) in due {
            if lookup(&self.pool, &session).await.is_none() {
                expired.insert(id);
            }
        }
        let mut inner = self.inner.lock().await;
        for (id, s) in inner.sockets.iter_mut() {
            if !s.alive {
                s.missed += 1;
                if s.missed >= WS_PONG_MISS_LIMIT {
                    let _ = s.tx.send(Out::Terminate);
                    continue;
                }
            } else {
                s.missed = 0;
            }
            if now - s.last_session_check >= SESSION_RECHECK_INTERVAL_MS {
                s.last_session_check = now;
                if expired.contains(id) {
                    let _ = s.tx.send(Out::Close(1008, "session_expired"));
                    continue;
                }
            }
            s.alive = false;
            let _ = s.tx.send(Out::Ping);
        }
    }
}

fn leave(inner: &mut Inner, socket: u64, identity: &Identity, party: &str) {
    let now = now_ms();
    let on_this = inner
        .parties
        .get(party)
        .and_then(|p| p.member(&identity.user_id))
        .is_some_and(|m| m.socket == socket);
    if on_this {
        if let Some(p) = inner.parties.get_mut(party) {
            p.remove_member(&identity.user_id, now);
        }
        inner.broadcast_state(party, now);
    }
    if inner.sockets.get(&socket).and_then(|s| s.party.as_deref()) == Some(party) {
        inner.detach(socket, party);
        if let Some(s) = inner.sockets.get_mut(&socket) {
            s.party = None;
        }
    }
}

/// Start a held play when everyone connected is ready, or when the gate has waited long enough.
fn release_pending(inner: &mut Inner, party: &str, force: bool) {
    let now = now_ms();
    let Some(p) = inner.parties.get_mut(party) else {
        return;
    };
    let Some(pending) = p.pending.clone() else {
        return;
    };
    let timed_out = force || now - pending.at >= READINESS_GATE_MAX_WAIT_MS;
    if !p.not_ready().is_empty() && !timed_out {
        let waiting = p.waiting_msg();
        inner.broadcast(party, &waiting);
        return;
    }
    let effective_at = p.apply_play(pending.position, &pending.by_id, &pending.by_name, now);
    let position = p.position;
    inner.last_command.insert(
        party.to_owned(),
        LastCommand {
            action: "play",
            at: now,
            position,
            paused: false,
        },
    );
    inner.broadcast_state(party, effective_at);
}

/// Pull the room's timeline toward its members and reseek anyone too far off it.
fn reconcile_drift(inner: &mut Inner, party: &str) {
    let now = now_ms();
    let Some(p) = inner.parties.get_mut(party) else {
        return;
    };
    if p.paused {
        return;
    }
    let rate = p.rate;
    let snapshot: Vec<(String, i64, f64)> = p
        .members
        .iter()
        .filter(|m| m.conn == Conn::Connected)
        .map(|m| {
            (
                m.user_id.clone(),
                m.joined_at,
                m.reported + (now - m.last_heartbeat).max(0) as f64 * TICKS_PER_MS * rate,
            )
        })
        .collect();
    if snapshot.is_empty() {
        return;
    }
    let mut reference = p.at(now);
    if snapshot.len() > 2 {
        let med = median(&snapshot.iter().map(|s| s.2).collect::<Vec<_>>());
        if (reference - med).abs() >= SEEK_DEADBAND_S * TICKS_PER_SECOND {
            let target = med.max(reference);
            if target > p.position {
                p.position = target;
                p.last_tick = now;
            }
            reference = p.at(now);
        } else {
            reference = med;
        }
    }
    for (user, joined_at, projected) in snapshot {
        if now - joined_at < POST_JOIN_SETTLE_MS {
            continue;
        }
        let drift = ((reference - projected) / TICKS_PER_SECOND).abs();
        if drift >= DRIFT_HARD_RESEEK_S || drift >= MEDIAN_OUTLIER_RESEEK_S {
            inner.send_to_member(party, &user, &json!({ "type": "reseek", "partyId": party, "positionTicks": reference.round() as i64, "effectiveAt": now + CONTROL_LEAD_MS }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn position_math() {
        assert_eq!(extrapolate(100.0, true, 1.0, 0, 5000), 100.0);
        assert_eq!(extrapolate(0.0, false, 1.0, 0, 1000), 10_000_000.0);
        assert_eq!(extrapolate(0.0, false, 2.0, 0, 1000), 20_000_000.0);
        assert_eq!(median(&[3.0, 1.0, 2.0]), 2.0);
        assert_eq!(median(&[4.0, 1.0, 2.0, 3.0]), 2.5);
        assert_eq!(median(&[]), 0.0);
    }

    #[test]
    fn origins() {
        assert_eq!(
            origin_of("https://Media.Example.com/app?x=1").as_deref(),
            Some("https://media.example.com")
        );
        assert_eq!(
            origin_of("http://10.10.10.10:3070").as_deref(),
            Some("http://10.10.10.10:3070")
        );
        assert_eq!(origin_of("not a url"), None);
        assert_eq!(origin_of(""), None);
    }

    #[test]
    fn validation_matches_the_reference() {
        let v = |s: &str| validate(&serde_json::from_str(s).unwrap());
        assert_eq!(
            v(r#"{"type":"join"}"#),
            Some(("bad_field", "Invalid partyId"))
        );
        assert_eq!(
            v(r#"{"type":"control","partyId":"p","action":"jump","positionTicks":0}"#),
            Some(("bad_field", "Invalid control action"))
        );
        assert_eq!(
            v(r#"{"type":"control","partyId":"p","action":"seek","positionTicks":-1}"#),
            Some(("bad_field", "Invalid positionTicks"))
        );
        assert_eq!(
            v(
                r#"{"type":"control","partyId":"p","action":"seek","positionTicks":5,"clientTime":"x"}"#
            ),
            Some(("bad_field", "Invalid clientTime"))
        );
        assert_eq!(
            v(r#"{"type":"control","partyId":"p","action":"seek","positionTicks":5}"#),
            None
        );
        assert_eq!(
            v(r#"{"type":"heartbeat","partyId":"p","positionTicks":5}"#),
            Some(("bad_field", "Invalid playbackRate"))
        );
        assert_eq!(
            v(r#"{"type":"ping","partyId":"p"}"#),
            Some(("bad_field", "Invalid clientTime"))
        );
        assert_eq!(
            v(r#"{"type":"queue_reorder","partyId":"p","itemId":"i","toIndex":1.5}"#),
            Some(("bad_field", "Invalid toIndex"))
        );
        assert_eq!(
            v(r#"{"type":"queue_add","partyId":"p","mediaId":"m","title":3}"#),
            Some(("bad_field", "Invalid title"))
        );
        assert_eq!(v(r#"{"type":"something_else"}"#), None);
    }

    #[test]
    fn rate_windows() {
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut inner = Inner::default();
        inner.sockets.insert(
            1,
            Sock {
                tx,
                identity: Identity {
                    user_id: "u".into(),
                    display_name: "U".into(),
                },
                session_id: "s".into(),
                party: None,
                alive: true,
                missed: 0,
                rate: Rate {
                    start: 0,
                    ..Rate::default()
                },
                last_session_check: 0,
            },
        );
        for _ in 0..WS_CHAT_MAX_PER_WINDOW {
            assert!(inner.allow(1, "chat", 10));
        }
        assert!(!inner.allow(1, "chat", 10));
        assert!(inner.allow(1, "heartbeat", 10));
        assert!(inner.allow(1, "chat", 10 + WS_RATE_WINDOW_MS));
    }
}
