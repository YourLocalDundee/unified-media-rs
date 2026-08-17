//! Expectation checking for a single response.
//!
//! Shape checks describe types, not values, because most of the interesting contract is "this
//! endpoint returns an array of objects with these fields and these types". Value-level equality
//! between two implementations is compare mode's job.

use serde_json::Value;

use crate::manifest::Expect;
use crate::target::Captured;

/// Check one response against its expectations. Returns one message per violation.
pub fn check(expect: &Expect, cap: &Captured) -> Vec<String> {
    let mut failures = Vec::new();

    if let Some(want) = expect.status {
        if cap.status != want {
            failures.push(format!("status: expected {want}, got {}", cap.status));
        }
    }
    if let Some(allowed) = &expect.status_in {
        if !allowed.contains(&cap.status) {
            failures.push(format!(
                "status: expected one of {allowed:?}, got {}",
                cap.status
            ));
        }
    }
    if let Some(want) = &expect.content_type {
        if !cap.content_type.contains(want.as_str()) {
            failures.push(format!(
                "content-type: expected to contain `{want}`, got `{}`",
                cap.content_type
            ));
        }
    }
    if let Some(want) = &expect.location {
        match cap.location_path() {
            Some(got) if &got == want => {}
            Some(got) => failures.push(format!("location: expected `{want}`, got `{got}`")),
            None => failures.push(format!("location: expected `{want}`, header absent")),
        }
    }
    if let Some(prefix) = &expect.location_starts_with {
        match cap.location_path() {
            Some(got) if got.starts_with(prefix.as_str()) => {}
            Some(got) => {
                failures.push(format!("location: expected prefix `{prefix}`, got `{got}`"))
            }
            None => failures.push(format!(
                "location: expected prefix `{prefix}`, header absent"
            )),
        }
    }
    if let Some(needle) = &expect.body_contains {
        if !cap.text.contains(needle.as_str()) {
            failures.push(format!("body: expected to contain `{needle}`"));
        }
    }
    if let Some(shape) = &expect.body_shape {
        match &cap.json {
            Some(body) => check_shape(shape, body, expect.shape_strict, "$", &mut failures),
            None => failures.push(format!(
                "body: expected JSON matching a shape, got non-JSON ({} bytes, content-type `{}`)",
                cap.text.len(),
                cap.content_type
            )),
        }
    }
    if let Some(subset) = &expect.body_subset {
        match &cap.json {
            Some(body) => check_subset(subset, body, "$", &mut failures),
            None => failures.push("body: expected JSON for subset match, got non-JSON".to_string()),
        }
    }
    if let Some(cookie) = &expect.set_cookie {
        let found = cap.cookie(&cookie.name);
        match (cookie.present, found) {
            (true, None) => failures.push(format!("cookie `{}`: not set", cookie.name)),
            (false, Some(_)) => {
                failures.push(format!("cookie `{}`: set but should not be", cookie.name))
            }
            (true, Some(raw)) => {
                let lower = raw.to_ascii_lowercase();
                if let Some(want) = cookie.http_only {
                    if lower.contains("httponly") != want {
                        failures.push(format!(
                            "cookie `{}`: HttpOnly expected {want} in `{raw}`",
                            cookie.name
                        ));
                    }
                }
                if let Some(want) = &cookie.same_site {
                    if !lower.contains(&format!("samesite={}", want.to_ascii_lowercase())) {
                        failures.push(format!(
                            "cookie `{}`: expected SameSite={want} in `{raw}`",
                            cookie.name
                        ));
                    }
                }
                if let Some(want) = &cookie.path {
                    if !lower.contains(&format!("path={}", want.to_ascii_lowercase())) {
                        failures.push(format!(
                            "cookie `{}`: expected Path={want} in `{raw}`",
                            cookie.name
                        ));
                    }
                }
            }
            (false, None) => {}
        }
    }
    if let Some(max) = expect.max_ms {
        if cap.elapsed_ms > max {
            failures.push(format!(
                "latency: {}ms exceeded budget {max}ms",
                cap.elapsed_ms
            ));
        }
    }

    failures
}

/// Shape DSL.
///
/// - A string leaf names a type: `string`, `number`, `integer`, `bool`, `null`, `any`, `array`,
///   `object`. Suffix `?` allows null.
/// - An object describes required keys; a key suffixed `?` is optional. Extra keys are allowed
///   unless `strict`.
/// - A one-element array describes every element of an array: `["string"]`, `[{...}]`. An empty
///   array means "an array, elements unchecked".
pub fn check_shape(shape: &Value, actual: &Value, strict: bool, path: &str, out: &mut Vec<String>) {
    match shape {
        Value::String(spec) => {
            let (name, nullable) = match spec.strip_suffix('?') {
                Some(base) => (base, true),
                None => (spec.as_str(), false),
            };
            if actual.is_null() && (nullable || name == "null" || name == "any") {
                return;
            }
            let ok = match name {
                "string" => actual.is_string(),
                "number" => actual.is_number(),
                "integer" => actual.is_i64() || actual.is_u64(),
                "bool" | "boolean" => actual.is_boolean(),
                "null" => actual.is_null(),
                "array" => actual.is_array(),
                "object" => actual.is_object(),
                "any" => true,
                other => {
                    out.push(format!("{path}: unknown type `{other}` in shape"));
                    return;
                }
            };
            if !ok {
                out.push(format!(
                    "{path}: expected {name}{}, got {}",
                    if nullable { " or null" } else { "" },
                    type_name(actual)
                ));
            }
        }
        Value::Object(fields) => {
            let Some(actual_map) = actual.as_object() else {
                out.push(format!(
                    "{path}: expected object, got {}",
                    type_name(actual)
                ));
                return;
            };
            for (key, sub) in fields {
                let (name, optional) = match key.strip_suffix('?') {
                    Some(base) => (base, true),
                    None => (key.as_str(), false),
                };
                match actual_map.get(name) {
                    Some(value) => check_shape(sub, value, strict, &format!("{path}.{name}"), out),
                    None if optional => {}
                    None => out.push(format!("{path}.{name}: missing")),
                }
            }
            if strict {
                let allowed: Vec<&str> = fields
                    .keys()
                    .map(|k| k.strip_suffix('?').unwrap_or(k))
                    .collect();
                for key in actual_map.keys() {
                    if !allowed.contains(&key.as_str()) {
                        out.push(format!("{path}.{key}: unexpected field (strict shape)"));
                    }
                }
            }
        }
        Value::Array(spec) => {
            let Some(items) = actual.as_array() else {
                out.push(format!("{path}: expected array, got {}", type_name(actual)));
                return;
            };
            if let Some(element) = spec.first() {
                for (i, item) in items.iter().enumerate() {
                    check_shape(element, item, strict, &format!("{path}[{i}]"), out);
                }
            }
        }
        other => out.push(format!("{path}: unsupported shape node {other}")),
    }
}

/// Deep subset: every key in `want` must exist in `actual` with an equal value. Arrays must match
/// element-wise on the elements given.
pub fn check_subset(want: &Value, actual: &Value, path: &str, out: &mut Vec<String>) {
    match (want, actual) {
        (Value::Object(w), Value::Object(a)) => {
            for (key, sub) in w {
                match a.get(key) {
                    Some(value) => check_subset(sub, value, &format!("{path}.{key}"), out),
                    None => out.push(format!("{path}.{key}: missing")),
                }
            }
        }
        (Value::Array(w), Value::Array(a)) => {
            for (i, sub) in w.iter().enumerate() {
                match a.get(i) {
                    Some(value) => check_subset(sub, value, &format!("{path}[{i}]"), out),
                    None => out.push(format!("{path}[{i}]: missing")),
                }
            }
        }
        (w, a) if w == a => {}
        (w, a) => out.push(format!("{path}: expected {w}, got {a}")),
    }
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn shape_errors(shape: Value, actual: Value, strict: bool) -> Vec<String> {
        let mut out = Vec::new();
        check_shape(&shape, &actual, strict, "$", &mut out);
        out
    }

    #[test]
    fn accepts_matching_shape() {
        let errs = shape_errors(
            json!({"status": "string", "db": "bool", "timestamp": "string"}),
            json!({"status": "ok", "db": true, "media": true, "timestamp": "2026-01-01"}),
            false,
        );
        assert!(errs.is_empty(), "{errs:?}");
    }

    #[test]
    fn strict_mode_rejects_extra_fields() {
        let errs = shape_errors(json!({"a": "number"}), json!({"a": 1, "b": 2}), true);
        assert_eq!(errs.len(), 1);
        assert!(errs[0].contains("unexpected field"));
    }

    #[test]
    fn optional_key_and_nullable_type() {
        let errs = shape_errors(
            json!({"a": "number", "b?": "string", "c": "string?"}),
            json!({"a": 1, "c": null}),
            false,
        );
        assert!(errs.is_empty(), "{errs:?}");
    }

    #[test]
    fn array_element_shape_is_applied_to_every_item() {
        let errs = shape_errors(
            json!([{"id": "string", "title": "string"}]),
            json!([{"id": "a", "title": "A"}, {"id": 2, "title": "B"}]),
            false,
        );
        assert_eq!(errs.len(), 1);
        assert!(errs[0].contains("$[1].id"), "{errs:?}");
    }

    #[test]
    fn missing_field_is_reported_with_path() {
        let errs = shape_errors(json!({"a": {"b": "number"}}), json!({"a": {}}), false);
        assert_eq!(errs, vec!["$.a.b: missing".to_string()]);
    }

    #[test]
    fn subset_matches_values() {
        let mut out = Vec::new();
        check_subset(
            &json!({"error": "Unauthorized"}),
            &json!({"error": "Unauthorized", "x": 1}),
            "$",
            &mut out,
        );
        assert!(out.is_empty());
        let mut out = Vec::new();
        check_subset(
            &json!({"error": "Unauthorized"}),
            &json!({"error": "nope"}),
            "$",
            &mut out,
        );
        assert_eq!(out.len(), 1);
    }

    fn cap(status: u16) -> Captured {
        Captured {
            status,
            content_type: "application/json".into(),
            location: None,
            set_cookie: vec![],
            text: "{}".into(),
            json: Some(json!({})),
            elapsed_ms: 5,
        }
    }

    #[test]
    fn status_mismatch_is_a_failure() {
        let expect = Expect {
            status: Some(200),
            ..Default::default()
        };
        assert!(check(&expect, &cap(200)).is_empty());
        assert_eq!(check(&expect, &cap(500)).len(), 1);
    }

    #[test]
    fn cookie_flags_are_checked() {
        let mut c = cap(200);
        c.set_cookie = vec!["unified-session=abc; Path=/; HttpOnly; SameSite=Lax".into()];
        let expect = Expect {
            status: Some(200),
            set_cookie: Some(crate::manifest::CookieExpect {
                name: "unified-session".into(),
                present: true,
                http_only: Some(true),
                same_site: Some("Lax".into()),
                path: Some("/".into()),
            }),
            ..Default::default()
        };
        assert!(check(&expect, &c).is_empty());

        c.set_cookie = vec!["unified-session=abc; Path=/".into()];
        let failures = check(&expect, &c);
        assert_eq!(failures.len(), 2, "{failures:?}");
    }

    #[test]
    fn non_json_body_fails_a_shape_expectation() {
        let mut c = cap(200);
        c.content_type = "text/html".into();
        c.text = "<html>404</html>".into();
        c.json = None;
        let expect = Expect {
            body_shape: Some(json!({"a": "string"})),
            ..Default::default()
        };
        let failures = check(&expect, &c);
        assert_eq!(failures.len(), 1);
        assert!(failures[0].contains("non-JSON"));
    }
}
