//! Logging in and holding the session cookie.
//!
//! The app's auth is a SQLite-backed cookie session: POST credentials to the login route, keep the
//! `unified-session` cookie, send it on every later request. Mutating routes additionally run an
//! origin check (`verifyOrigin`), so the runner always sends an `Origin` matching the base URL —
//! see `Target::execute`.

use std::collections::BTreeMap;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::json;

use crate::manifest::{AuthConfig, AuthLevel, Body, Case, Expect};
use crate::target::{Credentials, Target};

/// Read credentials for one level. `UMC_USER_USERNAME` / `UMC_USER_PASSWORD` and
/// `UMC_ADMIN_USERNAME` / `UMC_ADMIN_PASSWORD`, optionally per-target-prefixed
/// (`UMC_COMPARE_ADMIN_PASSWORD`) so the two sides of a diff can have different accounts.
pub fn credentials_from_env(prefix: Option<&str>, level: AuthLevel) -> Option<Credentials> {
    credentials_from(&crate::interp::SystemEnv, prefix, level)
}

pub fn credentials_from(
    env: &dyn crate::interp::Env,
    prefix: Option<&str>,
    level: AuthLevel,
) -> Option<Credentials> {
    let level_key = match level {
        AuthLevel::Admin => "ADMIN",
        _ => "USER",
    };
    let lookup = |field: &str| -> Option<String> {
        if let Some(prefix) = prefix {
            if let Some(v) = env
                .get(&format!("UMC_{prefix}_{level_key}_{field}"))
                .filter(|v| !v.is_empty())
            {
                return Some(v);
            }
        }
        env.get(&format!("UMC_{level_key}_{field}"))
            .filter(|v| !v.is_empty())
    };
    Some(Credentials {
        username: lookup("USERNAME")?,
        password: lookup("PASSWORD")?,
    })
}

/// Log in and store the session cookie on the target. Verifies the account actually holds the role
/// the level claims, so an admin-only case can never "pass" because a plain user got redirected in
/// exactly the way an anonymous caller would be.
pub async fn login(target: &mut Target, cfg: &AuthConfig, level: AuthLevel) -> Result<()> {
    let creds = match level {
        AuthLevel::Anonymous => return Ok(()),
        AuthLevel::User => target.user_creds.clone(),
        AuthLevel::Admin => target.admin_creds.clone(),
    }
    .ok_or_else(|| anyhow!("no credentials configured for {}", level.as_str()))?;

    let case = Case {
        id: format!("__login_{}", level.as_str()),
        description: None,
        method: "POST".into(),
        path: cfg.login_path.clone(),
        query: BTreeMap::new(),
        auth: AuthLevel::Anonymous,
        tier: crate::manifest::Tier::Read,
        tags: vec![],
        headers: BTreeMap::new(),
        body: Some(Body::Json(
            json!({ "username": creds.username, "password": creds.password }),
        )),
        send_origin: Some(true),
        origin: None,
        timeout_ms: None,
        expect: Expect::default(),
        compare: Default::default(),
    };

    let res = target
        .execute(&case, &BTreeMap::new(), std::time::Duration::from_secs(30))
        .await
        .with_context(|| format!("login request to {}", target.name))?;

    if res.status == 403 {
        bail!(
            "{}: login rejected with 403 — the Origin `{}` is not in the app's allowlist \
             (NEXT_PUBLIC_APP_URL / ADDITIONAL_ALLOWED_ORIGINS). Set UMC_ORIGIN to an allowed value.",
            target.name,
            target.origin
        );
    }
    if res.status != 200 {
        bail!(
            "{}: login as {} failed with status {} (body: {})",
            target.name,
            level.as_str(),
            res.status,
            truncate(&res.text, 200)
        );
    }
    if res
        .json
        .as_ref()
        .and_then(|v| v.get("requiresPasswordChange"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        bail!(
            "{}: the {} account must change its password before it can be used by the suite",
            target.name,
            level.as_str()
        );
    }

    let cookie = res
        .cookie(&cfg.cookie_name)
        .and_then(|raw| raw.split(';').next())
        .map(|pair| pair.trim().to_string())
        .ok_or_else(|| {
            anyhow!(
                "{}: login succeeded but no `{}` cookie was set",
                target.name,
                cfg.cookie_name
            )
        })?;

    match level {
        AuthLevel::User => target.sessions.user = Some(cookie),
        AuthLevel::Admin => target.sessions.admin = Some(cookie),
        AuthLevel::Anonymous => {}
    }

    verify_role(target, cfg, level).await
}

async fn verify_role(target: &Target, cfg: &AuthConfig, level: AuthLevel) -> Result<()> {
    let case = Case {
        id: format!("__whoami_{}", level.as_str()),
        description: None,
        method: "GET".into(),
        path: cfg.identity_path.clone(),
        query: BTreeMap::new(),
        auth: level,
        tier: crate::manifest::Tier::Read,
        tags: vec![],
        headers: BTreeMap::new(),
        body: None,
        send_origin: Some(false),
        origin: None,
        timeout_ms: None,
        expect: Expect::default(),
        compare: Default::default(),
    };
    let res = target
        .execute(&case, &BTreeMap::new(), std::time::Duration::from_secs(30))
        .await?;
    if res.status != 200 {
        bail!(
            "{}: session established but {} returned {}",
            target.name,
            cfg.identity_path,
            res.status
        );
    }
    let role = res
        .json
        .as_ref()
        .and_then(|v| v.pointer(&cfg.role_pointer))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if level == AuthLevel::Admin && role != "admin" {
        bail!(
            "{}: UMC_ADMIN_* account has role `{}`, not admin — admin-only cases would produce \
             misleading results",
            target.name,
            role
        );
    }
    if level == AuthLevel::User && role == "admin" {
        bail!(
            "{}: UMC_USER_* account is an admin — the user tier must be a non-admin account or the \
             admin-gating cases prove nothing",
            target.name
        );
    }
    Ok(())
}

fn truncate(text: &str, max: usize) -> String {
    if text.len() <= max {
        text.to_string()
    } else {
        format!("{}…", &text[..max])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncates_long_bodies() {
        assert_eq!(truncate("abc", 10), "abc");
        assert_eq!(truncate("abcdef", 3), "abc…");
    }

    #[test]
    fn credentials_need_both_halves() {
        let env = BTreeMap::from([("UMC_USER_USERNAME".to_string(), "tester".to_string())]);
        assert!(credentials_from(&env, None, AuthLevel::User).is_none());
    }

    #[test]
    fn per_target_prefix_wins_then_falls_back() {
        let env = BTreeMap::from([
            ("UMC_ADMIN_USERNAME".to_string(), "base-admin".to_string()),
            ("UMC_ADMIN_PASSWORD".to_string(), "base-pw".to_string()),
            (
                "UMC_COMPARE_ADMIN_USERNAME".to_string(),
                "rust-admin".to_string(),
            ),
        ]);
        let creds = credentials_from(&env, Some("COMPARE"), AuthLevel::Admin).unwrap();
        assert_eq!(creds.username, "rust-admin");
        assert_eq!(creds.password, "base-pw");
    }
}
