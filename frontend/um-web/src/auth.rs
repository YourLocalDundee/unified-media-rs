//! Who is looking: the reference's `AuthContext`.
//!
//! Like the reference, this has no authority. um-api checks the session on every call; this only
//! decides what to show (an admin link, the account menu or the sign-in box).

use leptos::prelude::*;
use serde::{Deserialize, Serialize};

use crate::api;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthUser {
    pub user_id: String,
    pub username: String,
    pub display_name: Option<String>,
    pub role: String,
    /// Signed in with a temporary password. Every gated route refuses until it is replaced.
    #[serde(default)]
    pub requires_password_change: bool,
}

impl AuthUser {
    pub fn is_admin(&self) -> bool {
        self.role == "admin"
    }

    /// The display name, else the username.
    pub fn shown_name(&self) -> String {
        self.display_name
            .clone()
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| self.username.clone())
    }
}

/// The viewer, fetched once per page load and shared through context.
#[derive(Clone, Copy)]
pub struct Auth {
    pub user: Resource<Option<AuthUser>>,
}

impl Auth {
    /// The viewer if known yet and signed in.
    pub fn current(&self) -> Option<AuthUser> {
        self.user.get().flatten()
    }

    pub fn is_admin(&self) -> bool {
        self.current().is_some_and(|u| u.is_admin())
    }
}

pub fn provide_auth() {
    let user = Resource::new(
        || (),
        |_| async { api::get::<AuthUser>("/api/auth/me").await.ok() },
    );
    provide_context(Auth { user });
}

pub fn use_auth() -> Auth {
    expect_context::<Auth>()
}

/// Sign out, then reload at `/` so nothing rendered for the old session stays on screen.
pub async fn logout() {
    let _ = api::write::<serde_json::Value>(api::Method::Post, "/api/auth/logout", None).await;
    crate::browser::reload_to("/");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_temporary_password_is_read_from_the_viewer_and_absent_means_none() {
        let viewer = |extra: &str| -> AuthUser {
            serde_json::from_str(&format!(
                r#"{{"userId":"u1","username":"joe","displayName":null,"role":"user"{extra}}}"#
            ))
            .unwrap()
        };
        assert!(viewer(r#","requiresPasswordChange":true"#).requires_password_change);
        assert!(!viewer("").requires_password_change);
    }
}
