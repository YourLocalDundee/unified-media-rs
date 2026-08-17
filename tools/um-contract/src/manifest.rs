//! Declarative case definitions.
//!
//! A manifest is TOML or JSON deserialising into [`Manifest`]. It is written by hand today and
//! generated from `contracts/openapi.yaml` later; the mapping from an OpenAPI operation to a
//! [`Case`] is documented in `tools/um-contract/README.md`. Keep the two in step: any field added
//! here needs a source in the spec (a standard field or the `x-um-contract` extension).

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// Manifest format version. Bump when the shape changes incompatibly.
    pub version: u32,
    #[serde(default)]
    pub defaults: Defaults,
    #[serde(default)]
    pub auth: AuthConfig,
    #[serde(default, rename = "case")]
    pub cases: Vec<Case>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Defaults {
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    /// Headers added to every request (case headers win on conflict).
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// Comparison tolerance applied to every case; case rules are merged on top.
    #[serde(default)]
    pub compare: CompareRules,
}

impl Default for Defaults {
    fn default() -> Self {
        Self {
            timeout_ms: default_timeout_ms(),
            headers: BTreeMap::new(),
            compare: CompareRules::default(),
        }
    }
}

fn default_timeout_ms() -> u64 {
    15_000
}

/// How the runner obtains a session. Kept in the manifest so the runner stays generic: when the
/// Rust API takes over these paths, the cookie name and login route are still whatever the
/// contract says they are.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AuthConfig {
    pub login_path: String,
    pub identity_path: String,
    pub cookie_name: String,
    /// JSON pointer into the identity response holding the role, e.g. `/role`.
    pub role_pointer: String,
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            login_path: "/api/auth/login".into(),
            identity_path: "/api/auth/me".into(),
            cookie_name: "unified-session".into(),
            role_pointer: "/role".into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthLevel {
    #[default]
    Anonymous,
    User,
    Admin,
}

impl AuthLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            AuthLevel::Anonymous => "anonymous",
            AuthLevel::User => "user",
            AuthLevel::Admin => "admin",
        }
    }
}

/// Read-only cases run by default. Everything that changes server state sits in `mutate` and only
/// runs when explicitly asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    #[default]
    Read,
    Mutate,
}

impl Tier {
    pub fn as_str(self) -> &'static str {
        match self {
            Tier::Read => "read",
            Tier::Mutate => "mutate",
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Body {
    Json(Value),
    Form(BTreeMap<String, String>),
    Text(String),
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Case {
    pub id: String,
    #[serde(default)]
    pub description: Option<String>,
    pub method: String,
    pub path: String,
    #[serde(default)]
    pub query: BTreeMap<String, String>,
    #[serde(default)]
    pub auth: AuthLevel,
    #[serde(default)]
    pub tier: Tier,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub body: Option<Body>,
    /// Send an `Origin` header. Defaults to true for state-mutating methods, because that is what a
    /// browser does and what the app's CSRF check inspects. Set false to assert the reject path.
    #[serde(default)]
    pub send_origin: Option<bool>,
    /// Origin value override, for the "wrong origin is rejected" case.
    #[serde(default)]
    pub origin: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub expect: Expect,
    #[serde(default)]
    pub compare: CompareRules,
}

impl Case {
    pub fn sends_origin(&self) -> bool {
        self.send_origin
            .unwrap_or_else(|| !matches!(self.method.to_ascii_uppercase().as_str(), "GET" | "HEAD"))
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Expect {
    pub status: Option<u16>,
    pub status_in: Option<Vec<u16>>,
    /// Substring match against the `content-type` header.
    pub content_type: Option<String>,
    /// Exact match against the `Location` header reduced to path + query.
    pub location: Option<String>,
    pub location_starts_with: Option<String>,
    /// Type shape the body must satisfy. See `assertions::check_shape`.
    pub body_shape: Option<Value>,
    /// Deep subset: every key/value here must be present in the body with an equal value.
    pub body_subset: Option<Value>,
    pub body_contains: Option<String>,
    /// Reject keys the shape does not mention. Off by default: the contract is a floor, and a Rust
    /// service adding a field is caught by compare mode, not by the shape check.
    #[serde(default)]
    pub shape_strict: bool,
    pub set_cookie: Option<CookieExpect>,
    pub max_ms: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CookieExpect {
    pub name: String,
    #[serde(default = "yes")]
    pub present: bool,
    pub http_only: Option<bool>,
    pub same_site: Option<String>,
    pub path: Option<String>,
}

fn yes() -> bool {
    true
}

/// Tolerance for two-target comparison. Paths use a small dotted syntax handled by
/// [`crate::jsonpath`]: `items[*].id`, `$.timestamp`, `*.updated_at`.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CompareRules {
    /// Drop these paths from both sides before diffing (timestamps, generated ids).
    #[serde(default)]
    pub ignore: Vec<String>,
    /// Arrays at these paths are order-insensitive.
    #[serde(default)]
    pub unordered: Vec<String>,
    /// Do not fail when only the status differs (rarely wanted; explicit on purpose).
    #[serde(default)]
    pub ignore_status: Option<bool>,
    /// Absolute tolerance for numeric leaves.
    #[serde(default)]
    pub numeric_tolerance: Option<f64>,
    /// Skip the body diff entirely — for endpoints whose payload is legitimately non-deterministic
    /// (live torrent state, TMDB pass-through). Status is still compared.
    #[serde(default)]
    pub ignore_body: Option<bool>,
}

impl CompareRules {
    /// Case rules layered over manifest defaults: path lists concatenate, scalars override.
    pub fn merge(defaults: &CompareRules, case: &CompareRules) -> CompareRules {
        let mut ignore = defaults.ignore.clone();
        ignore.extend(case.ignore.iter().cloned());
        let mut unordered = defaults.unordered.clone();
        unordered.extend(case.unordered.iter().cloned());
        CompareRules {
            ignore,
            unordered,
            ignore_status: case.ignore_status.or(defaults.ignore_status),
            numeric_tolerance: case.numeric_tolerance.or(defaults.numeric_tolerance),
            ignore_body: case.ignore_body.or(defaults.ignore_body),
        }
    }
}

impl Manifest {
    pub fn load(path: &Path) -> Result<Manifest> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading manifest {}", path.display()))?;
        let manifest: Manifest = match path.extension().and_then(|e| e.to_str()) {
            Some("json") => serde_json::from_str(&text)
                .with_context(|| format!("parsing {} as JSON", path.display()))?,
            _ => toml::from_str(&text)
                .with_context(|| format!("parsing {} as TOML", path.display()))?,
        };
        manifest.validate()?;
        Ok(manifest)
    }

    /// Structural checks that do not need a network: unique ids, known methods, absolute paths,
    /// well-formed compare paths, coherent expectations.
    pub fn validate(&self) -> Result<()> {
        if self.version != 1 {
            bail!("unsupported manifest version {} (expected 1)", self.version);
        }
        let mut seen: BTreeMap<&str, ()> = BTreeMap::new();
        for case in &self.cases {
            if seen.insert(case.id.as_str(), ()).is_some() {
                bail!("duplicate case id `{}`", case.id);
            }
            let method = case.method.to_ascii_uppercase();
            if !matches!(
                method.as_str(),
                "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE" | "OPTIONS"
            ) {
                bail!("case `{}`: unsupported method `{}`", case.id, case.method);
            }
            if !case.path.starts_with('/') {
                bail!("case `{}`: path must start with `/`", case.id);
            }
            if case.tier == Tier::Read && !matches!(method.as_str(), "GET" | "HEAD" | "OPTIONS") {
                // A POST that only reads (search-style) is legitimate, but it has to say so.
                if !case.tags.iter().any(|t| t == "safe-post") {
                    bail!(
                        "case `{}`: {} in the read tier needs tag `safe-post` to confirm it does \
                         not change state",
                        case.id,
                        method
                    );
                }
            }
            if case.expect.status.is_none()
                && case.expect.status_in.is_none()
                && case.expect.body_shape.is_none()
                && case.expect.body_subset.is_none()
                && case.expect.body_contains.is_none()
            {
                bail!("case `{}`: expectation block asserts nothing", case.id);
            }
            for pattern in case
                .compare
                .ignore
                .iter()
                .chain(case.compare.unordered.iter())
            {
                crate::jsonpath::Pattern::parse(pattern)
                    .with_context(|| format!("case `{}`: bad compare path", case.id))?;
            }
        }
        for pattern in self
            .defaults
            .compare
            .ignore
            .iter()
            .chain(self.defaults.compare.unordered.iter())
        {
            crate::jsonpath::Pattern::parse(pattern).context("defaults.compare: bad path")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(src: &str) -> Result<Manifest> {
        let m: Manifest = toml::from_str(src)?;
        m.validate()?;
        Ok(m)
    }

    #[test]
    fn minimal_manifest_parses() {
        let m = parse(
            r#"
version = 1
[[case]]
id = "health"
method = "GET"
path = "/api/health"
expect.status = 200
"#,
        )
        .unwrap();
        assert_eq!(m.cases.len(), 1);
        assert_eq!(m.cases[0].auth, AuthLevel::Anonymous);
        assert_eq!(m.cases[0].tier, Tier::Read);
        assert_eq!(m.auth.cookie_name, "unified-session");
        assert!(!m.cases[0].sends_origin());
    }

    #[test]
    fn duplicate_ids_rejected() {
        let err = parse(
            r#"
version = 1
[[case]]
id = "a"
method = "GET"
path = "/x"
expect.status = 200
[[case]]
id = "a"
method = "GET"
path = "/y"
expect.status = 200
"#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("duplicate case id"));
    }

    #[test]
    fn unsafe_method_cannot_sit_in_read_tier() {
        let err = parse(
            r#"
version = 1
[[case]]
id = "a"
method = "POST"
path = "/x"
expect.status = 200
"#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("safe-post"));
        // ...unless it is tagged as a read-only POST.
        parse(
            r#"
version = 1
[[case]]
id = "a"
method = "POST"
path = "/x"
tags = ["safe-post"]
expect.status = 200
"#,
        )
        .unwrap();
    }

    #[test]
    fn empty_expectation_rejected() {
        let err = parse(
            r#"
version = 1
[[case]]
id = "a"
method = "GET"
path = "/x"
"#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("asserts nothing"));
    }

    #[test]
    fn mutating_method_defaults_to_sending_origin() {
        let m = parse(
            r#"
version = 1
[[case]]
id = "a"
method = "POST"
path = "/x"
tier = "mutate"
expect.status = 200
"#,
        )
        .unwrap();
        assert!(m.cases[0].sends_origin());
    }

    #[test]
    fn compare_rules_merge() {
        let defaults = CompareRules {
            ignore: vec!["$.timestamp".into()],
            numeric_tolerance: Some(0.5),
            ..Default::default()
        };
        let case = CompareRules {
            ignore: vec!["$.id".into()],
            numeric_tolerance: Some(0.1),
            ..Default::default()
        };
        let merged = CompareRules::merge(&defaults, &case);
        assert_eq!(merged.ignore, vec!["$.timestamp", "$.id"]);
        assert_eq!(merged.numeric_tolerance, Some(0.1));
    }
}
