//! Asking who is calling, from a handler.
//!
//! Resolving a session is a database read plus, sometimes, a write, so it happens once per
//! request in [`crate::middleware`] rather than once per extractor. The middleware puts the answer in
//! request extensions and applies whatever the session lifecycle decided about the cookie to the
//! outgoing response. The extractors below only read that answer.
//!
//! Three of them, and the choice between them is the authorization decision:
//!
//! * [`MaybeSession`] — the default. Absent is an ordinary answer, not a failure.
//! * [`RequireUser`] — a session is required, with no password change owing.
//! * [`RequireAdmin`] — a session, the admin role, **and** an allowed source network.
//!
//! Reading is public in this app, so [`MaybeSession`] is what most routes want and the other two
//! are the exception a route asks for by name. See `docs/auth-model.md`.

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Serialize;
use sqlx::SqlitePool;

use crate::admin_network::AdminNetwork;
use crate::client_ip::{client_ip, ProxyConfig};
use crate::csrf::AllowedOrigins;
use crate::session::SessionData;

/// Everything the auth layer needs, held by the application state.
#[derive(Clone)]
pub struct AuthContext {
    pub pool: SqlitePool,
    pub proxy: ProxyConfig,
    pub admin_network: AdminNetwork,
    pub origins: AllowedOrigins,
    /// Whether to mark the session cookie `Secure`. Off in development, where the app is served
    /// over plain HTTP and a `Secure` cookie would simply be dropped.
    pub secure_cookies: bool,
}

impl AuthContext {
    /// Read the whole configuration from the environment.
    pub fn from_env(pool: SqlitePool) -> Self {
        Self {
            pool,
            proxy: ProxyConfig::from_env(),
            admin_network: AdminNetwork::from_env(),
            origins: AllowedOrigins::from_env(),
            secure_cookies: std::env::var("UM_INSECURE_COOKIES").is_err(),
        }
    }
}

/// Implemented by an application state that carries an [`AuthContext`].
///
/// A trait rather than a concrete state type so each service keeps its own state and still gets
/// these extractors.
pub trait HasAuth: Send + Sync {
    fn auth(&self) -> &AuthContext;
}

/// Shared state is normally handed to axum inside an `Arc`, so the trait has to see through
/// one — otherwise every service would need its own forwarding impl.
impl<T: HasAuth> HasAuth for std::sync::Arc<T> {
    fn auth(&self) -> &AuthContext {
        (**self).auth()
    }
}

/// Why a request was refused.
///
/// **This is a deliberate departure from the reference**, which redirects instead: `307` to `/`
/// for both cases. A caller doing `fetch()` and checking `res.ok` reads that redirect as a
/// success and never learns it was refused. See `docs/auth-model.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthError {
    /// No usable session at all.
    Unauthenticated,
    /// A session, but not one permitted here — wrong role, or the wrong network.
    ///
    /// The two are deliberately not distinguished. The reference makes a non-admin and an
    /// off-network admin indistinguishable so that route existence does not leak, and that
    /// property is worth more than the diagnostic.
    Forbidden,
    /// A real session, but one that owes a password change and may reach nothing until it is
    /// made. The reference redirects it to `/change-password` from every gated route.
    PasswordChange,
}

#[derive(Serialize)]
struct ErrorBody {
    error: &'static str,
}

impl IntoResponse for AuthError {
    fn into_response(self) -> Response {
        let (status, error) = match self {
            AuthError::Unauthenticated => (StatusCode::UNAUTHORIZED, "Unauthorized"),
            AuthError::Forbidden => (StatusCode::FORBIDDEN, "Forbidden"),
            AuthError::PasswordChange => (StatusCode::FORBIDDEN, "Password change required"),
        };
        (status, Json(ErrorBody { error })).into_response()
    }
}

/// The session, if there is one. Never fails.
#[derive(Debug, Clone)]
pub struct MaybeSession(pub Option<SessionData>);

impl<S: HasAuth> FromRequestParts<S> for MaybeSession {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Ok(Self(parts.extensions.get::<SessionData>().cloned()))
    }
}

impl MaybeSession {
    /// The user id, for a query that personalizes when it can.
    ///
    /// The data layer takes `Option<&str>` throughout rather than making every caller branch:
    /// an anonymous visitor gets the catalog with no resume point and no request badges, which
    /// is a different answer, not an error.
    pub fn user_id(&self) -> Option<&str> {
        self.0.as_ref().map(|s| s.user_id.as_str())
    }
}

/// `requireAuth()`: a session, and one that does not owe a password change.
///
/// An account with a temporary password gets a session so it can replace that password. Without
/// this check it could ignore the redirect after sign-in and use the app with the temporary one.
fn settled_session(parts: &Parts) -> Result<SessionData, AuthError> {
    let session = parts
        .extensions
        .get::<SessionData>()
        .cloned()
        .ok_or(AuthError::Unauthenticated)?;
    if session.force_pw_change {
        return Err(AuthError::PasswordChange);
    }
    Ok(session)
}

/// A session is required, with no password change owing.
#[derive(Debug, Clone)]
pub struct RequireUser(pub SessionData);

impl<S: HasAuth> FromRequestParts<S> for RequireUser {
    type Rejection = AuthError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        settled_session(parts).map(Self)
    }
}

/// An admin session, from a permitted network.
#[derive(Debug, Clone)]
pub struct RequireAdmin(pub SessionData);

impl<S: HasAuth> FromRequestParts<S> for RequireAdmin {
    type Rejection = AuthError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let session = settled_session(parts)?;

        if !session.is_admin() {
            return Err(AuthError::Forbidden);
        }

        // Checked per request, not once at sign-in: a session minted on the tailnet must stop
        // working the moment the cookie travels off it.
        let auth = state.auth();
        let ip = client_ip(&parts.headers, &auth.proxy);
        if !auth.admin_network.allows(&ip) {
            tracing::warn!(%ip, user = %session.username, "admin request from a disallowed network");
            return Err(AuthError::Forbidden);
        }

        Ok(Self(session))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;

    fn context() -> AuthContext {
        // The pool is never touched by these extractors — the middleware does the reading — so a
        // lazily-connected handle is enough to build the state.
        let pool = SqlitePool::connect_lazy("sqlite::memory:").expect("lazy pool");
        AuthContext {
            pool,
            proxy: ProxyConfig {
                trusted_proxy_count: 1,
            },
            admin_network: AdminNetwork::from_specs(["10.0.0.0/8"]),
            origins: AllowedOrigins::new(["https://app.example.dev"]),
            secure_cookies: true,
        }
    }

    struct State(AuthContext);
    impl HasAuth for State {
        fn auth(&self) -> &AuthContext {
            &self.0
        }
    }

    fn session(role: &str) -> SessionData {
        SessionData {
            user_id: "u1".into(),
            username: "joe".into(),
            display_name: None,
            role: role.into(),
            session_id: "s1".into(),
            force_pw_change: false,
        }
    }

    async fn parts(session: Option<SessionData>, ip: Option<&str>) -> Parts {
        let mut builder = Request::builder().uri("/");
        if let Some(ip) = ip {
            builder = builder.header("x-forwarded-for", ip);
        }
        let request = builder.body(Body::empty()).unwrap();
        let (mut parts, _) = request.into_parts();
        if let Some(session) = session {
            parts.extensions.insert(session);
        }
        parts
    }

    #[tokio::test]
    async fn maybe_session_is_none_for_an_anonymous_request() {
        let state = State(context());
        let mut p = parts(None, None).await;
        let extracted = MaybeSession::from_request_parts(&mut p, &state)
            .await
            .unwrap();
        assert!(extracted.0.is_none());
        assert_eq!(extracted.user_id(), None);
    }

    #[tokio::test]
    async fn maybe_session_carries_the_user_id_when_there_is_one() {
        let state = State(context());
        let mut p = parts(Some(session("user")), None).await;
        let extracted = MaybeSession::from_request_parts(&mut p, &state)
            .await
            .unwrap();
        assert_eq!(extracted.user_id(), Some("u1"));
    }

    #[tokio::test]
    async fn require_user_refuses_an_anonymous_request() {
        let state = State(context());
        let mut p = parts(None, None).await;
        let err = RequireUser::from_request_parts(&mut p, &state)
            .await
            .unwrap_err();
        assert_eq!(err, AuthError::Unauthenticated);
    }

    #[tokio::test]
    async fn require_user_accepts_any_role() {
        let state = State(context());
        let mut p = parts(Some(session("user")), None).await;
        assert!(RequireUser::from_request_parts(&mut p, &state)
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn an_account_owing_a_password_change_passes_neither_gate() {
        let state = State(context());
        for role in ["user", "admin"] {
            let mut owing = session(role);
            owing.force_pw_change = true;
            let mut p = parts(Some(owing), Some("10.0.0.5")).await;
            assert_eq!(
                RequireUser::from_request_parts(&mut p, &state)
                    .await
                    .unwrap_err(),
                AuthError::PasswordChange
            );
            assert_eq!(
                RequireAdmin::from_request_parts(&mut p, &state)
                    .await
                    .unwrap_err(),
                AuthError::PasswordChange
            );
            assert!(MaybeSession::from_request_parts(&mut p, &state)
                .await
                .unwrap()
                .0
                .is_some());
        }
    }

    #[tokio::test]
    async fn require_admin_refuses_a_non_admin_even_on_an_allowed_network() {
        let state = State(context());
        let mut p = parts(Some(session("user")), Some("10.0.0.5")).await;
        let err = RequireAdmin::from_request_parts(&mut p, &state)
            .await
            .unwrap_err();
        assert_eq!(err, AuthError::Forbidden);
    }

    #[tokio::test]
    async fn require_admin_refuses_an_admin_from_the_wrong_network() {
        let state = State(context());
        let mut p = parts(Some(session("admin")), Some("203.0.113.9")).await;
        let err = RequireAdmin::from_request_parts(&mut p, &state)
            .await
            .unwrap_err();
        // Identical to the wrong-role refusal, which is the point.
        assert_eq!(err, AuthError::Forbidden);
    }

    #[tokio::test]
    async fn require_admin_accepts_an_admin_on_an_allowed_network() {
        let state = State(context());
        let mut p = parts(Some(session("admin")), Some("10.0.0.5")).await;
        let extracted = RequireAdmin::from_request_parts(&mut p, &state)
            .await
            .unwrap();
        assert_eq!(extracted.0.username, "joe");
    }

    #[tokio::test]
    async fn an_anonymous_request_to_an_admin_route_is_unauthenticated_not_forbidden() {
        let state = State(context());
        let mut p = parts(None, Some("10.0.0.5")).await;
        let err = RequireAdmin::from_request_parts(&mut p, &state)
            .await
            .unwrap_err();
        assert_eq!(err, AuthError::Unauthenticated);
    }

    #[test]
    fn the_refusals_render_as_json_with_the_right_status() {
        assert_eq!(
            AuthError::Unauthenticated.into_response().status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            AuthError::Forbidden.into_response().status(),
            StatusCode::FORBIDDEN
        );
    }
}
