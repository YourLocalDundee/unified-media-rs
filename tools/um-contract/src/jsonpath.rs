//! A deliberately small path syntax for pointing at parts of a JSON body.
//!
//! Supported: `$` (the whole body), `$.a.b`, `a.b`, `items[*].id`, `items[0].id`, `*.updated_at`,
//! and `**` for any run of segments — `$.**.updated_at` reaches that field at any depth, `$.debug.**`
//! covers a whole subtree. That covers what tolerance rules need; anything more is a sign the
//! comparison is being papered over rather than configured.

use anyhow::{bail, Result};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Segment {
    Key(String),
    AnyKey,
    Index(usize),
    AnyIndex,
    /// `**` — matches any run of segments, including none.
    Subtree,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pattern {
    segments: Vec<Segment>,
}

impl Pattern {
    pub fn parse(src: &str) -> Result<Pattern> {
        // `$` on its own is the whole body, which is how an unordered top-level array is declared.
        if src == "$" {
            return Ok(Pattern { segments: vec![] });
        }
        let mut segments = Vec::new();
        let trimmed = src.strip_prefix("$.").unwrap_or_else(|| {
            src.strip_prefix('$')
                .map(|r| r.strip_prefix('.').unwrap_or(r))
                .unwrap_or(src)
        });
        if trimmed.is_empty() {
            bail!("empty path `{src}`");
        }
        for raw in trimmed.split('.') {
            if raw.is_empty() {
                bail!("empty path segment in `{src}`");
            }
            let mut rest = raw;
            // Leading key part (may be empty for a bare `[0]`).
            let key_end = rest.find('[').unwrap_or(rest.len());
            let key = &rest[..key_end];
            if !key.is_empty() {
                segments.push(match key {
                    "*" => Segment::AnyKey,
                    "**" => Segment::Subtree,
                    k => Segment::Key(k.to_string()),
                });
            }
            rest = &rest[key_end..];
            while !rest.is_empty() {
                let close = match rest.find(']') {
                    Some(i) => i,
                    None => bail!("unclosed `[` in `{src}`"),
                };
                let inner = &rest[1..close];
                segments.push(match inner {
                    "*" => Segment::AnyIndex,
                    n => Segment::Index(
                        n.parse()
                            .map_err(|_| anyhow::anyhow!("bad array index `{n}` in `{src}`"))?,
                    ),
                });
                rest = &rest[close + 1..];
            }
        }
        if segments.is_empty() {
            bail!("empty path `{src}`");
        }
        Ok(Pattern { segments })
    }

    /// Does this pattern match the concrete path of a node?
    pub fn matches(&self, path: &[Segment]) -> bool {
        match_from(&self.segments, path)
    }
}

fn match_from(pattern: &[Segment], path: &[Segment]) -> bool {
    match pattern.split_first() {
        None => path.is_empty(),
        Some((Segment::Subtree, rest)) => {
            // `**` absorbs zero or more segments; try every split.
            (0..=path.len()).any(|skip| match_from(rest, &path[skip..]))
        }
        Some((expected, rest)) => match path.split_first() {
            Some((actual, tail)) if segment_matches(expected, actual) => match_from(rest, tail),
            _ => false,
        },
    }
}

fn segment_matches(expected: &Segment, actual: &Segment) -> bool {
    match (expected, actual) {
        (Segment::Key(a), Segment::Key(b)) => a == b,
        (Segment::AnyKey, Segment::Key(_)) => true,
        (Segment::Index(a), Segment::Index(b)) => a == b,
        (Segment::AnyIndex, Segment::Index(_)) => true,
        _ => false,
    }
}

pub fn render_path(path: &[Segment]) -> String {
    let mut out = String::from("$");
    for seg in path {
        match seg {
            Segment::Key(k) => {
                out.push('.');
                out.push_str(k);
            }
            Segment::Index(i) => out.push_str(&format!("[{i}]")),
            Segment::AnyKey => out.push_str(".*"),
            Segment::AnyIndex => out.push_str("[*]"),
            Segment::Subtree => out.push_str(".**"),
        }
    }
    out
}

/// Apply tolerance rules in place: drop ignored paths, canonically sort unordered arrays.
///
/// Ignored keys are removed rather than blanked, so a field present on one side and absent on the
/// other still compares equal once it is ignored.
pub fn normalize(value: &mut Value, ignore: &[Pattern], unordered: &[Pattern]) {
    let mut path = Vec::new();
    normalize_inner(value, ignore, unordered, &mut path);
}

fn normalize_inner(
    value: &mut Value,
    ignore: &[Pattern],
    unordered: &[Pattern],
    path: &mut Vec<Segment>,
) {
    match value {
        Value::Object(map) => {
            let keys: Vec<String> = map.keys().cloned().collect();
            for key in keys {
                path.push(Segment::Key(key.clone()));
                if ignore.iter().any(|p| p.matches(path)) {
                    map.remove(&key);
                } else if let Some(child) = map.get_mut(&key) {
                    normalize_inner(child, ignore, unordered, path);
                }
                path.pop();
            }
        }
        Value::Array(items) => {
            for (idx, item) in items.iter_mut().enumerate() {
                path.push(Segment::Index(idx));
                normalize_inner(item, ignore, unordered, path);
                path.pop();
            }
            if unordered.iter().any(|p| p.matches(path)) {
                items.sort_by_key(canonical_key);
            }
        }
        _ => {}
    }
}

/// Stable ordering key for order-insensitive arrays. Serialising is enough here: serde_json
/// preserves object key order as inserted, so we sort keys first.
fn canonical_key(value: &Value) -> String {
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let mut out = serde_json::Map::new();
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                for k in keys {
                    out.insert(k.clone(), sorted(&map[k]));
                }
                Value::Object(out)
            }
            Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
            other => other.clone(),
        }
    }
    sorted(value).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn p(src: &str) -> Pattern {
        Pattern::parse(src).unwrap()
    }

    #[test]
    fn parses_and_matches() {
        assert!(p("$.timestamp").matches(&[Segment::Key("timestamp".into())]));
        assert!(p("timestamp").matches(&[Segment::Key("timestamp".into())]));
        assert!(p("items[*].id").matches(&[
            Segment::Key("items".into()),
            Segment::Index(3),
            Segment::Key("id".into())
        ]));
        assert!(!p("items[0].id").matches(&[
            Segment::Key("items".into()),
            Segment::Index(3),
            Segment::Key("id".into())
        ]));
        assert!(p("*.updated_at").matches(&[
            Segment::Key("anything".into()),
            Segment::Key("updated_at".into())
        ]));
        assert!(p("$.debug.**").matches(&[
            Segment::Key("debug".into()),
            Segment::Key("a".into()),
            Segment::Index(1)
        ]));
        // `**` also matches nothing at all, so a subtree pattern covers its own root.
        assert!(p("$.debug.**").matches(&[Segment::Key("debug".into())]));
        assert!(!p("$.debug.**").matches(&[Segment::Key("other".into())]));
        // A prefix is not a match; the whole path must be consumed.
        assert!(!p("$.a").matches(&[Segment::Key("a".into()), Segment::Key("b".into())]));
    }

    #[test]
    fn double_star_reaches_any_depth() {
        let pattern = p("$.**.updated_at");
        assert!(pattern.matches(&[Segment::Key("updated_at".into())]));
        assert!(pattern.matches(&[
            Segment::Key("items".into()),
            Segment::Index(0),
            Segment::Key("updated_at".into())
        ]));
        assert!(!pattern.matches(&[Segment::Key("items".into()), Segment::Index(0)]));
    }

    #[test]
    fn bare_dollar_is_the_whole_body() {
        let root = p("$");
        assert!(root.matches(&[]));
        assert!(!root.matches(&[Segment::Key("a".into())]));
    }

    #[test]
    fn root_array_can_be_declared_unordered() {
        let mut left = json!([{"id": 2}, {"id": 1}]);
        let mut right = json!([{"id": 1}, {"id": 2}]);
        let unordered = vec![p("$")];
        normalize(&mut left, &[], &unordered);
        normalize(&mut right, &[], &unordered);
        assert_eq!(left, right);
    }

    #[test]
    fn rejects_garbage() {
        assert!(Pattern::parse("").is_err());
        assert!(Pattern::parse("a..b").is_err());
        assert!(Pattern::parse("a[1").is_err());
        assert!(Pattern::parse("a[x]").is_err());
    }

    #[test]
    fn normalize_drops_ignored_and_sorts_unordered() {
        let mut left = json!({
            "timestamp": "2026-01-01T00:00:00Z",
            "results": [{"id": 2, "name": "b"}, {"id": 1, "name": "a"}],
        });
        let mut right = json!({
            "timestamp": "2026-08-16T03:00:00Z",
            "results": [{"id": 1, "name": "a"}, {"id": 2, "name": "b"}],
        });
        let ignore = vec![p("$.timestamp")];
        let unordered = vec![p("$.results")];
        normalize(&mut left, &ignore, &unordered);
        normalize(&mut right, &ignore, &unordered);
        assert_eq!(left, right);
    }

    #[test]
    fn ignoring_a_key_hides_presence_difference() {
        let mut left = json!({"a": 1, "extra": true});
        let mut right = json!({"a": 1});
        let ignore = vec![p("$.extra")];
        normalize(&mut left, &ignore, &[]);
        normalize(&mut right, &ignore, &[]);
        assert_eq!(left, right);
    }

    #[test]
    fn render_round_trips_readably() {
        assert_eq!(
            render_path(&[Segment::Key("items".into()), Segment::Index(2)]),
            "$.items[2]"
        );
    }
}
