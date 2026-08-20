//! Replay parity for the native indexer adapters.
//!
//! Every case in `tests/fixtures/indexer-adapters/` is a real tracker response and the results the
//! real TypeScript adapter parsed out of it. This feeds the recorded body to the Rust port and
//! demands the same answer, field for field — the same discipline `golden_parse_rank.rs` applies to
//! the parser, and for the same reason: these are per-site parsers full of quirks that look
//! arbitrary and are load-bearing.
//!
//! No network. The corpus is the network.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde_json::Value;
use um_clients::indexer::adapters::{adapter_for, NativeAdapter};
use um_clients::indexer::SearchParams;

fn fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/indexer-adapters")
        .canonicalize()
        .expect("fixture directory is missing — see its README for how to capture one")
}

fn read_json(rel: &str) -> Value {
    let path = fixture_root().join(rel);
    let raw = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("reading {path:?}: {e}"));
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("parsing {path:?}: {e}"))
}

fn manifest() -> Value {
    read_json("manifest.json")
}

/// Cases whose tracker was unreachable at capture time, so there is no expected output to compare
/// against. Listed one by one rather than skipped silently: a new failure has to fail this test
/// rather than quietly reduce the coverage, and when one of these starts working again the corpus
/// can be re-captured and the entry dropped.
///
/// btetree serves a Cloudflare interstitial on every attempt and solidtorrents was returning 5xx;
/// Tokyo Toshokan answered one query and 500'd the other.
const UNCAPTURED: [(&str, &str); 5] = [
    ("btetree", "one-piece"),
    ("btetree", "the-matrix"),
    ("solidtorrents", "one-piece"),
    ("solidtorrents", "the-matrix"),
    ("tokyotosho", "the-matrix"),
];

/// The search params the capture used, by query id.
fn params_for(query: &str) -> SearchParams {
    match query {
        "one-piece" => SearchParams {
            q: Some("one piece".to_string()),
            ..SearchParams::default()
        },
        "the-matrix" => SearchParams {
            q: Some("the matrix".to_string()),
            imdbid: Some("tt0133093".to_string()),
            ..SearchParams::default()
        },
        other => panic!("unknown capture query {other:?}"),
    }
}

/// Compare against the captured TS output through the serialised form, which is what a shadow diff
/// compares too — so this asserts the wire shape as well as the values.
fn as_wire(results: &[um_clients::indexer::SearchResult]) -> Value {
    serde_json::to_value(results).expect("serialise")
}

#[test]
fn the_manifest_matches_the_corpus_on_disk() {
    let manifest = manifest();
    for group in ["http", "golden"] {
        let listed: Vec<String> = serde_json::from_value(manifest[group].clone()).unwrap();
        assert!(!listed.is_empty(), "manifest.{group} is empty");
        for name in &listed {
            assert!(
                fixture_root().join(group).join(name).is_file(),
                "manifest lists {group}/{name} but it is missing"
            );
        }
    }
}

#[test]
fn every_captured_search_type_has_an_adapter() {
    let manifest = manifest();
    let captured: Vec<String> = manifest["golden"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f.as_str().unwrap().trim_end_matches(".json").to_string())
        .collect();

    let missing: Vec<&String> = captured
        .iter()
        .filter(|t| adapter_for(t).is_none())
        .collect();
    assert!(
        missing.is_empty(),
        "captured search types with no Rust adapter: {missing:?}"
    );
}

#[test]
fn the_url_each_adapter_builds_is_the_one_that_was_captured() {
    let manifest = manifest();
    let mut checked = 0;

    for file in manifest["golden"].as_array().unwrap() {
        let search_type = file.as_str().unwrap().trim_end_matches(".json");
        let Some(adapter) = adapter_for(search_type) else {
            continue;
        };
        for case in read_json(&format!("golden/{search_type}.json"))["cases"]
            .as_array()
            .unwrap()
        {
            let query = case["query"].as_str().unwrap();
            let http = read_json(&format!("http/{search_type}__{query}.json"));
            let exchanges = http["exchanges"].as_array().unwrap();

            let built = adapter.url(&params_for(query));
            match exchanges.first() {
                // No request recorded means the TS adapter declined the search, and the port has to
                // decline it too rather than inventing a query.
                None => assert_eq!(
                    built, None,
                    "{search_type}/{query}: TS made no request but the port would have"
                ),
                Some(exchange) => {
                    let recorded = exchange["url"].as_str().unwrap();
                    // FlareSolverr-backed adapters record the solver's own endpoint, not the site.
                    if recorded.contains(":8191") {
                        assert!(built.is_some(), "{search_type}/{query}: no URL built");
                    } else {
                        assert_eq!(
                            built.as_deref(),
                            Some(recorded),
                            "{search_type}/{query}: built URL differs from the captured one"
                        );
                    }
                    checked += 1;
                }
            }
        }
    }
    assert!(checked > 0, "no URLs were checked");
}

#[test]
fn every_adapter_parses_the_captured_responses_the_way_the_typescript_did() {
    let manifest = manifest();
    let uncaptured: HashSet<(&str, &str)> = UNCAPTURED.into_iter().collect();
    let mut compared = 0;

    for file in manifest["golden"].as_array().unwrap() {
        let search_type = file.as_str().unwrap().trim_end_matches(".json");
        let Some(adapter) = adapter_for(search_type) else {
            continue;
        };

        for case in read_json(&format!("golden/{search_type}.json"))["cases"]
            .as_array()
            .unwrap()
        {
            let query = case["query"].as_str().unwrap();

            if !case["error"].is_null() {
                assert!(
                    uncaptured.contains(&(search_type, query)),
                    "{search_type}/{query} failed at capture but is not listed as uncaptured: {}",
                    case["error"]
                );
                continue;
            }

            let http = read_json(&format!("http/{search_type}__{query}.json"));
            let Some(exchange) = http["exchanges"].as_array().unwrap().first().cloned() else {
                // Declined searches have nothing to parse; the URL test covers them.
                assert_eq!(case["result_count"].as_u64(), Some(0));
                continue;
            };

            let body = body_for(&adapter, &exchange);
            let got = as_wire(&adapter.parse(&body));
            assert_eq!(
                got, case["results"],
                "{search_type}/{query}: parsed results differ from the captured TypeScript output"
            );
            compared += 1;
        }
    }
    assert!(compared > 0, "no cases were compared");
}

/// The body the adapter's parser sees. For a FlareSolverr-backed adapter the recorded body is the
/// solver's JSON envelope, and what the parser gets is the solved HTML inside it.
fn body_for(adapter: &std::sync::Arc<dyn NativeAdapter>, exchange: &Value) -> String {
    let raw = exchange["body"].as_str().unwrap_or_default();
    if !exchange["url"]
        .as_str()
        .unwrap_or_default()
        .contains(":8191")
    {
        return raw.to_string();
    }
    let _ = adapter;
    serde_json::from_str::<Value>(raw)
        .ok()
        .and_then(|v| {
            v.get("solution")
                .and_then(|s| s.get("response"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default()
}
