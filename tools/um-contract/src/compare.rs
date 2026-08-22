//! Two-target response diffing: ask both implementations the same question, diff the answers.
//!
//! Both responses are normalised with the case's tolerance rules (drop volatile fields, sort
//! arrays that are legitimately unordered, allow numeric slack) and then compared structurally.

use anyhow::Result;
use serde_json::Value;

use crate::jsonpath::{self, Pattern, Segment};
use crate::manifest::CompareRules;
use crate::target::Captured;

#[derive(Debug, Clone, PartialEq)]
pub struct Difference {
    pub path: String,
    pub left: String,
    pub right: String,
}

#[derive(Debug, Clone, Default)]
pub struct DiffReport {
    pub differences: Vec<Difference>,
    /// Diffs beyond the reporting cap, counted but not listed.
    pub truncated: usize,
}

impl DiffReport {
    pub fn is_match(&self) -> bool {
        self.differences.is_empty() && self.truncated == 0
    }
}

const MAX_DIFFS: usize = 25;

pub fn compare(left: &Captured, right: &Captured, rules: &CompareRules) -> Result<DiffReport> {
    let ignore = compile(&rules.ignore)?;
    let unordered = compile(&rules.unordered)?;
    let mut report = DiffReport::default();

    if !rules.ignore_status.unwrap_or(false) && left.status != right.status {
        report.differences.push(Difference {
            path: "$status".into(),
            left: left.status.to_string(),
            right: right.status.to_string(),
        });
    }

    // A redirect target is part of the contract (307 → /login?from=…), so diff it too.
    if left.location_path() != right.location_path() {
        report.differences.push(Difference {
            path: "$location".into(),
            left: left.location_path().unwrap_or_else(|| "<none>".into()),
            right: right.location_path().unwrap_or_else(|| "<none>".into()),
        });
    }

    if rules.ignore_body.unwrap_or(false) {
        return Ok(report);
    }

    match (&left.json, &right.json) {
        (Some(l), Some(r)) => {
            let mut l = l.clone();
            let mut r = r.clone();
            jsonpath::normalize(&mut l, &ignore, &unordered);
            jsonpath::normalize(&mut r, &ignore, &unordered);
            let mut path = Vec::new();
            diff_value(
                &l,
                &r,
                rules.numeric_tolerance,
                &mut path,
                &mut report.differences,
                &mut report.truncated,
            );
        }
        (None, None) => {
            if left.text.trim() != right.text.trim() {
                report.differences.push(Difference {
                    path: "$body".into(),
                    left: snippet(&left.text),
                    right: snippet(&right.text),
                });
            }
        }
        (l, r) => report.differences.push(Difference {
            path: "$body".into(),
            left: describe(l, &left.text),
            right: describe(r, &right.text),
        }),
    }

    Ok(report)
}

fn compile(patterns: &[String]) -> Result<Vec<Pattern>> {
    patterns.iter().map(|p| Pattern::parse(p)).collect()
}

fn diff_value(
    left: &Value,
    right: &Value,
    tolerance: Option<f64>,
    path: &mut Vec<Segment>,
    out: &mut Vec<Difference>,
    truncated: &mut usize,
) {
    if out.len() >= MAX_DIFFS {
        *truncated += 1;
        return;
    }
    match (left, right) {
        (Value::Object(l), Value::Object(r)) => {
            let mut keys: Vec<&String> = l.keys().chain(r.keys()).collect();
            keys.sort();
            keys.dedup();
            for key in keys {
                path.push(Segment::Key(key.clone()));
                match (l.get(key), r.get(key)) {
                    (Some(lv), Some(rv)) => diff_value(lv, rv, tolerance, path, out, truncated),
                    (Some(lv), None) => push(
                        out,
                        truncated,
                        Difference {
                            path: jsonpath::render_path(path),
                            left: snippet(&lv.to_string()),
                            right: "<absent>".into(),
                        },
                    ),
                    (None, Some(rv)) => push(
                        out,
                        truncated,
                        Difference {
                            path: jsonpath::render_path(path),
                            left: "<absent>".into(),
                            right: snippet(&rv.to_string()),
                        },
                    ),
                    (None, None) => {}
                }
                path.pop();
            }
        }
        (Value::Array(l), Value::Array(r)) => {
            if l.len() != r.len() {
                push(
                    out,
                    truncated,
                    Difference {
                        path: format!("{}.length", jsonpath::render_path(path)),
                        left: l.len().to_string(),
                        right: r.len().to_string(),
                    },
                );
            }
            for (i, (lv, rv)) in l.iter().zip(r.iter()).enumerate() {
                path.push(Segment::Index(i));
                diff_value(lv, rv, tolerance, path, out, truncated);
                path.pop();
            }
        }
        (Value::Number(l), Value::Number(r)) => {
            let equal = match tolerance {
                Some(eps) => match (l.as_f64(), r.as_f64()) {
                    (Some(a), Some(b)) => (a - b).abs() <= eps,
                    _ => l == r,
                },
                None => l == r,
            };
            if !equal {
                push(
                    out,
                    truncated,
                    Difference {
                        path: jsonpath::render_path(path),
                        left: l.to_string(),
                        right: r.to_string(),
                    },
                );
            }
        }
        (l, r) if l == r => {}
        (l, r) => push(
            out,
            truncated,
            Difference {
                path: jsonpath::render_path(path),
                left: snippet(&l.to_string()),
                right: snippet(&r.to_string()),
            },
        ),
    }
}

fn push(out: &mut Vec<Difference>, truncated: &mut usize, diff: Difference) {
    if out.len() >= MAX_DIFFS {
        *truncated += 1;
    } else {
        out.push(diff);
    }
}

fn snippet(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= 120 {
        trimmed.to_string()
    } else {
        let cut: String = trimmed.chars().take(120).collect();
        format!("{cut}…")
    }
}

fn describe(json: &Option<Value>, text: &str) -> String {
    match json {
        Some(_) => "<json>".to_string(),
        None => format!("<non-json: {}>", snippet(text)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn cap(status: u16, body: Value) -> Captured {
        Captured {
            status,
            content_type: "application/json".into(),
            location: None,
            set_cookie: vec![],
            text: body.to_string(),
            json: Some(body),
            elapsed_ms: 1,
        }
    }

    #[test]
    fn identical_responses_match() {
        let a = cap(200, json!({"a": 1, "b": [1, 2]}));
        let b = cap(200, json!({"a": 1, "b": [1, 2]}));
        assert!(compare(&a, &b, &CompareRules::default())
            .unwrap()
            .is_match());
    }

    #[test]
    fn value_and_status_differences_are_reported() {
        let a = cap(200, json!({"a": 1}));
        let b = cap(500, json!({"a": 2}));
        let report = compare(&a, &b, &CompareRules::default()).unwrap();
        assert_eq!(report.differences.len(), 2);
        assert_eq!(report.differences[0].path, "$status");
        assert_eq!(report.differences[1].path, "$.a");
    }

    #[test]
    fn tolerance_suppresses_volatile_fields() {
        let a = cap(
            200,
            json!({"timestamp": "2026-01-01", "items": [{"id": "x", "title": "A"}]}),
        );
        let b = cap(
            200,
            json!({"timestamp": "2026-08-16", "items": [{"id": "y", "title": "A"}]}),
        );
        let rules = CompareRules {
            ignore: vec!["$.timestamp".into(), "$.items[*].id".into()],
            ..Default::default()
        };
        assert!(compare(&a, &b, &rules).unwrap().is_match());
        // Without the rules the same pair differs.
        assert_eq!(
            compare(&a, &b, &CompareRules::default())
                .unwrap()
                .differences
                .len(),
            2
        );
    }

    #[test]
    fn unordered_arrays_can_be_declared() {
        let a = cap(200, json!({"results": [{"id": 1}, {"id": 2}]}));
        let b = cap(200, json!({"results": [{"id": 2}, {"id": 1}]}));
        let rules = CompareRules {
            unordered: vec!["$.results".into()],
            ..Default::default()
        };
        assert!(compare(&a, &b, &rules).unwrap().is_match());
        assert!(!compare(&a, &b, &CompareRules::default())
            .unwrap()
            .is_match());
    }

    #[test]
    fn numeric_tolerance_applies() {
        let a = cap(200, json!({"score": 10.0}));
        let b = cap(200, json!({"score": 10.02}));
        let rules = CompareRules {
            numeric_tolerance: Some(0.05),
            ..Default::default()
        };
        assert!(compare(&a, &b, &rules).unwrap().is_match());
    }

    #[test]
    fn missing_and_extra_keys_are_directional() {
        let a = cap(200, json!({"a": 1, "only_left": true}));
        let b = cap(200, json!({"a": 1, "only_right": true}));
        let report = compare(&a, &b, &CompareRules::default()).unwrap();
        let paths: Vec<&str> = report.differences.iter().map(|d| d.path.as_str()).collect();
        assert_eq!(paths, vec!["$.only_left", "$.only_right"]);
        assert_eq!(report.differences[0].right, "<absent>");
        assert_eq!(report.differences[1].left, "<absent>");
    }

    #[test]
    fn redirect_target_is_part_of_the_diff() {
        let mut a = cap(307, json!(null));
        let mut b = cap(307, json!(null));
        a.location = Some("/login?from=%2Fapi%2Frequests".into());
        b.location = Some("/login".into());
        let report = compare(&a, &b, &CompareRules::default()).unwrap();
        assert_eq!(report.differences.len(), 1);
        assert_eq!(report.differences[0].path, "$location");
    }

    #[test]
    fn ignore_body_still_compares_status() {
        let a = cap(200, json!({"speed": 1}));
        let b = cap(200, json!({"speed": 9999}));
        let rules = CompareRules {
            ignore_body: Some(true),
            ..Default::default()
        };
        assert!(compare(&a, &b, &rules).unwrap().is_match());
        let b2 = cap(503, json!({"speed": 9999}));
        assert!(!compare(&a, &b2, &rules).unwrap().is_match());
    }

    #[test]
    fn non_json_bodies_compare_as_text() {
        let mut a = cap(200, json!(null));
        a.json = None;
        a.text = "<html>404</html>".into();
        let mut b = a.clone();
        assert!(compare(&a, &b, &CompareRules::default())
            .unwrap()
            .is_match());
        b.text = "<html>200</html>".into();
        assert!(!compare(&a, &b, &CompareRules::default())
            .unwrap()
            .is_match());
    }
}
