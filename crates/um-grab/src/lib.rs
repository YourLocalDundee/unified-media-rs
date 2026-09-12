//! um-grab: which release to grab for a monitored item, and what the decision needs to know.
//!
//! [`mod@decide`] is the decision chain itself, ported from `searchAndScoreItem` in
//! `app/src/lib/automation/grabber.ts` and built on the parse/rank port in `um-rank`. It does no
//! I/O: the profile, its custom formats, the quality tiers, the blocklist and the gate thresholds
//! all arrive as arguments. [`context`] is where those are loaded out of the database, in one
//! place per item rather than a query per candidate buried in the chain.
//!
//! ### Why this is a crate rather than part of `um-automation`
//!
//! It was part of `um-automation` until `um-api` needed it. The reference's
//! `/api/grab/candidates` and `/api/grab/confirm` are explicit that they "reuse the exact same
//! search/score/gate pipeline" the five-minute grab job runs, and two implementations of a
//! decision this load-bearing would drift — the user would be shown one ranking in the
//! confirmation modal and the job would later grab by another.
//!
//! Services do not depend on each other, and the alternative — giving `um-automation` an HTTP
//! surface for this — would make a user-facing route fail whenever the job runner happened to be
//! down. The split that already existed made the move cheap: the chain was written as a pure
//! function precisely so it could be tested without a database, and that is the same property
//! that lets two callers share it.

pub mod context;
pub mod decide;
pub mod packs;
pub mod resolve;
pub mod search;

pub use context::{blocklist, gate_config, tier_table, ProfileContext};
pub use decide::{
    decide, fallback_profile, is_degenerate_scope, Decision, DecisionInputs, ScoredCandidate,
    SkipReason,
};
pub use packs::{find_covering_packs, search_candidates_for_item, search_shape, SearchShape};
pub use resolve::pick_for_request;
pub use search::{
    commit, general_search_and_score, record_results, shared_inputs, SearchedCandidates,
    SharedInputs,
};
