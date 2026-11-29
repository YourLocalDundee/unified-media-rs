//! Watch party inside the player: the socket to `/api/party/ws` and the sync it drives (the
//! reference's `usePartySync`), and the party panel, chat, reactions and start countdown.
//!
//! Sync works as the reference's did: the server is the authority on play, pause and position.
//! A viewer's play, pause or seek is sent as an intent and only applied when the server's `state`
//! comes back, at the `effectiveAt` time it names (converted with a ping-measured clock offset).
//! Small drift is closed by nudging the playback rate (±10% at most), large drift by a seek, and
//! nothing but nudges happen in the first eight seconds after (re)joining. The player reports
//! "ready" when it can play and "not ready" when it stalls, so a play waits for everyone to
//! buffer (the server gives up waiting after 20 s).
//!
//! The socket is same-origin (`/api/party/ws` on um-api). The reference's dev-mode special case —
//! a separate port 3002 when served from localhost — went with the separate server.

// The sync runs in the browser only; the server build renders the components and nothing else.
#![cfg_attr(not(feature = "hydrate"), allow(dead_code))]

use std::cell::RefCell;

use leptos::prelude::*;
use serde::Deserialize;
use serde_json::{json, Value};

use super::player::V;
use crate::{api, browser, icons};

pub const ALLOWED_REACTIONS: [&str; 8] = ["😂", "❤️", "😮", "😢", "👍", "🔥", "🎉", "👏"];
const MAX_CHAT_LENGTH: usize = 2000;
const HEARTBEAT_INTERVAL_MS: u32 = 5000;
const PING_INTERVAL_MS: u32 = 5000;
const CHAT_CAP: usize = 200;
const REACTION_RENDER_CAP: usize = 12;
const READY_DEBOUNCE_MS: u32 = 400;
const RECONNECT_BACKOFF_MS: [u32; 4] = [0, 1000, 2000, 5000];
const CLOCK_OFFSET_EMA_ALPHA: f64 = 0.4;
const SEEK_DEADBAND_S: f64 = 0.25;
const RATE_NUDGE_LOW_S: f64 = 0.25;
const DRIFT_HARD_RESEEK_S: f64 = 1.5;
const RATE_NUDGE_CLAMP: f64 = 0.1;
const POST_JOIN_SETTLE_MS: f64 = 8000.0;
const TICKS_PER_SECOND: f64 = 10_000_000.0;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Member {
    pub user_id: String,
    pub display_name: String,
    #[serde(default)]
    pub ready: bool,
    #[serde(default)]
    pub user_ready: bool,
    #[serde(default)]
    pub connection_state: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Actor {
    pub user_id: String,
    pub display_name: String,
    pub action: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct From {
    pub user_id: String,
    pub display_name: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ChatMsg {
    pub id: String,
    pub from: From,
    pub text: String,
    pub ts: i64,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueItem {
    pub id: String,
    pub media_id: String,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Reaction {
    pub id: u64,
    pub emoji: String,
    pub from: String,
}

fn now() -> f64 {
    crate::ui::now_ms() as f64
}

/// Where the room is at `at` (server clock), from a state snapshot.
fn extrapolate(position: f64, paused: bool, rate: f64, server_time: f64, at: f64) -> f64 {
    if paused {
        return position.max(0.0);
    }
    (position + (at - server_time) * 10_000.0 * rate).max(0.0)
}

/// The playback rate that closes `drift` seconds (positive = ahead of the room) without a seek.
fn nudge_rate(drift: f64) -> f64 {
    let frac =
        ((drift.abs() - RATE_NUDGE_LOW_S) / (DRIFT_HARD_RESEEK_S - RATE_NUDGE_LOW_S)).min(1.0);
    let magnitude = RATE_NUDGE_CLAMP * frac;
    if drift < 0.0 {
        1.0 + magnitude
    } else {
        1.0 - magnitude
    }
}

/// Everything the sync keeps outside the reactive graph. One party at a time is on screen.
#[derive(Default)]
struct Live {
    gen: u64,
    #[cfg(feature = "hydrate")]
    ws: Option<web_sys::WebSocket>,
    #[cfg(feature = "hydrate")]
    handlers: Vec<wasm_bindgen::closure::Closure<dyn FnMut(web_sys::Event)>>,
    offset: f64,
    last_join_at: f64,
    attempt: usize,
    closed_by_us: bool,
    suppress_leave: bool,
    post_join_reseek: bool,
    snapshot: Option<(f64, bool, f64, f64)>,
    authoritative_rate: f64,
    last_ready: Option<bool>,
    transition_gen: u64,
    reseek_gen: u64,
    countdown_gen: u64,
    ready_gen: u64,
    reaction_seq: u64,
}

thread_local! {
    static LIVE: RefCell<Live> = RefCell::new(Live { authoritative_rate: 1.0, ..Live::default() });
}

fn live<R>(f: impl FnOnce(&mut Live) -> R) -> R {
    LIVE.with(|l| f(&mut l.borrow_mut()))
}

/// The sync's reactive face, and the actions it offers. Copy, so handlers can hold it.
#[derive(Clone, Copy)]
pub struct Party {
    pub id: RwSignal<Option<String>>,
    pub members: RwSignal<Vec<Member>>,
    pub last_actor: RwSignal<Option<Actor>>,
    pub waiting_for: RwSignal<Vec<String>>,
    pub chat: RwSignal<Vec<ChatMsg>>,
    pub reactions: RwSignal<Vec<Reaction>>,
    pub conn: RwSignal<&'static str>,
    pub ended: RwSignal<bool>,
    pub queue: RwSignal<Vec<QueueItem>>,
    pub locked: RwSignal<bool>,
    pub countdown: RwSignal<Option<f64>>,
    pub last_error: RwSignal<Option<String>>,
    /// True while a remote state is being applied, so progress reports skip it.
    pub applying: StoredValue<bool>,
    v: V,
    media_id: StoredValue<String>,
    self_user: StoredValue<String>,
    on_advance: Callback<(String, String)>,
}

impl Party {
    pub fn active(&self) -> bool {
        self.id.with_untracked(Option::is_some)
    }

    fn send(&self, msg: Value) {
        #[cfg(feature = "hydrate")]
        live(|l| {
            if let Some(ws) = &l.ws {
                if ws.ready_state() == web_sys::WebSocket::OPEN {
                    let _ = ws.send_with_str(&msg.to_string());
                }
            }
        });
        let _ = msg;
    }

    fn pid(&self) -> Option<String> {
        self.id.get_untracked()
    }

    pub fn send_intent(&self, action: &str, ticks: i64) {
        if let Some(p) = self.pid() {
            self.send(json!({ "type": "control", "partyId": p, "action": action, "positionTicks": ticks.max(0), "clientTime": now() }));
        }
    }
    pub fn send_chat(&self, text: &str) {
        let t = text.trim();
        if let (Some(p), false) = (self.pid(), t.is_empty()) {
            self.send(json!({ "type": "chat", "partyId": p, "text": t }));
        }
    }
    pub fn send_reaction(&self, emoji: &str) {
        if let Some(p) = self.pid() {
            self.send(json!({ "type": "reaction", "partyId": p, "emoji": emoji }));
        }
    }
    pub fn add_to_queue(&self, media_id: &str, title: &str) {
        if let Some(p) = self.pid() {
            let mut m = json!({ "type": "queue_add", "partyId": p, "mediaId": media_id });
            if !title.is_empty() {
                m["title"] = json!(title);
            }
            self.send(m);
        }
    }
    pub fn remove_from_queue(&self, item: &str) {
        if let Some(p) = self.pid() {
            self.send(json!({ "type": "queue_remove", "partyId": p, "itemId": item }));
        }
    }
    pub fn reorder_queue(&self, item: &str, to: usize) {
        if let Some(p) = self.pid() {
            self.send(
                json!({ "type": "queue_reorder", "partyId": p, "itemId": item, "toIndex": to }),
            );
        }
    }
    pub fn play_next(&self) {
        if let Some(p) = self.pid() {
            self.send(json!({ "type": "queue_advance", "partyId": p, "fromMediaId": self.media_id.get_value() }));
        }
    }
    pub fn kick(&self, user: &str) {
        if let Some(p) = self.pid() {
            self.send(json!({ "type": "kick", "partyId": p, "targetUserId": user }));
        }
    }
    pub fn set_locked(&self, locked: bool) {
        if let Some(p) = self.pid() {
            self.send(json!({ "type": "control_lock", "partyId": p, "locked": locked }));
        }
    }
    pub fn set_user_ready(&self, ready: bool) {
        if let Some(p) = self.pid() {
            self.send(json!({ "type": "set_user_ready", "partyId": p, "ready": ready }));
        }
    }
    pub fn start_countdown(&self) {
        if let Some(p) = self.pid() {
            self.send(json!({ "type": "start_countdown", "partyId": p }));
        }
    }
    pub fn user_ready(&self) -> bool {
        let me = self.self_user.get_value();
        self.members.with(|m| {
            m.iter()
                .find(|m| m.user_id == me)
                .map(|m| m.user_ready)
                .unwrap_or(false)
        })
    }

    /// Apply something that came from the room, flagged so it is not mistaken for the viewer's own.
    fn remote(&self, f: impl FnOnce()) {
        self.applying.set_value(true);
        f();
        let applying = self.applying;
        browser::after(0, move || {
            applying.try_set_value(false);
        });
    }

    fn play_remote(&self) {
        self.applying.set_value(true);
        let applying = self.applying;
        self.v.play(move || {
            applying.try_set_value(false);
        });
        browser::after(500, move || {
            applying.try_set_value(false);
        });
    }

    fn report_ready(&self, ready: bool) {
        let Some(p) = self.pid() else { return };
        let gen = live(|l| {
            l.ready_gen += 1;
            l.ready_gen
        });
        let me = *self;
        browser::after(READY_DEBOUNCE_MS, move || {
            if live(|l| l.ready_gen) != gen || live(|l| l.last_ready) == Some(ready) {
                return;
            }
            live(|l| l.last_ready = Some(ready));
            me.send(json!({ "type": "ready", "partyId": p, "ready": ready }));
        });
    }

    fn live_target_seconds(&self) -> Option<f64> {
        let (snap, offset) = live(|l| (l.snapshot, l.offset));
        snap.map(|(pos, paused, rate, server)| {
            extrapolate(pos, paused, rate, server, now() + offset) / TICKS_PER_SECOND
        })
    }

    fn apply_state(&self, msg: &Value) {
        if let Ok(m) = serde_json::from_value::<Vec<Member>>(msg["members"].clone()) {
            self.members.set(m);
        }
        self.last_actor
            .set(serde_json::from_value(msg["lastActor"].clone()).ok());
        self.waiting_for.set(Vec::new());
        let pos = msg["positionTicks"].as_f64().unwrap_or(0.0);
        let paused = msg["paused"].as_bool().unwrap_or(true);
        let rate = msg["playbackRate"].as_f64().unwrap_or(1.0);
        let server = msg["serverTime"].as_f64().unwrap_or(0.0);
        let effective = msg["effectiveAt"].as_f64().unwrap_or(0.0);
        let (offset, within_settle, gen) = live(|l| {
            l.authoritative_rate = rate;
            l.snapshot = Some((pos, paused, rate, server));
            l.transition_gen += 1;
            (
                l.offset,
                now() - l.last_join_at < POST_JOIN_SETTLE_MS,
                l.transition_gen,
            )
        });
        let me = *self;
        let transition = move || {
            if live(|l| l.transition_gen) != gen {
                return;
            }
            let v = me.v;
            let target = extrapolate(pos, paused, rate, server, now() + live(|l| l.offset))
                / TICKS_PER_SECOND;
            me.remote(|| {
                let drift = v.time() - target;
                let abs = drift.abs();
                if abs >= SEEK_DEADBAND_S {
                    if abs >= DRIFT_HARD_RESEEK_S && !within_settle {
                        v.set_time(target);
                        v.set_rate(rate);
                    } else if abs >= RATE_NUDGE_LOW_S {
                        v.set_rate(nudge_rate(drift));
                    } else {
                        v.set_rate(rate);
                    }
                } else {
                    v.set_rate(rate);
                }
                if paused && !v.paused() {
                    v.pause();
                }
            });
            if !paused && v.paused() {
                me.play_remote();
            }
        };
        let delay = (effective - offset) - now();
        if delay <= 0.0 {
            transition();
        } else {
            browser::after(delay as u32, transition);
        }
    }

    fn end_locally(&self) {
        live(|l| {
            l.countdown_gen += 1;
            l.closed_by_us = true;
        });
        self.countdown.set(None);
        self.ended.set(true);
        self.conn.set("ended");
        #[cfg(feature = "hydrate")]
        live(|l| {
            if let Some(ws) = &l.ws {
                let _ = ws.close();
            }
        });
    }

    fn handle(&self, raw: &str) {
        let Ok(msg) = serde_json::from_str::<Value>(raw) else {
            return;
        };
        let me = *self;
        match msg["type"].as_str().unwrap_or_default() {
            "state" => {
                live(|l| l.attempt = 0);
                self.apply_state(&msg);
            }
            "reseek" => {
                let ticks = msg["positionTicks"].as_f64().unwrap_or(0.0);
                let (offset, gen) = live(|l| {
                    l.reseek_gen += 1;
                    (l.offset, l.reseek_gen)
                });
                let fire = move || {
                    if live(|l| l.reseek_gen) == gen {
                        me.remote(|| me.v.set_time(ticks / TICKS_PER_SECOND));
                    }
                };
                let delay = msg["effectiveAt"].as_f64().unwrap_or(0.0) - offset - now();
                if delay <= 0.0 {
                    fire()
                } else {
                    browser::after(delay as u32, fire)
                }
            }
            "countdown" => {
                let ends = msg["endsAt"].as_f64().unwrap_or(0.0);
                let start = msg["startPositionTicks"].as_f64().unwrap_or(0.0);
                let (offset, gen) = live(|l| {
                    l.countdown_gen += 1;
                    (l.offset, l.countdown_gen)
                });
                self.countdown.set(Some(ends - offset));
                self.remote(|| {
                    if !me.v.paused() {
                        me.v.pause();
                    }
                    me.v.set_time(start / TICKS_PER_SECOND);
                });
                let fire = move || {
                    if live(|l| l.countdown_gen) != gen {
                        return;
                    }
                    me.play_remote();
                    let _ = me.countdown.try_set(None);
                };
                let delay = ends - offset - now();
                if delay <= 0.0 {
                    fire()
                } else {
                    browser::after(delay as u32, fire)
                }
            }
            "waiting" => {
                let names = msg["waitingFor"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|w| w["displayName"].as_str().map(str::to_owned))
                    .collect();
                self.waiting_for.set(names);
            }
            "chat" => {
                if let Ok(c) = serde_json::from_value::<ChatMsg>(msg.clone()) {
                    self.chat.update(|list| {
                        list.push(c);
                        if list.len() > CHAT_CAP {
                            let extra = list.len() - CHAT_CAP;
                            list.drain(..extra);
                        }
                    });
                }
            }
            "chat_backlog" => {
                if let Ok(list) = serde_json::from_value::<Vec<ChatMsg>>(msg["messages"].clone()) {
                    self.chat.set(list);
                }
            }
            "reaction" => {
                let id = live(|l| {
                    l.reaction_seq += 1;
                    l.reaction_seq
                });
                let r = Reaction {
                    id,
                    emoji: msg["emoji"].as_str().unwrap_or_default().to_owned(),
                    from: msg["from"]["displayName"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                };
                self.reactions.update(|list| {
                    list.push(r);
                    if list.len() > REACTION_RENDER_CAP {
                        let extra = list.len() - REACTION_RENDER_CAP;
                        list.drain(..extra);
                    }
                });
                let reactions = self.reactions;
                browser::after(1600, move || {
                    let _ = reactions.try_update(|list| list.retain(|r| r.id != id));
                });
            }
            "pong" => {
                let t = now();
                let client = msg["clientTime"].as_f64().unwrap_or(f64::NAN);
                let server = msg["serverTime"].as_f64().unwrap_or(f64::NAN);
                let rtt = t - client;
                if !rtt.is_finite() || !(0.0..=5000.0).contains(&rtt) || !server.is_finite() {
                    return;
                }
                let sample = server - (client + rtt / 2.0);
                live(|l| {
                    l.attempt = 0;
                    l.offset =
                        (1.0 - CLOCK_OFFSET_EMA_ALPHA) * l.offset + CLOCK_OFFSET_EMA_ALPHA * sample;
                });
            }
            "queue" => {
                if let Ok(items) = serde_json::from_value(msg["items"].clone()) {
                    self.queue.set(items);
                }
            }
            "queue_advance" => {
                live(|l| l.suppress_leave = true);
                if let Ok(items) = serde_json::from_value(msg["items"].clone()) {
                    self.queue.set(items);
                }
                self.on_advance.run((
                    msg["mediaId"].as_str().unwrap_or_default().to_owned(),
                    msg["joinCode"].as_str().unwrap_or_default().to_owned(),
                ));
            }
            "party_ended" => self.end_locally(),
            "member_kicked" => {
                let user = msg["userId"].as_str().unwrap_or_default();
                if user == self.self_user.get_value() {
                    self.end_locally();
                } else {
                    self.members.update(|m| m.retain(|m| m.user_id != user));
                }
            }
            "control_locked" => self.locked.set(msg["locked"].as_bool().unwrap_or(false)),
            "error" => {
                let friendly = match msg["code"].as_str().unwrap_or_default() {
                    "rate_limited" => "Slow down — too many messages.",
                    "not_member" => "You are no longer in this party.",
                    "bad_reaction" => "That reaction could not be sent.",
                    "bad_field" => "Message could not be sent.",
                    _ => return,
                };
                self.last_error.set(Some(friendly.into()));
                let last_error = self.last_error;
                browser::after(4000, move || {
                    let _ = last_error.try_set(None);
                });
            }
            _ => {}
        }
    }
}

/// The sync for whichever party `id` holds; connects when it becomes `Some`, disconnects (with
/// a `leave`, unless the party moved on to the next title) when it goes back to `None` or the
/// player goes away.
pub fn use_party_sync(
    v: V,
    self_user: String,
    media_id: String,
    on_advance: Callback<(String, String)>,
) -> Party {
    let party = Party {
        id: RwSignal::new(None),
        members: RwSignal::new(Vec::new()),
        last_actor: RwSignal::new(None),
        waiting_for: RwSignal::new(Vec::new()),
        chat: RwSignal::new(Vec::new()),
        reactions: RwSignal::new(Vec::new()),
        conn: RwSignal::new("ended"),
        ended: RwSignal::new(false),
        queue: RwSignal::new(Vec::new()),
        locked: RwSignal::new(false),
        countdown: RwSignal::new(None),
        last_error: RwSignal::new(None),
        applying: StoredValue::new(false),
        v,
        media_id: StoredValue::new(media_id),
        self_user: StoredValue::new(self_user),
        on_advance,
    };
    Effect::new(move |_| {
        let id = party.id.get();
        disconnect();
        if let Some(id) = id {
            party.ended.set(false);
            connect(party, id);
        }
    });
    on_cleanup(disconnect);
    party
}

/// Close the socket (saying `leave` first unless the party advanced), stop every timer, and
/// unhook the video listeners.
fn disconnect() {
    #[cfg(feature = "hydrate")]
    {
        let (ws, handlers, party, suppress) = live(|l| {
            l.gen += 1;
            l.closed_by_us = true;
            l.transition_gen += 1;
            l.reseek_gen += 1;
            l.countdown_gen += 1;
            l.ready_gen += 1;
            (
                l.ws.take(),
                std::mem::take(&mut l.handlers),
                l.snapshot.take(),
                l.suppress_leave,
            )
        });
        let _ = party;
        if let Some(ws) = ws {
            let state = ws.ready_state();
            if state == web_sys::WebSocket::OPEN && !suppress {
                if let Some(pid) = PARTY_ID.with(|p| p.borrow_mut().take()) {
                    let _ =
                        ws.send_with_str(&json!({ "type": "leave", "partyId": pid }).to_string());
                }
            }
            if state == web_sys::WebSocket::OPEN || state == web_sys::WebSocket::CONNECTING {
                let _ = ws.close();
            }
            ws.set_onopen(None);
            ws.set_onmessage(None);
            ws.set_onclose(None);
        }
        drop(handlers);
    }
}

/// The video listeners the sync adds, by event name, so a new party can remove them.
#[cfg(feature = "hydrate")]
type VideoHooks = Vec<(&'static str, wasm_bindgen::closure::Closure<dyn FnMut()>)>;

#[cfg(feature = "hydrate")]
thread_local! {
    static PARTY_ID: RefCell<Option<String>> = const { RefCell::new(None) };
    static VIDEO_HOOKS: RefCell<VideoHooks> = const { RefCell::new(Vec::new()) };
}

#[allow(unused_variables)]
fn connect(party: Party, id: String) {
    #[cfg(feature = "hydrate")]
    {
        use wasm_bindgen::{closure::Closure, JsCast};

        PARTY_ID.with(|p| *p.borrow_mut() = Some(id.clone()));
        let gen = live(|l| {
            l.closed_by_us = false;
            l.suppress_leave = false;
            l.attempt = 0;
            l.gen
        });
        party.conn.set("connecting");

        // The player tells the room whether it can play: ready on canplay/playing, not on
        // waiting/stalled; the end of the title asks the room to move to the next queued one.
        if let Some(el) = party.v.el() {
            VIDEO_HOOKS.with(|hooks| {
                for (name, cb) in hooks.borrow_mut().drain(..) {
                    let _ =
                        el.remove_event_listener_with_callback(name, cb.as_ref().unchecked_ref());
                }
            });
            let hook = |name: &'static str, f: Box<dyn FnMut()>| {
                let cb = Closure::<dyn FnMut()>::new(f);
                let _ = el.add_event_listener_with_callback(name, cb.as_ref().unchecked_ref());
                VIDEO_HOOKS.with(|h| h.borrow_mut().push((name, cb)));
            };
            hook(
                "canplay",
                Box::new(move || {
                    if live(|l| std::mem::take(&mut l.post_join_reseek)) {
                        if let Some(t) = party.live_target_seconds() {
                            party.remote(|| party.v.set_time(t));
                        }
                    }
                    party.report_ready(true);
                }),
            );
            hook("playing", Box::new(move || party.report_ready(true)));
            hook("waiting", Box::new(move || party.report_ready(false)));
            hook("stalled", Box::new(move || party.report_ready(false)));
            hook("ended", Box::new(move || party.play_next()));
        }
        open_socket(party, id, gen);
    }
}

#[cfg(feature = "hydrate")]
fn socket_url() -> Option<String> {
    let loc = web_sys::window()?.location();
    let scheme = if loc.protocol().ok()? == "https:" {
        "wss:"
    } else {
        "ws:"
    };
    Some(format!("{scheme}//{}/api/party/ws", loc.host().ok()?))
}

#[cfg(feature = "hydrate")]
fn open_socket(party: Party, id: String, gen: u64) {
    use wasm_bindgen::{closure::Closure, JsCast};

    if live(|l| l.gen) != gen {
        return;
    }
    let Some(url) = socket_url() else { return };
    party.conn.set(if live(|l| l.attempt) == 0 {
        "connecting"
    } else {
        "reconnecting"
    });
    let Ok(ws) = web_sys::WebSocket::new(&url) else {
        schedule_reconnect(party, id, gen);
        return;
    };
    let (id_open, id_close) = (id.clone(), id.clone());
    let on_open = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
        if live(|l| l.gen) != gen {
            return;
        }
        live(|l| {
            l.last_join_at = now();
            l.last_ready = None;
            l.post_join_reseek = true;
        });
        let attempt_gen = live(|l| l.gen);
        browser::after(3000, move || {
            if live(|l| l.gen) == attempt_gen {
                live(|l| l.attempt = 0);
            }
        });
        let _ = party.conn.try_set("connected");
        party.send(json!({ "type": "join", "partyId": id_open }));
        party.send(json!({ "type": "ping", "partyId": id_open, "clientTime": now() }));
        start_timers(party, id_open.clone(), gen);
    });
    let on_message = Closure::<dyn FnMut(web_sys::Event)>::new(move |e: web_sys::Event| {
        if live(|l| l.gen) != gen {
            return;
        }
        if let Some(text) = e
            .dyn_ref::<web_sys::MessageEvent>()
            .and_then(|m| m.data().as_string())
        {
            party.handle(&text);
        }
    });
    let on_close = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
        if live(|l| l.gen) != gen {
            return;
        }
        live(|l| l.ws = None);
        if live(|l| l.closed_by_us) {
            let _ = party.conn.try_set("ended");
            return;
        }
        schedule_reconnect(party, id_close.clone(), gen);
    });
    ws.set_onopen(Some(on_open.as_ref().unchecked_ref()));
    ws.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
    ws.set_onclose(Some(on_close.as_ref().unchecked_ref()));
    live(|l| {
        l.ws = Some(ws);
        l.handlers.extend([on_open, on_message, on_close]);
    });
}

#[cfg(feature = "hydrate")]
fn schedule_reconnect(party: Party, id: String, gen: u64) {
    if live(|l| l.gen != gen || l.closed_by_us) {
        return;
    }
    let _ = party.conn.try_set("reconnecting");
    let delay = live(|l| {
        let d = RECONNECT_BACKOFF_MS[l.attempt.min(RECONNECT_BACKOFF_MS.len() - 1)];
        l.attempt += 1;
        d
    });
    browser::after(delay, move || open_socket(party, id, gen));
}

/// Heartbeats (position, and putting the rate back once a nudge has done its job) and pings
/// (the clock offset) every five seconds while this connection lives.
#[cfg(feature = "hydrate")]
fn start_timers(party: Party, id: String, gen: u64) {
    let id2 = id.clone();
    leptos::task::spawn_local(async move {
        loop {
            browser::sleep(HEARTBEAT_INTERVAL_MS).await;
            let open = live(|l| {
                l.gen == gen
                    && l.ws
                        .as_ref()
                        .is_some_and(|w| w.ready_state() == web_sys::WebSocket::OPEN)
            });
            if !open {
                return;
            }
            let v = party.v;
            let auth = live(|l| l.authoritative_rate);
            if let Some(target) = party.live_target_seconds() {
                if v.rate() != auth && (v.time() - target).abs() < SEEK_DEADBAND_S {
                    party.remote(|| v.set_rate(auth));
                }
            }
            party.send(json!({ "type": "heartbeat", "partyId": id, "positionTicks": (v.time() * TICKS_PER_SECOND).round() as i64, "playbackRate": auth, "clientTime": now() }));
        }
    });
    leptos::task::spawn_local(async move {
        loop {
            browser::sleep(PING_INTERVAL_MS).await;
            let open = live(|l| {
                l.gen == gen
                    && l.ws
                        .as_ref()
                        .is_some_and(|w| w.ready_state() == web_sys::WebSocket::OPEN)
            });
            if !open {
                return;
            }
            party.send(json!({ "type": "ping", "partyId": id2, "clientTime": now() }));
        }
    });
}

// ---------------------------------------------------------------------------
// Components
// ---------------------------------------------------------------------------

/// "Watch party": create one for this title and hand its id, code and host to the player.
#[component]
pub fn StartPartyButton(
    item_id: String,
    self_user: String,
    on_started: Callback<(String, String, String)>,
) -> impl IntoView {
    let loading = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let item = StoredValue::new(item_id);
    let me = StoredValue::new(self_user);
    let start = move || {
        loading.set(true);
        error.set(None);
        leptos::task::spawn_local(async move {
            match api::post::<Value>("/api/party", json!({ "mediaId": item.get_value() })).await {
                Ok(d) => on_started.run((
                    d["partyId"].as_str().unwrap_or_default().to_owned(),
                    d["joinCode"].as_str().unwrap_or_default().to_owned(),
                    me.get_value(),
                )),
                Err(e) => error.set(Some(if e.message.is_empty() {
                    "Could not start party".into()
                } else {
                    e.message
                })),
            }
            let _ = loading.try_set(false);
        });
    };
    view! {
        <div class="flex flex-col items-end gap-1">
            <button
                type="button"
                on:click=move |_| start()
                disabled=move || loading.get()
                class="flex items-center gap-1.5 rounded-md bg-zinc-800/80 px-3 py-1.5 text-sm text-white transition-colors hover:bg-zinc-700 disabled:opacity-60"
                aria-label="Start watch party"
            >
                {move || if loading.get() { icons::loader2("h-4 w-4 animate-spin").into_any() } else { icons::users("h-4 w-4").into_any() }}"Watch party"
            </button>
            {move || error.get().map(|e| view! { <p class="text-[11px] text-red-400">{e}</p> })}
        </div>
    }
}

#[component]
pub fn ReactionBar(party: Party) -> impl IntoView {
    view! {
        <div class="flex items-center gap-0.5">
            {ALLOWED_REACTIONS.into_iter().map(|emoji| view! {
                <button type="button" on:click=move |_| party.send_reaction(emoji) class="rounded p-1 text-lg leading-none transition-transform hover:scale-125 hover:bg-white/10 active:scale-95" aria-label=format!("React {emoji}")>{emoji}</button>
            }).collect_view()}
        </div>
    }
}

#[component]
pub fn ReactionOverlay(party: Party) -> impl IntoView {
    view! {
        <div class="pointer-events-none absolute bottom-24 right-6 z-30 flex flex-col-reverse items-center gap-1">
            <style>"@keyframes party-react-float { 0% { opacity: 0; transform: translateY(8px) scale(0.7); } 15% { opacity: 0.85; transform: translateY(0) scale(1); } 70% { opacity: 0.7; transform: translateY(-32px) scale(1); } 100% { opacity: 0; transform: translateY(-56px) scale(0.9); } }"</style>
            <For each=move || party.reactions.get() key=|r| r.id let:r>
                <div title=r.from.clone() class="select-none text-3xl drop-shadow-lg" style="animation: party-react-float 1600ms ease-out forwards">{r.emoji.clone()}</div>
            </For>
        </div>
    }
}

/// The big 5-4-3-2-1-Go before a synchronized start.
#[component]
pub fn CountdownOverlay(ends_at: f64) -> impl IntoView {
    let remaining = RwSignal::new(None::<i64>);
    let alive = StoredValue::new(true);
    on_cleanup(move || alive.set_value(false));
    Effect::new(move |done: Option<()>| {
        if done.is_some() {
            return;
        }
        leptos::task::spawn_local(async move {
            loop {
                let left = ends_at - now();
                if remaining
                    .try_set(Some(if left <= 0.0 {
                        0
                    } else {
                        (left / 1000.0).ceil() as i64
                    }))
                    .is_some()
                {
                    return;
                }
                browser::sleep(100).await;
                if !alive.try_get_value().unwrap_or(false) {
                    return;
                }
            }
        });
    });
    let label = move || match remaining.get() {
        None => String::new(),
        Some(0) => "Go!".into(),
        Some(n) => n.to_string(),
    };
    view! {
        <div class="pointer-events-none absolute inset-0 z-40 flex flex-col items-center justify-center bg-black/70 backdrop-blur-sm">
            <style>"@keyframes party-countdown-pop { 0% { opacity: 0; transform: scale(0.6); } 25% { opacity: 1; transform: scale(1.15); } 60% { opacity: 1; transform: scale(1); } 100% { opacity: 0.85; transform: scale(0.95); } } @media (prefers-reduced-motion: reduce) { .party-pop { animation: none !important; } }"</style>
            <p class="mb-4 text-sm font-medium uppercase tracking-widest text-zinc-300">"Starting together…"</p>
            {move || {
                let l = label();
                view! { <div class="party-pop select-none text-[8rem] font-bold leading-none text-white drop-shadow-2xl tabular-nums sm:text-[12rem]" style="animation: party-countdown-pop 1000ms ease-out forwards" aria-live="assertive">{l}</div> }
            }}
        </div>
    }
}

fn relative(ts: i64) -> String {
    let diff = crate::ui::now_ms() - ts;
    if diff < 60_000 {
        "now".into()
    } else if diff < 3_600_000 {
        format!("{}m", diff / 60_000)
    } else if diff < 86_400_000 {
        format!("{}h", diff / 3_600_000)
    } else {
        crate::ui::local_date(ts)
    }
}

#[component]
pub fn ChatPanel(party: Party) -> impl IntoView {
    let text = RwSignal::new(String::new());
    let at_bottom = RwSignal::new(true);
    let scroller = NodeRef::<leptos::html::Div>::new();
    let me = party.self_user;
    // A new message scrolls the list down only for a viewer already at (near) the bottom.
    #[cfg(feature = "hydrate")]
    fn near_bottom(el: &web_sys::HtmlElement) -> bool {
        f64::from(el.scroll_height() - el.scroll_top() - el.client_height()) < 60.0
    }
    Effect::new(move |_| {
        party.chat.with(|_| ());
        #[cfg(feature = "hydrate")]
        browser::after(0, move || {
            if let Some(el) = scroller.get_untracked() {
                if near_bottom(&el) {
                    el.set_scroll_top(el.scroll_height());
                }
            }
        });
    });
    let submit = move || {
        let t: String = text
            .get_untracked()
            .trim()
            .chars()
            .take(MAX_CHAT_LENGTH)
            .collect();
        if t.is_empty() {
            return;
        }
        party.send_chat(&t);
        text.set(String::new());
    };
    view! {
        <div class="relative flex min-h-0 flex-1 flex-col border-t border-zinc-800">
            <p class="px-3 pt-2 text-[10px] uppercase tracking-wide text-zinc-500">"Chat"</p>
            <div
                node_ref=scroller
                on:scroll=move |_| {
                    #[cfg(feature = "hydrate")]
                    if let Some(el) = scroller.get_untracked() {
                        at_bottom.set(near_bottom(&el));
                    }
                }
                class="min-h-0 flex-1 space-y-1.5 overflow-y-auto px-3 py-2"
            >
                <Show when=move || party.chat.with(Vec::is_empty)>
                    <p class="text-[11px] text-zinc-600">"No messages yet. Say hi."</p>
                </Show>
                <For each=move || party.chat.get() key=|m| m.id.clone() let:m>
                    {
                        let mine = m.from.user_id == me.get_value();
                        view! {
                            <div class=if mine { "flex flex-col items-end" } else { "flex flex-col items-start" }>
                                <div class="flex items-baseline gap-1.5">
                                    <span class=if mine { "text-[11px] font-medium text-sky-300" } else { "text-[11px] font-medium text-zinc-300" }>{if mine { "You".to_owned() } else { m.from.display_name.clone() }}</span>
                                    <span class="text-[10px] text-zinc-600">{relative(m.ts)}</span>
                                </div>
                                <div class=if mine { "max-w-[85%] rounded-lg px-2 py-1 text-sm bg-sky-900/60 text-sky-50" } else { "max-w-[85%] rounded-lg px-2 py-1 text-sm bg-zinc-800 text-zinc-100" }>{m.text.clone()}</div>
                            </div>
                        }
                    }
                </For>
            </div>
            <Show when=move || !at_bottom.get() && party.chat.with(|c| !c.is_empty())>
                <button
                    type="button"
                    on:click=move |_| {
                        #[cfg(feature = "hydrate")]
                        if let Some(el) = scroller.get_untracked() {
                            el.set_scroll_top(el.scroll_height());
                        }
                        at_bottom.set(true);
                    }
                    class="absolute bottom-14 left-1/2 flex -translate-x-1/2 items-center gap-1 rounded-full bg-sky-700 px-2.5 py-1 text-[11px] text-white shadow-lg transition-colors hover:bg-sky-600"
                >{icons::arrow_down("h-3 w-3")}"Latest"</button>
            </Show>
            {move || party.last_error.get().map(|e| view! { <p class="border-t border-zinc-800 px-3 py-1 text-[11px] text-amber-400" role="status">{e}</p> })}
            <div class="flex items-center gap-1.5 border-t border-zinc-800 p-2">
                <input
                    bind:value=text
                    on:keydown=move |e| {
                        if e.key() == "Enter" && !e.shift_key() {
                            e.prevent_default();
                            submit();
                        }
                    }
                    placeholder="Message…"
                    maxlength=MAX_CHAT_LENGTH.to_string()
                    class="min-w-0 flex-1 rounded-md bg-zinc-800 px-2.5 py-1.5 text-sm text-zinc-100 placeholder-zinc-500 outline-none focus:ring-1 focus:ring-sky-600"
                />
                <button type="button" on:click=move |_| submit() class="rounded-md bg-sky-700 p-1.5 text-white transition-colors hover:bg-sky-600" aria-label="Send message">{icons::send("h-4 w-4")}</button>
            </div>
        </div>
    }
}

/// "Add to queue…": library search (films and episodes, not whole series).
#[component]
fn QueueAdder(party: Party) -> impl IntoView {
    let q = RwSignal::new(String::new());
    let hits = RwSignal::new(Vec::<Value>::new());
    let loading = RwSignal::new(false);
    let open = RwSignal::new(false);
    let gen = StoredValue::new(0u64);
    Effect::new(move |_| {
        let term = q.get().trim().to_owned();
        let my = gen.try_update_value(|g| {
            *g += 1;
            *g
        });
        if term.is_empty() {
            hits.set(Vec::new());
            loading.set(false);
            return;
        }
        browser::after(300, move || {
            if gen.try_get_value() != my {
                return;
            }
            let _ = loading.try_set(true);
            leptos::task::spawn_local(async move {
                let list = api::get::<Value>(&format!(
                    "/api/media/items?q={}&limit=12",
                    crate::ui::enc(&term)
                ))
                .await
                .ok()
                .and_then(|v| v.as_array().cloned())
                .unwrap_or_default();
                if gen.try_get_value() == my {
                    let _ = hits.try_set(
                        list.into_iter()
                            .filter(|h| h["type"].as_str() != Some("series"))
                            .collect(),
                    );
                    let _ = loading.try_set(false);
                }
            });
        });
    });
    view! {
        <div class="flex flex-col gap-1">
            <div class="flex items-center gap-1.5 rounded-md bg-zinc-800 px-2 py-1.5">
                {icons::search("h-3.5 w-3.5 shrink-0 text-zinc-500")}
                <input
                    prop:value=move || q.get()
                    on:input=move |ev| {
                        q.set(event_target_value(&ev));
                        open.set(true);
                    }
                    on:focus=move |_| open.set(true)
                    placeholder="Add to queue…"
                    class="w-full bg-transparent text-xs text-zinc-200 outline-none placeholder:text-zinc-500"
                />
                <Show when=move || loading.get()>{icons::loader2("h-3.5 w-3.5 shrink-0 animate-spin text-zinc-500")}</Show>
            </div>
            <Show when=move || open.get() && hits.with(|h| !h.is_empty())>
                <div class="max-h-44 overflow-y-auto rounded-md border border-zinc-800 bg-zinc-900">
                    {move || hits.get().into_iter().map(|h| {
                        let id = h["id"].as_str().unwrap_or_default().to_owned();
                        let title = h["title"].as_str().unwrap_or_default().to_owned();
                        let year = h["year"].as_i64();
                        let t2 = title.clone();
                        view! {
                            <button
                                type="button"
                                on:click=move |_| {
                                    party.add_to_queue(&id, &t2);
                                    q.set(String::new());
                                    hits.set(Vec::new());
                                    open.set(false);
                                }
                                class="flex w-full items-center gap-2 px-2 py-1.5 text-left text-xs text-zinc-200 hover:bg-zinc-800"
                            >
                                {icons::plus("h-3 w-3 shrink-0 text-emerald-400")}
                                <span class="line-clamp-1">{title.clone()}</span>
                                {year.map(|y| view! { <span class="ml-auto shrink-0 text-zinc-500">{y}</span> })}
                            </button>
                        }
                    }).collect_view()}
                </div>
            </Show>
        </div>
    }
}

/// The party side panel: code and invite link, connection, who did what, who is buffering,
/// members (ready, host, kick), the start countdown, the queue, the control lock, leave and end.
#[component]
pub fn PartyPanel(
    party: Party,
    join_code: Signal<String>,
    host: Signal<Option<String>>,
    on_leave: Callback<()>,
    on_end: Callback<()>,
) -> impl IntoView {
    let copied = RwSignal::new(false);
    let copy_failed = RwSignal::new(false);
    let me = party.self_user;
    let is_host = move || host.get().is_some_and(|h| h == me.get_value());
    let join_url = move || {
        #[cfg(feature = "hydrate")]
        let origin = web_sys::window()
            .and_then(|w| w.location().origin().ok())
            .unwrap_or_default();
        #[cfg(not(feature = "hydrate"))]
        let origin = String::new();
        format!("{origin}/join?code={}", join_code.get())
    };
    let copy = move || {
        let url = join_url();
        leptos::task::spawn_local(async move {
            if browser::copy_text(&url).await {
                copy_failed.set(false);
                copied.set(true);
                browser::after(1500, move || {
                    let _ = copied.try_set(false);
                });
            } else {
                copied.set(false);
                copy_failed.set(true);
                browser::after(4000, move || {
                    let _ = copy_failed.try_set(false);
                });
            }
        });
    };
    let connected_members = move || {
        party.members.with(|m| {
            m.iter()
                .filter(|m| m.connection_state != "grace")
                .cloned()
                .collect::<Vec<_>>()
        })
    };
    let small_btn =
        "flex items-center justify-center gap-1.5 rounded-md px-3 py-1.5 text-xs transition-colors";
    view! {
        <div class="flex flex-col gap-3 p-3 text-zinc-200 overflow-y-auto">
            <div class="flex items-center justify-between">
                <div>
                    <p class="text-[10px] uppercase tracking-wide text-zinc-500">"Watch party"</p>
                    <p class="font-mono text-lg font-semibold tracking-widest text-white">{move || join_code.get()}</p>
                </div>
                <button type="button" on:click=move |_| copy() class="flex items-center gap-1 rounded-md bg-zinc-800 px-2 py-1.5 text-xs text-zinc-200 transition-colors hover:bg-zinc-700">
                    {move || if copy_failed.get() { icons::alert_circle("h-3.5 w-3.5 text-red-400").into_any() } else if copied.get() { icons::check("h-3.5 w-3.5 text-emerald-400").into_any() } else { icons::copy("h-3.5 w-3.5").into_any() }}
                    {move || if copy_failed.get() { "Copy failed" } else if copied.get() { "Copied" } else { "Copy link" }}
                </button>
            </div>
            <Show when=move || copy_failed.get()>
                <div class="flex flex-col gap-1">
                    <p class="text-[10px] text-red-300">"Couldn’t copy automatically — select and copy:"</p>
                    <input type="text" readonly prop:value=join_url on:focus=move |e| {
                        #[cfg(feature = "hydrate")]
                        {
                            use wasm_bindgen::JsCast;
                            if let Some(i) = e.target().and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok()) {
                                i.select();
                            }
                        }
                        let _ = &e;
                    } class="w-full select-all rounded-md bg-zinc-800 px-2 py-1 font-mono text-[11px] text-zinc-200 outline-none focus:ring-1 focus:ring-sky-600" />
                </div>
            </Show>
            <div class="flex items-center gap-1.5 text-[11px]">
                <span class=move || format!("h-1.5 w-1.5 rounded-full {}", match party.conn.get() { "connected" => "bg-emerald-400", "ended" => "bg-red-500", _ => "bg-amber-400 animate-pulse" })></span>
                <span class="text-zinc-400">{move || match party.conn.get() { "connected" => "Connected", "reconnecting" => "Reconnecting…", "ended" => "Party ended", _ => "Connecting…" }}</span>
            </div>
            {move || party.last_actor.get().map(|a| view! {
                <p class="text-[11px] text-zinc-400"><span class="font-medium text-zinc-200">{a.display_name.clone()}</span>" "{match a.action.as_str() { "play" => "started playback", "pause" => "paused", _ => "skipped" }}</p>
            })}
            <Show when=move || party.waiting_for.with(|w| !w.is_empty())>
                <p class="flex items-center gap-1.5 text-[11px] text-amber-300">{icons::loader2("h-3 w-3 animate-spin")}{move || format!("Waiting for {} to buffer…", party.waiting_for.get().join(", "))}</p>
            </Show>
            <Show when=move || party.locked.get() && !is_host()>
                <div class="flex items-center gap-1.5 rounded-md bg-amber-950/60 px-2 py-1.5 text-[11px] text-amber-300">{icons::lock("h-3 w-3 shrink-0")}"Host has locked playback controls"</div>
            </Show>
            <div class="flex flex-col gap-1">
                <p class="text-[10px] uppercase tracking-wide text-zinc-500">{move || format!("Members ({})", party.members.with(Vec::len))}</p>
                {move || party.members.get().into_iter().map(|m| {
                    let grace = m.connection_state == "grace";
                    let uid = m.user_id.clone();
                    let name = m.display_name.clone();
                    let mine = m.user_id == me.get_value();
                    let host_id = host.get();
                    let is_member_host = host_id.as_deref() == Some(m.user_id.as_str());
                    let can_kick = is_host() && !mine && !is_member_host;
                    view! {
                        <div class="flex items-center gap-2 text-sm">
                            <span class=format!("h-2 w-2 shrink-0 rounded-full {}", if grace { "bg-zinc-600" } else if m.ready { "bg-emerald-400" } else { "bg-amber-400 animate-pulse" }) title=if grace { "Reconnecting" } else if m.ready { "Ready" } else { "Buffering" }></span>
                            <span class=if grace { "text-zinc-500" } else { "text-zinc-200" }>{name.clone()}{mine.then_some(" (you)")}</span>
                            {if m.user_ready { icons::circle_check("h-3.5 w-3.5 text-emerald-400").into_any() } else { icons::circle_dashed("h-3.5 w-3.5 text-zinc-600").into_any() }}
                            {is_member_host.then(|| icons::crown("h-3 w-3 text-amber-400"))}
                            {can_kick.then(|| view! {
                                <button type="button" on:click=move |_| party.kick(&uid) class="ml-auto shrink-0 text-zinc-600 hover:text-red-400" aria-label=format!("Kick {name}") title=format!("Kick {name}")>{icons::user_x("h-3.5 w-3.5")}</button>
                            })}
                        </div>
                    }
                }).collect_view()}
            </div>
            <div class="flex flex-col gap-2 border-t border-zinc-800 pt-2">
                <button
                    type="button"
                    on:click=move |_| party.set_user_ready(!party.user_ready())
                    class=move || format!("{small_btn} {}", if party.user_ready() { "bg-emerald-900/60 text-emerald-200 hover:bg-emerald-900" } else { "bg-zinc-800 text-zinc-200 hover:bg-zinc-700" })
                >
                    {move || if party.user_ready() { view! { {icons::circle_check("h-3.5 w-3.5")}"Ready ✓" }.into_any() } else { view! { {icons::circle_dashed("h-3.5 w-3.5")}"Ready" }.into_any() }}
                </button>
                <Show when=is_host>
                    <button type="button" on:click=move |_| party.start_countdown() class="flex items-center justify-center gap-1.5 rounded-md bg-sky-600 px-3 py-2 text-sm font-medium text-white transition-colors hover:bg-sky-500">
                        {icons::rocket("h-4 w-4")}
                        {move || { let c = connected_members(); format!("Let's start the party ({}/{} ready)", c.iter().filter(|m| m.user_ready).count(), c.len()) }}
                    </button>
                </Show>
            </div>
            <div class="flex flex-col gap-1.5 border-t border-zinc-800 pt-2">
                <div class="flex items-center justify-between">
                    <p class="text-[10px] uppercase tracking-wide text-zinc-500">{move || format!("Up next ({})", party.queue.with(Vec::len))}</p>
                    <Show when=move || party.queue.with(|q| !q.is_empty())>
                        <button type="button" on:click=move |_| party.play_next() class="flex items-center gap-1 rounded bg-zinc-800 px-1.5 py-0.5 text-[11px] text-zinc-200 hover:bg-zinc-700" title="Skip to the next queued item now">{icons::skip_forward("h-3 w-3")}" Play next"</button>
                    </Show>
                </div>
                {move || {
                    let items = party.queue.get();
                    if items.is_empty() {
                        return view! { <p class="text-[11px] text-zinc-500">"Nothing queued. When this ends, the party stops."</p> }.into_any();
                    }
                    let last = items.len() - 1;
                    view! {
                        <ol class="flex flex-col gap-1">
                            {items.into_iter().enumerate().map(|(i, item)| {
                                let (a, b, c) = (item.id.clone(), item.id.clone(), item.id.clone());
                                let t = item.title.clone();
                                view! {
                                    <li class="flex items-center gap-2 rounded-md bg-zinc-800/50 px-2 py-1 text-xs">
                                        <span class="w-4 shrink-0 text-right text-zinc-500">{i + 1}</span>
                                        <span class="line-clamp-1 flex-1 text-zinc-200" title=t.clone()>{t.clone()}</span>
                                        <button type="button" on:click=move |_| party.reorder_queue(&a, i.saturating_sub(1)) disabled=i == 0 class="shrink-0 text-zinc-600 hover:text-zinc-200 disabled:opacity-30" aria-label=format!("Move {t} up")>{icons::chevron_up("h-3.5 w-3.5")}</button>
                                        <button type="button" on:click=move |_| party.reorder_queue(&b, i + 1) disabled=i == last class="shrink-0 text-zinc-600 hover:text-zinc-200 disabled:opacity-30" aria-label=format!("Move {} down", item.title)>{icons::chevron_down("h-3.5 w-3.5")}</button>
                                        <button type="button" on:click=move |_| party.remove_from_queue(&c) class="shrink-0 text-zinc-600 hover:text-red-400" aria-label=format!("Remove {} from queue", item.title)>{icons::trash2("h-3.5 w-3.5")}</button>
                                    </li>
                                }
                            }).collect_view()}
                        </ol>
                    }.into_any()
                }}
                <QueueAdder party=party />
            </div>
            <div class="mt-1 flex flex-col gap-2">
                <Show when=is_host>
                    <button
                        type="button"
                        on:click=move |_| party.set_locked(!party.locked.get_untracked())
                        class=move || format!("{small_btn} {}", if party.locked.get() { "bg-amber-900/60 text-amber-200 hover:bg-amber-900" } else { "bg-zinc-800 text-zinc-200 hover:bg-zinc-700" })
                    >
                        {move || if party.locked.get() { view! { {icons::lock("h-3.5 w-3.5")}"Controls locked to you" }.into_any() } else { view! { {icons::unlock("h-3.5 w-3.5")}"Lock controls to me" }.into_any() }}
                    </button>
                </Show>
                <button type="button" on:click=move |_| on_leave.run(()) class=format!("{small_btn} bg-zinc-800 text-zinc-200 hover:bg-zinc-700")>{icons::log_out("h-3.5 w-3.5")}"Leave party"</button>
                <Show when=is_host>
                    <button type="button" on:click=move |_| on_end.run(()) class=format!("{small_btn} bg-red-900/60 text-red-200 hover:bg-red-900")>{icons::x("h-3.5 w-3.5")}"End party for everyone"</button>
                </Show>
            </div>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extrapolation_and_nudges() {
        assert_eq!(extrapolate(100.0, true, 1.0, 0.0, 5000.0), 100.0);
        assert_eq!(extrapolate(0.0, false, 1.0, 0.0, 1000.0), 10_000_000.0);
        // Behind the room speeds up, ahead slows down, capped at ±10%.
        assert!(nudge_rate(-0.5) > 1.0);
        assert!(nudge_rate(0.5) < 1.0);
        assert!((nudge_rate(-5.0) - 1.1).abs() < 1e-9);
        assert!((nudge_rate(5.0) - 0.9).abs() < 1e-9);
        assert!((nudge_rate(0.25) - 1.0).abs() < 1e-9);
    }
}
