//! Authentication shared by every service that needs it.
//!
//! This lives in a crate rather than inside `um-api` because `um-api` is not the only process on
//! the network. `um-media`, `um-indexer` and `um-automation` check nothing today, which is only
//! tolerable while they are unreachable from outside the compose network — and `um-api` growing
//! an auth layer of its own would not change that. Keeping the session check here means the
//! answer to "is this caller allowed" is the same one everywhere it is asked.
//!
//! The model to build toward is in `docs/auth-model.md`. The short version: reading is public,
//! and only a short explicit list of routes needs a session at all. The default is therefore an
//! *optional* session, and requiring one is the exception a route asks for by name.

pub mod admin_network;
pub mod client_ip;
pub mod cookie;
pub mod csrf;
pub mod device_name;
pub mod extract;
pub mod geo;
pub mod middleware;
pub mod password;
pub mod rate_limit;
pub mod session;

pub use admin_network::AdminNetwork;
pub use client_ip::{client_ip, ProxyConfig};
pub use cookie::SESSION_COOKIE;
pub use csrf::AllowedOrigins;
pub use extract::{AuthContext, AuthError, HasAuth, MaybeSession, RequireAdmin, RequireUser};
pub use middleware::resolve_session;
pub use session::{CookieAction, Outcome, SessionData};
