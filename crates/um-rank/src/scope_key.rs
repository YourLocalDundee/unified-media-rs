//! A6-02 — the scope-aware dedup key for `monitored_items`, ported from
//! `app/src/lib/automation/scope-key.ts`.
//!
//! `monitored_items` is uniquely keyed by `(tmdb_id, type, scope_key)`. A bare `(tmdb_id, type)`
//! will not do, because the season/episode fan-out legitimately creates several rows per pair, one
//! per requested season or episode. The scope key collapses identical requests — two users asking
//! for "Season 1" — onto one row while keeping genuinely different scopes apart.
//!
//! The key is always a non-empty string, and that matters: SQLite treats NULLs as distinct in a
//! UNIQUE index, so keying on the raw `scope_seasons`/`scope_episodes` columns (NULL for movies
//! and full series, the common case) would never dedup them at all.
//!
//! Determinism is the contract, not readability. One quirk is pinned by the corpus and preserved
//! here: the seasons key sorts **numerically** while the episodes key sorts **lexically**, because
//! the old app uses a bare `Array#sort` over `SxE` strings — so `1x10` sorts before `1x2`.

use serde_json::Value;

/// Coerce a column that may be a JSON array, a JSON string holding one, or null. Anything else —
/// including a string that does not parse, which is how a malformed column arrives — is an empty
/// list, matching the old app `try { JSON.parse } catch { [] }`.
fn to_array(value: Option<&Value>) -> Vec<Value> {
    match value {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items.clone(),
        Some(Value::String(raw)) => match serde_json::from_str::<Value>(raw) {
            Ok(Value::Array(items)) => items,
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

/// JavaScript's `Number(value)`, for the coercions this key depends on.
fn js_number(value: Option<&Value>) -> f64 {
    match value {
        None => f64::NAN,
        Some(Value::Null) => 0.0,
        Some(Value::Bool(b)) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                0.0
            } else {
                trimmed.parse().unwrap_or(f64::NAN)
            }
        }
        Some(_) => f64::NAN,
    }
}

/// JavaScript's number-to-string conversion, for the values a scope key can hold: `NaN`, and
/// integers, which are written without a decimal point. Anything else falls back to Rust's
/// shortest round-trip form, which agrees with JS across the range season and episode numbers
/// occupy.
fn js_number_to_string(n: f64) -> String {
    if n.is_nan() {
        return "NaN".to_string();
    }
    if n == 0.0 {
        return "0".to_string(); // JS prints -0 as "0"
    }
    if n.fract() == 0.0 && n.abs() < 1e21 {
        return format!("{n:.0}");
    }
    format!("{n}")
}

/// The dedup key for one monitored scope. `media_type` is the row's `type` column; the three scope
/// arguments are its `scope_type`, `scope_seasons` and `scope_episodes`, in either their column
/// (JSON string) or in-memory (array) form.
pub fn compute_scope_key(
    media_type: &str,
    scope_type: Option<&str>,
    scope_seasons: Option<&Value>,
    scope_episodes: Option<&Value>,
) -> String {
    if media_type == "movie" {
        return "movie".to_string();
    }

    let scope_type = scope_type.unwrap_or("full");
    if scope_type == "movie" {
        return "movie".to_string();
    }

    if scope_type == "seasons" {
        let mut seasons: Vec<f64> = to_array(scope_seasons)
            .iter()
            .map(|v| js_number(Some(v)))
            .filter(|n| n.is_finite())
            .collect();
        seasons.sort_by(|a, b| a.partial_cmp(b).expect("finite"));
        let joined: Vec<String> = seasons.into_iter().map(js_number_to_string).collect();
        return format!("s:{}", joined.join(","));
    }

    if scope_type == "episodes" {
        let mut tokens: Vec<String> = to_array(scope_episodes)
            .iter()
            .map(|e| {
                let s = js_number(e.get("s"));
                let ep = js_number(e.get("e"));
                format!("{}x{}", js_number_to_string(s), js_number_to_string(ep))
            })
            .collect();
        // Lexical, not numeric — a bare Array#sort in the old app. Tokens are ASCII, so byte order and
        // the UTF-16 code-unit order JS uses agree.
        tokens.sort();
        return format!("e:{}", tokens.join(","));
    }

    "full".to_string()
}
