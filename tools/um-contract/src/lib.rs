//! Black-box contract test runner for unified-media.
//!
//! The suite is defined declaratively (see [`manifest`]) and executed against a base URL, so the
//! same case list validates the TypeScript app today and each Rust service at cutover. `compare`
//! runs one case list against two base URLs and diffs the responses, which is what Phase 1.5
//! shadow-mode needs.

pub mod assertions;
pub mod auth;
pub mod compare;
pub mod interp;
pub mod jsonpath;
pub mod manifest;
pub mod report;
pub mod runner;
pub mod stub;
pub mod target;
