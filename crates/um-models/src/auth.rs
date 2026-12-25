//! `users` and `sessions`. The app manages auth itself — no external identity provider, no
//! trusted-auth request headers.

use serde::{Deserialize, Serialize};

/// `users` — one row per account.
///
/// `password_hash` is included because this struct maps the table; anything that serializes a user
/// to a client must project the public columns instead of handing out this struct.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct User {
    /// UUID.
    pub id: String,
    pub username: String,
    pub email: Option<String>,
    pub password_hash: String,
    /// `admin` | `user`.
    pub role: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub last_login: Option<i64>,
    /// 0/1.
    pub is_active: i64,
    /// `invite_codes.code` this account registered with.
    pub invite_used: Option<String>,
    /// 0/1, nullable. Set when the seeded admin password was generated rather than supplied.
    pub force_pw_change: Option<i64>,
    pub display_name: Option<String>,
    pub first_name: Option<String>,
    pub last_name: Option<String>,
    pub bio: Option<String>,
    pub location: Option<String>,
    /// Preferred profile for auto-grab requests. NULL = no preference.
    pub default_quality_profile_id: Option<i64>,
    /// 0/1. Marks a throwaway guest account.
    pub is_guest: i64,
}

/// `sessions` — 30-day cookie sessions with 24h rotation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct Session {
    /// 32-char random id; the cookie value.
    pub id: String,
    pub user_id: String,
    pub ip_address: Option<String>,
    pub user_agent: Option<String>,
    pub created_at: i64,
    pub expires_at: i64,
    pub last_seen: i64,
    /// Label derived from the user agent, e.g. "Chrome on Windows". NULL on rows predating it.
    pub device_name: Option<String>,
}

/// A live session joined to the account that owns it.
///
/// One read rather than two: the account's `is_active` has to be checked on the same trip, or a
/// suspended user keeps working until their session happens to expire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionWithUser {
    pub session_id: String,
    pub user_id: String,
    pub created_at: i64,
    /// When the id was last replaced. NULL for a session that has not rotated yet.
    pub rotated_at: Option<i64>,
    /// When the session was last recorded as used.
    pub last_seen: i64,
    pub username: String,
    pub display_name: Option<String>,
    pub role: String,
    pub force_pw_change: Option<i64>,
}
