//! What every handler shares.

use um_auth::extract::{AuthContext, HasAuth};
use um_auth::rate_limit::RateLimiter;

pub struct AppState {
    pub auth: AuthContext,
    /// In-process, so it resets on restart and is not shared between replicas. Sized as a speed
    /// bump on credential stuffing rather than a lockout, which is what makes that acceptable.
    pub rate_limiter: RateLimiter,
}

impl AppState {
    pub fn new(auth: AuthContext) -> Self {
        Self {
            auth,
            rate_limiter: RateLimiter::new(),
        }
    }
}

impl HasAuth for AppState {
    fn auth(&self) -> &AuthContext {
        &self.auth
    }
}
