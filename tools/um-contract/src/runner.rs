//! Case selection, session setup and execution.

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{bail, Result};

use crate::assertions;
use crate::compare::{self, DiffReport};
use crate::interp::{expand_case, Env};
use crate::manifest::{AuthLevel, Case, CompareRules, Manifest, Tier};
use crate::target::Target;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Pass,
    Fail,
    Skip,
}

#[derive(Debug, Clone)]
pub struct Outcome {
    pub id: String,
    pub method: String,
    pub path: String,
    pub auth: AuthLevel,
    pub tier: Tier,
    pub status: Status,
    /// Assertion failures, or the reason for a skip.
    pub messages: Vec<String>,
    pub elapsed_ms: u64,
    /// Populated in compare mode.
    pub diff: Option<DiffReport>,
}

#[derive(Debug, Clone, Default)]
pub struct Selection {
    pub tiers: Vec<Tier>,
    pub id_filter: Option<String>,
    pub tags: Vec<String>,
    /// Cases carrying any of these tags are dropped. Shadow runs use it to drop the cases that are
    /// about the TS app's own gating (`ts-gate`) and cannot be true of a bare service.
    pub exclude_tags: Vec<String>,
}

impl Selection {
    pub fn read_only() -> Selection {
        Selection {
            tiers: vec![Tier::Read],
            ..Default::default()
        }
    }

    pub fn includes_mutating(&self) -> bool {
        self.tiers.contains(&Tier::Mutate)
    }

    pub fn matches(&self, case: &Case) -> bool {
        if !self.tiers.contains(&case.tier) {
            return false;
        }
        if let Some(filter) = &self.id_filter {
            if !case.id.contains(filter.as_str()) {
                return false;
            }
        }
        if !self.tags.is_empty() && !self.tags.iter().any(|t| case.tags.contains(t)) {
            return false;
        }
        if self.exclude_tags.iter().any(|t| case.tags.contains(t)) {
            return false;
        }
        true
    }
}

/// Refuse to point the mutating tier anywhere it was not explicitly allowed. Mutating cases add
/// torrents, create requests and delete rows; production is not a test target.
///
/// This is an ALLOWLIST and it fails closed. It used to be a denylist naming the live host, which
/// had two problems: the repo had to carry a real deployment hostname, and the guard silently
/// stopped protecting anything the day that hostname changed — which is exactly what happened when
/// the app moved to a new public name. An allowlist cannot rot that way: a host nobody listed is
/// refused, whatever it is called.
pub fn guard_mutating(host: &str, allowed: &[String]) -> Result<()> {
    if !allowed.iter().any(|a| a.eq_ignore_ascii_case(host)) {
        bail!(
            "refusing to run the mutating tier against `{host}`: it is not in \
             UMC_MUTATING_ALLOW_HOSTS (default: loopback only). Point --base-url at a test stack, \
             or list the host explicitly if you are certain it is disposable."
        );
    }
    Ok(())
}

/// Hosts the mutating tier may write to. Loopback only unless the operator says otherwise, so an
/// unconfigured run can never reach a deployment.
pub fn mutating_allowed_hosts_from_env() -> Vec<String> {
    match std::env::var("UMC_MUTATING_ALLOW_HOSTS") {
        Ok(raw) => raw
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        Err(_) => vec![
            "localhost".to_string(),
            "127.0.0.1".to_string(),
            "::1".to_string(),
        ],
    }
}

/// Auth levels actually needed by the selected cases.
pub fn required_levels(manifest: &Manifest, selection: &Selection) -> Vec<AuthLevel> {
    let mut levels = Vec::new();
    for case in manifest.cases.iter().filter(|c| selection.matches(c)) {
        if case.auth != AuthLevel::Anonymous && !levels.contains(&case.auth) {
            levels.push(case.auth);
        }
    }
    levels
}

/// Log in for every level the selection needs. Returns the levels that could not be established,
/// with a reason; those cases are skipped rather than reported as passing.
pub async fn establish_sessions(
    target: &mut Target,
    manifest: &Manifest,
    selection: &Selection,
    require_auth: bool,
) -> Result<BTreeMap<String, String>> {
    let mut unavailable = BTreeMap::new();
    if target.auth_mode == crate::target::AuthMode::None {
        // The target has no auth of its own (a bare Rust service on the internal network). Cases
        // still run, just without a session cookie.
        return Ok(unavailable);
    }
    for level in required_levels(manifest, selection) {
        let has_creds = match level {
            AuthLevel::Admin => target.admin_creds.is_some(),
            AuthLevel::User => target.user_creds.is_some(),
            AuthLevel::Anonymous => true,
        };
        if !has_creds {
            let reason = format!(
                "no credentials in the environment for the {} tier (set UMC_{}_USERNAME / \
                 UMC_{}_PASSWORD)",
                level.as_str(),
                level.as_str().to_uppercase(),
                level.as_str().to_uppercase()
            );
            if require_auth {
                bail!("{}: {reason}", target.name);
            }
            unavailable.insert(level.as_str().to_string(), reason);
            continue;
        }
        // A login that fails with credentials present is a real fault, not a skip.
        crate::auth::login(target, &manifest.auth, level).await?;
    }
    Ok(unavailable)
}

/// Run the selection against one target.
pub async fn run(
    target: &Target,
    manifest: &Manifest,
    selection: &Selection,
    env: &dyn Env,
    unavailable: &BTreeMap<String, String>,
) -> Vec<Outcome> {
    let mut outcomes = Vec::new();
    for case in manifest.cases.iter().filter(|c| selection.matches(c)) {
        outcomes.push(run_one(target, manifest, case, env, unavailable).await);
    }
    outcomes
}

async fn run_one(
    target: &Target,
    manifest: &Manifest,
    case: &Case,
    env: &dyn Env,
    unavailable: &BTreeMap<String, String>,
) -> Outcome {
    let mut outcome = Outcome {
        id: case.id.clone(),
        method: case.method.to_ascii_uppercase(),
        path: case.path.clone(),
        auth: case.auth,
        tier: case.tier,
        status: Status::Pass,
        messages: Vec::new(),
        elapsed_ms: 0,
        diff: None,
    };

    if let Some(reason) = unavailable.get(case.auth.as_str()) {
        outcome.status = Status::Skip;
        outcome.messages.push(reason.clone());
        return outcome;
    }

    let (expanded, missing) = expand_case(case, env);
    if !missing.is_empty() {
        outcome.status = Status::Skip;
        outcome.messages.push(format!(
            "unset environment variables: {}",
            missing.join(", ")
        ));
        return outcome;
    }

    let timeout =
        Duration::from_millis(expanded.timeout_ms.unwrap_or(manifest.defaults.timeout_ms));
    match target
        .execute(&expanded, &manifest.defaults.headers, timeout)
        .await
    {
        Ok(captured) => {
            outcome.elapsed_ms = captured.elapsed_ms;
            let failures = assertions::check(&expanded.expect, &captured);
            if !failures.is_empty() {
                outcome.status = Status::Fail;
                outcome.messages = failures;
            }
        }
        Err(err) => {
            outcome.status = Status::Fail;
            outcome.messages.push(format!("request failed: {err}"));
        }
    }
    outcome
}

/// Run the selection against two targets and diff the responses. Assertions are still evaluated on
/// both sides; a case fails if either side breaks the contract or the two differ beyond tolerance.
pub async fn run_compare(
    left: &Target,
    right: &Target,
    manifest: &Manifest,
    selection: &Selection,
    env: &dyn Env,
    unavailable_left: &BTreeMap<String, String>,
    unavailable_right: &BTreeMap<String, String>,
) -> Vec<Outcome> {
    let mut outcomes = Vec::new();
    for case in manifest.cases.iter().filter(|c| selection.matches(c)) {
        let mut outcome = Outcome {
            id: case.id.clone(),
            method: case.method.to_ascii_uppercase(),
            path: case.path.clone(),
            auth: case.auth,
            tier: case.tier,
            status: Status::Pass,
            messages: Vec::new(),
            elapsed_ms: 0,
            diff: None,
        };

        let blocked = unavailable_left
            .get(case.auth.as_str())
            .or_else(|| unavailable_right.get(case.auth.as_str()));
        if let Some(reason) = blocked {
            outcome.status = Status::Skip;
            outcome.messages.push(reason.clone());
            outcomes.push(outcome);
            continue;
        }

        let (expanded, missing) = expand_case(case, env);
        if !missing.is_empty() {
            outcome.status = Status::Skip;
            outcome.messages.push(format!(
                "unset environment variables: {}",
                missing.join(", ")
            ));
            outcomes.push(outcome);
            continue;
        }

        let timeout =
            Duration::from_millis(expanded.timeout_ms.unwrap_or(manifest.defaults.timeout_ms));
        let left_res = left
            .execute(&expanded, &manifest.defaults.headers, timeout)
            .await;
        let right_res = right
            .execute(&expanded, &manifest.defaults.headers, timeout)
            .await;

        match (left_res, right_res) {
            (Ok(l), Ok(r)) => {
                outcome.elapsed_ms = l.elapsed_ms.max(r.elapsed_ms);
                for (label, cap) in [(&left.name, &l), (&right.name, &r)] {
                    for failure in assertions::check(&expanded.expect, cap) {
                        outcome.status = Status::Fail;
                        outcome.messages.push(format!("[{label}] {failure}"));
                    }
                }
                let rules = CompareRules::merge(&manifest.defaults.compare, &expanded.compare);
                match compare::compare(&l, &r, &rules) {
                    Ok(report) => {
                        if !report.is_match() {
                            outcome.status = Status::Fail;
                            outcome.messages.push(format!(
                                "{} differences between {} and {}",
                                report.differences.len() + report.truncated,
                                left.name,
                                right.name
                            ));
                        }
                        outcome.diff = Some(report);
                    }
                    Err(err) => {
                        outcome.status = Status::Fail;
                        outcome.messages.push(format!("compare failed: {err}"));
                    }
                }
            }
            (l, r) => {
                outcome.status = Status::Fail;
                if let Err(err) = l {
                    outcome
                        .messages
                        .push(format!("[{}] request failed: {err}", left.name));
                }
                if let Err(err) = r {
                    outcome
                        .messages
                        .push(format!("[{}] request failed: {err}", right.name));
                }
            }
        }
        outcomes.push(outcome);
    }
    outcomes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::Expect;

    fn case(id: &str, tier: Tier, auth: AuthLevel, tags: &[&str]) -> Case {
        Case {
            id: id.into(),
            description: None,
            method: "GET".into(),
            path: "/api/x".into(),
            query: Default::default(),
            auth,
            tier,
            tags: tags.iter().map(|s| s.to_string()).collect(),
            headers: Default::default(),
            body: None,
            send_origin: None,
            origin: None,
            timeout_ms: None,
            expect: Expect::default(),
            compare: Default::default(),
        }
    }

    #[test]
    fn default_selection_excludes_mutating_cases() {
        let selection = Selection::read_only();
        assert!(selection.matches(&case("a", Tier::Read, AuthLevel::Anonymous, &[])));
        assert!(!selection.matches(&case("b", Tier::Mutate, AuthLevel::Anonymous, &[])));
        assert!(!selection.includes_mutating());
    }

    #[test]
    fn filters_by_id_and_tag() {
        let selection = Selection {
            tiers: vec![Tier::Read],
            id_filter: Some("auth".into()),
            tags: vec!["smoke".into()],
            exclude_tags: vec![],
        };
        assert!(selection.matches(&case(
            "auth.me",
            Tier::Read,
            AuthLevel::Anonymous,
            &["smoke"]
        )));
        assert!(!selection.matches(&case(
            "auth.me",
            Tier::Read,
            AuthLevel::Anonymous,
            &["slow"]
        )));
        assert!(!selection.matches(&case(
            "health.ok",
            Tier::Read,
            AuthLevel::Anonymous,
            &["smoke"]
        )));
    }

    #[test]
    fn excluded_tags_drop_cases() {
        let selection = Selection {
            tiers: vec![Tier::Read],
            exclude_tags: vec!["ts-gate".into()],
            ..Default::default()
        };
        assert!(selection.matches(&case("a", Tier::Read, AuthLevel::Anonymous, &[])));
        assert!(!selection.matches(&case("b", Tier::Read, AuthLevel::Anonymous, &["ts-gate"])));
    }

    #[test]
    fn protected_host_blocks_mutating_runs() {
        let allowed = vec!["localhost".to_string()];
        assert!(guard_mutating("localhost", &allowed).is_ok());
        let err = guard_mutating("a-deployment.example", &allowed).unwrap_err();
        assert!(err.to_string().contains("refusing"));
    }

    #[test]
    fn required_levels_only_covers_selected_cases() {
        let manifest = Manifest {
            version: 1,
            defaults: Default::default(),
            auth: Default::default(),
            cases: vec![
                case("a", Tier::Read, AuthLevel::User, &[]),
                case("b", Tier::Mutate, AuthLevel::Admin, &[]),
            ],
        };
        assert_eq!(
            required_levels(&manifest, &Selection::read_only()),
            vec![AuthLevel::User]
        );
        let both = Selection {
            tiers: vec![Tier::Read, Tier::Mutate],
            ..Default::default()
        };
        assert_eq!(
            required_levels(&manifest, &both),
            vec![AuthLevel::User, AuthLevel::Admin]
        );
    }
}
