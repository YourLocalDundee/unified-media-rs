//! The session lifecycle.
//!
//! Three clocks run on a session, and they answer different questions:
//!
//! * **A 30-day rolling TTL.** Every request pushes `expires_at` out again, so a session dies of
//!   disuse rather than of age.
//! * **A 24-hour rotation.** The id is replaced and a new cookie issued, which bounds how long a
//!   stolen cookie stays worth having.
//! * **A 90-day absolute ceiling**, measured from when the session was first created and not
//!   moved by anything, so continuous use cannot hold one open forever.
//!
//! ## Where this differs from the reference, on purpose
//!
//! In the reference the third clock does not work. Rotation writes `created_at = now`, and the
//! absolute check is `now - created_at > 90 days`, so on an active session `created_at` is never
//! more than about 24 hours old and the branch is unreachable; an idle session hits the 30-day
//! `expires_at` first. Its own comments claim both that the ceiling holds "regardless of
//! continuous activity" and that "created_at is also reset so the absolute TTL clock restarts
//! from this rotation" — the second is what the code does and it is what makes the first false.
//!
//! Here `created_at` is immutable and rotation records `rotated_at` instead, so the ceiling is
//! measured from the real beginning and actually fires. A faithfully reproduced bug is a choice
//! rather than an obligation, and this one silently removes a bound the reference believes it
//! has.
//!
//! ## Cookie mutation
//!
//! The reference wraps every cookie write in a try/catch because Next.js throws when a Server
//! Component renders one, which forces it to order the cookie set before the database update and
//! to skip rotation entirely on some requests. None of that applies here: a handler returns a
//! response and the response carries whatever cookies it likes, so the sequence is just
//! "rotate, then tell the caller what to set".

use std::time::Duration;

use rand::Rng;
use sqlx::SqlitePool;
use um_db::error::Result;

use crate::device_name;

/// Rolling window. Every request extends it.
pub const SESSION_TTL: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// How long an id is used before it is replaced.
pub const ROTATION_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

/// How long the id a session had before rotating keeps resolving. A page sends several requests
/// at once; without this, the ones still carrying the old id were answered with "clear the
/// cookie", and if one of those landed after the rotation's "set the new cookie" the browser was
/// signed out, about once a day on every device.
pub const ROTATION_GRACE: Duration = Duration::from_secs(60);
/// Ceiling from first creation, regardless of activity.
pub const ABSOLUTE_TTL: Duration = Duration::from_secs(90 * 24 * 60 * 60);

/// Session ids are drawn from this. 62 characters, so 32 of them is a little under 191 bits.
const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
const ID_LEN: usize = 32;

/// Who is making a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionData {
    pub user_id: String,
    pub username: String,
    pub display_name: Option<String>,
    pub role: String,
    pub session_id: String,
    /// Set when the account holds a handover credential — an admin-set password or a generated
    /// one — and has to choose its own before doing anything else.
    pub force_pw_change: bool,
}

impl SessionData {
    pub fn is_admin(&self) -> bool {
        self.role == "admin"
    }
}

/// What the response has to do about the session cookie.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CookieAction {
    /// Rotation issued a new id.
    Set(String),
    /// The cookie named a session that no longer resolves; do not leave it in place to be
    /// presented again.
    Clear,
}

/// The result of resolving whatever cookie a request carried.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Outcome {
    pub session: Option<SessionData>,
    pub cookie: Option<CookieAction>,
}

/// What the clocks say about a session, before any I/O.
///
/// Split out so the rules can be tested without a database — the same shape every other risky
/// decision in this workspace uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Past the absolute ceiling. Delete it and refuse.
    Expired,
    /// Past the rotation interval. Issue a new id.
    Rotate,
    /// Current. Record that it was used.
    Current,
}

/// Decide from the two timestamps that matter.
///
/// `rotated_at` is when the id was last replaced, falling back to `created_at` for a session that
/// has not rotated yet.
pub fn decide(created_at: i64, rotated_at: Option<i64>, now: i64) -> Decision {
    let age = now.saturating_sub(created_at);
    if age > ABSOLUTE_TTL.as_millis() as i64 {
        return Decision::Expired;
    }
    let since_rotation = now.saturating_sub(rotated_at.unwrap_or(created_at));
    if since_rotation > ROTATION_INTERVAL.as_millis() as i64 {
        return Decision::Rotate;
    }
    Decision::Current
}

/// A new session id.
///
/// Unbiased, where the reference takes a random byte modulo 62 and accepts the small skew that
/// leaves. The difference does not matter at this length; not having to reason about it does.
pub fn make_id() -> String {
    let mut rng = rand::rng();
    (0..ID_LEN)
        .map(|_| ALPHABET[rng.random_range(0..ALPHABET.len())] as char)
        .collect()
}

/// Resolve a session id to its owner, applying the clocks.
///
/// Returns `Outcome::default()` — no session, no cookie instruction — when `session_id` is
/// `None`, so a caller can hand this whatever the request had without branching first.
pub async fn resolve(pool: &SqlitePool, session_id: Option<&str>, now: i64) -> Result<Outcome> {
    let id = match session_id {
        Some(id) if !id.is_empty() => id,
        _ => return Ok(Outcome::default()),
    };

    // One read answers both "is this session live" and "is the account still active", so a
    // suspended account cannot keep riding a session that was minted before the suspension.
    let row = match um_db::queries::users::session_with_user(pool, id, now).await? {
        Some(row) => row,
        None => {
            // An id replaced moments ago by a rotation: still good, and the caller is told the
            // new id so the browser ends up holding it whichever response lands last.
            let since = now - ROTATION_GRACE.as_millis() as i64;
            if let Some(row) =
                um_db::queries::users::session_by_previous_id(pool, id, now, since).await?
            {
                let new_id = row.session_id.clone();
                return Ok(Outcome {
                    session: Some(SessionData {
                        user_id: row.user_id,
                        username: row.username,
                        display_name: row.display_name,
                        role: row.role,
                        session_id: row.session_id,
                        force_pw_change: row.force_pw_change.unwrap_or(0) == 1,
                    }),
                    cookie: Some(CookieAction::Set(new_id)),
                });
            }
            return Ok(Outcome {
                session: None,
                cookie: Some(CookieAction::Clear),
            });
        }
    };

    let session = SessionData {
        user_id: row.user_id,
        username: row.username,
        display_name: row.display_name,
        role: row.role,
        session_id: row.session_id,
        force_pw_change: row.force_pw_change.unwrap_or(0) == 1,
    };

    match decide(row.created_at, row.rotated_at, now) {
        Decision::Expired => {
            um_db::writes::sessions::delete(pool, &session.session_id).await?;
            Ok(Outcome {
                session: None,
                cookie: Some(CookieAction::Clear),
            })
        }
        Decision::Rotate => {
            let new_id = make_id();
            let expires_at = now + SESSION_TTL.as_millis() as i64;
            um_db::writes::sessions::rotate(pool, &session.session_id, &new_id, now, expires_at)
                .await?;
            Ok(Outcome {
                session: Some(SessionData {
                    session_id: new_id.clone(),
                    ..session
                }),
                cookie: Some(CookieAction::Set(new_id)),
            })
        }
        Decision::Current => {
            // `last_seen` and the rolling expiry are telemetry and convenience, not
            // authorization — the session is already known good. A service that opened the
            // database read-only can still authenticate; it just does not get to record the
            // visit. Failing the request over that would be the wrong trade.
            if let Err(error) = um_db::writes::sessions::touch(
                pool,
                &session.session_id,
                now,
                now + SESSION_TTL.as_millis() as i64,
            )
            .await
            {
                tracing::debug!(%error, "could not record session activity");
            }
            Ok(Outcome {
                session: Some(session),
                cookie: None,
            })
        }
    }
}

/// Mint a session for a user who has just proved who they are.
pub async fn create(
    pool: &SqlitePool,
    user_id: &str,
    ip: Option<&str>,
    user_agent: Option<&str>,
    now: i64,
) -> Result<String> {
    let id = make_id();
    um_db::writes::sessions::insert(
        pool,
        &id,
        user_id,
        ip,
        user_agent,
        &device_name::from_user_agent(user_agent),
        now,
        now + SESSION_TTL.as_millis() as i64,
    )
    .await?;
    Ok(id)
}

/// Drop a session. Idempotent — signing out twice is not an error.
pub async fn destroy(pool: &SqlitePool, session_id: &str) -> Result<()> {
    um_db::writes::sessions::delete(pool, session_id).await
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: i64 = 60 * 60 * 1000;
    const DAY: i64 = 24 * HOUR;

    #[test]
    fn a_fresh_session_is_current() {
        assert_eq!(decide(0, None, 1000), Decision::Current);
        assert_eq!(decide(0, None, 23 * HOUR), Decision::Current);
    }

    #[test]
    fn a_day_old_id_rotates() {
        assert_eq!(decide(0, None, DAY + 1), Decision::Rotate);
    }

    #[test]
    fn rotation_restarts_the_rotation_clock_but_not_the_ceiling() {
        // Created 40 days ago, rotated a minute ago: current, not due to rotate again.
        let now = 40 * DAY;
        assert_eq!(decide(0, Some(now - 60_000), now), Decision::Current);
    }

    #[test]
    fn the_absolute_ceiling_fires_however_recently_it_rotated() {
        // The case the reference cannot reach: continuously used, so always freshly rotated,
        // but 91 days old.
        let now = 91 * DAY;
        assert_eq!(decide(0, Some(now - 60_000), now), Decision::Expired);
    }

    #[test]
    fn the_ceiling_is_checked_before_rotation() {
        // Old enough for both. Expiry has to win, or an expired session would be handed a
        // brand-new id instead of being refused.
        let now = 100 * DAY;
        assert_eq!(decide(0, Some(0), now), Decision::Expired);
    }

    #[test]
    fn the_boundaries_are_exclusive() {
        assert_eq!(decide(0, None, DAY), Decision::Current);
        assert_eq!(decide(0, None, DAY + 1), Decision::Rotate);
        let ceiling = 90 * DAY;
        assert_eq!(decide(0, Some(ceiling), ceiling), Decision::Current);
        assert_eq!(decide(0, Some(ceiling + 1), ceiling + 1), Decision::Expired);
    }

    #[test]
    fn a_clock_that_went_backwards_does_not_expire_anything() {
        // Saturating arithmetic: a session created "in the future" reads as age zero rather
        // than as a huge negative that could wrap.
        assert_eq!(decide(1_000_000, None, 0), Decision::Current);
    }

    #[test]
    fn ids_are_the_right_shape_and_do_not_repeat() {
        let a = make_id();
        assert_eq!(a.len(), ID_LEN);
        assert!(a.chars().all(|c| c.is_ascii_alphanumeric()), "{a}");
        let b = make_id();
        assert_ne!(a, b);
    }
}
