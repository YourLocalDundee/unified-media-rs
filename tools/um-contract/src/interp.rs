//! `${VAR}` interpolation from the environment.
//!
//! Credentials and any other environment-specific value stay out of the manifest — a case says
//! `${UMC_USER_USERNAME}` and the runner fills it in. A case referencing a variable that is not
//! set is skipped with that reason, never run with a placeholder.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::manifest::{Body, Case};

pub trait Env {
    fn get(&self, key: &str) -> Option<String>;
}

pub struct SystemEnv;

impl Env for SystemEnv {
    fn get(&self, key: &str) -> Option<String> {
        std::env::var(key).ok()
    }
}

impl Env for BTreeMap<String, String> {
    fn get(&self, key: &str) -> Option<String> {
        BTreeMap::get(self, key).cloned()
    }
}

/// Interpolate every string in the case. Returns the rewritten case and the variables that were
/// referenced but unset.
pub fn expand_case(case: &Case, env: &dyn Env) -> (Case, Vec<String>) {
    let mut missing = Vec::new();
    let mut out = case.clone();
    out.path = expand(&case.path, env, &mut missing);
    out.query = case
        .query
        .iter()
        .map(|(k, v)| (k.clone(), expand(v, env, &mut missing)))
        .collect();
    out.headers = case
        .headers
        .iter()
        .map(|(k, v)| (k.clone(), expand(v, env, &mut missing)))
        .collect();
    out.origin = case.origin.as_ref().map(|o| expand(o, env, &mut missing));
    out.body = case.body.as_ref().map(|body| match body {
        Body::Json(value) => Body::Json(expand_value(value, env, &mut missing)),
        Body::Form(map) => Body::Form(
            map.iter()
                .map(|(k, v)| (k.clone(), expand(v, env, &mut missing)))
                .collect(),
        ),
        Body::Text(text) => Body::Text(expand(text, env, &mut missing)),
    });
    missing.sort();
    missing.dedup();
    (out, missing)
}

fn expand_value(value: &Value, env: &dyn Env, missing: &mut Vec<String>) -> Value {
    match value {
        Value::String(s) => Value::String(expand(s, env, missing)),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| expand_value(item, env, missing))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), expand_value(v, env, missing)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Replace every `${VAR}`. Unset variables expand to an empty string and are recorded.
pub fn expand(input: &str, env: &dyn Env, missing: &mut Vec<String>) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        match after.find('}') {
            Some(end) => {
                let name = &after[..end];
                match env.get(name) {
                    Some(value) => out.push_str(&value),
                    None => missing.push(name.to_string()),
                }
                rest = &after[end + 1..];
            }
            None => {
                // Unterminated `${` is literal text.
                out.push_str(&rest[start..]);
                return out;
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn env() -> BTreeMap<String, String> {
        BTreeMap::from([("UMC_USER_USERNAME".to_string(), "tester".to_string())])
    }

    #[test]
    fn substitutes_known_vars() {
        let mut missing = Vec::new();
        assert_eq!(
            expand("hi ${UMC_USER_USERNAME}!", &env(), &mut missing),
            "hi tester!"
        );
        assert!(missing.is_empty());
    }

    #[test]
    fn records_unknown_vars() {
        let mut missing = Vec::new();
        let out = expand("${NOPE}/x", &env(), &mut missing);
        assert_eq!(out, "/x");
        assert_eq!(missing, vec!["NOPE"]);
    }

    #[test]
    fn expands_nested_json_body() {
        let case = Case {
            id: "login".into(),
            description: None,
            method: "POST".into(),
            path: "/api/auth/login".into(),
            query: Default::default(),
            auth: Default::default(),
            tier: Default::default(),
            tags: vec![],
            headers: Default::default(),
            body: Some(Body::Json(
                json!({"username": "${UMC_USER_USERNAME}", "password": "${UMC_USER_PASSWORD}"}),
            )),
            send_origin: None,
            origin: None,
            timeout_ms: None,
            expect: Default::default(),
            compare: Default::default(),
        };
        let (expanded, missing) = expand_case(&case, &env());
        assert_eq!(missing, vec!["UMC_USER_PASSWORD"]);
        match expanded.body.unwrap() {
            Body::Json(v) => assert_eq!(v["username"], json!("tester")),
            other => panic!("unexpected body {other:?}"),
        }
    }

    #[test]
    fn unterminated_placeholder_is_literal() {
        let mut missing = Vec::new();
        assert_eq!(expand("${OPEN", &env(), &mut missing), "${OPEN");
        assert!(missing.is_empty());
    }
}
