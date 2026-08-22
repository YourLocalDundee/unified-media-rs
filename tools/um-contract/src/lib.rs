//! Black-box contract test runner for unified-media.
//!
//! The suite is defined declaratively (see [`manifest`]) and executed against a base URL, so the
//! same case list validates the TypeScript app and each Rust service that replaces a route group.
//! `compare` runs one case list against two base URLs and diffs the responses, which is how the two
//! implementations get held against each other.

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
