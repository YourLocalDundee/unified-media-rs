//! Human and machine output.

use std::io::Write;

use serde::Serialize;

use crate::runner::{Outcome, Status};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Summary {
    pub passed: usize,
    pub failed: usize,
    pub skipped: usize,
}

impl Summary {
    pub fn of(outcomes: &[Outcome]) -> Summary {
        let mut summary = Summary::default();
        for outcome in outcomes {
            match outcome.status {
                Status::Pass => summary.passed += 1,
                Status::Fail => summary.failed += 1,
                Status::Skip => summary.skipped += 1,
            }
        }
        summary
    }

    pub fn total(&self) -> usize {
        self.passed + self.failed + self.skipped
    }

    /// 0 when nothing failed. Skips do not fail the run on their own — `--require-auth` is how a
    /// caller says a skipped tier is unacceptable.
    pub fn exit_code(&self) -> i32 {
        if self.failed > 0 {
            1
        } else {
            0
        }
    }
}

#[derive(Debug, Serialize)]
struct JsonOutcome<'a> {
    id: &'a str,
    method: &'a str,
    path: &'a str,
    auth: &'a str,
    tier: &'a str,
    status: &'a str,
    elapsed_ms: u64,
    messages: &'a [String],
    #[serde(skip_serializing_if = "Vec::is_empty")]
    differences: Vec<JsonDifference<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    differences_truncated: Option<usize>,
}

#[derive(Debug, Serialize)]
struct JsonDifference<'a> {
    path: &'a str,
    left: &'a str,
    right: &'a str,
}

#[derive(Debug, Serialize)]
struct JsonReport<'a> {
    mode: &'a str,
    targets: Vec<String>,
    passed: usize,
    failed: usize,
    skipped: usize,
    cases: Vec<JsonOutcome<'a>>,
}

pub fn status_label(status: Status) -> &'static str {
    match status {
        Status::Pass => "pass",
        Status::Fail => "fail",
        Status::Skip => "skip",
    }
}

pub fn write_human(
    out: &mut dyn Write,
    outcomes: &[Outcome],
    verbose: bool,
) -> std::io::Result<()> {
    for outcome in outcomes {
        let marker = match outcome.status {
            Status::Pass => "PASS",
            Status::Fail => "FAIL",
            Status::Skip => "SKIP",
        };
        if outcome.status == Status::Pass && !verbose {
            writeln!(
                out,
                "{marker} {:<34} {} {} ({}ms)",
                outcome.id, outcome.method, outcome.path, outcome.elapsed_ms
            )?;
            continue;
        }
        writeln!(
            out,
            "{marker} {:<34} {} {} [{}/{}] ({}ms)",
            outcome.id,
            outcome.method,
            outcome.path,
            outcome.auth.as_str(),
            outcome.tier.as_str(),
            outcome.elapsed_ms
        )?;
        for message in &outcome.messages {
            writeln!(out, "       - {message}")?;
        }
        if let Some(diff) = &outcome.diff {
            for difference in &diff.differences {
                writeln!(
                    out,
                    "       ~ {}: {} != {}",
                    difference.path, difference.left, difference.right
                )?;
            }
            if diff.truncated > 0 {
                writeln!(out, "       ~ …and {} more differences", diff.truncated)?;
            }
        }
    }
    let summary = Summary::of(outcomes);
    writeln!(
        out,
        "\n{} cases: {} passed, {} failed, {} skipped",
        summary.total(),
        summary.passed,
        summary.failed,
        summary.skipped
    )?;
    Ok(())
}

pub fn write_json(
    path: &std::path::Path,
    mode: &str,
    targets: Vec<String>,
    outcomes: &[Outcome],
) -> anyhow::Result<()> {
    let summary = Summary::of(outcomes);
    let report = JsonReport {
        mode,
        targets,
        passed: summary.passed,
        failed: summary.failed,
        skipped: summary.skipped,
        cases: outcomes
            .iter()
            .map(|outcome| JsonOutcome {
                id: &outcome.id,
                method: &outcome.method,
                path: &outcome.path,
                auth: outcome.auth.as_str(),
                tier: outcome.tier.as_str(),
                status: status_label(outcome.status),
                elapsed_ms: outcome.elapsed_ms,
                messages: &outcome.messages,
                differences: outcome
                    .diff
                    .iter()
                    .flat_map(|d| d.differences.iter())
                    .map(|d| JsonDifference {
                        path: &d.path,
                        left: &d.left,
                        right: &d.right,
                    })
                    .collect(),
                differences_truncated: outcome
                    .diff
                    .as_ref()
                    .map(|d| d.truncated)
                    .filter(|t| *t > 0),
            })
            .collect(),
    };
    std::fs::write(path, serde_json::to_vec_pretty(&report)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{AuthLevel, Tier};

    fn outcome(id: &str, status: Status, messages: &[&str]) -> Outcome {
        Outcome {
            id: id.into(),
            method: "GET".into(),
            path: "/api/x".into(),
            auth: AuthLevel::Anonymous,
            tier: Tier::Read,
            status,
            messages: messages.iter().map(|m| m.to_string()).collect(),
            elapsed_ms: 3,
            diff: None,
        }
    }

    #[test]
    fn summary_counts_and_exit_code() {
        let outcomes = vec![
            outcome("a", Status::Pass, &[]),
            outcome("b", Status::Skip, &["no creds"]),
        ];
        let summary = Summary::of(&outcomes);
        assert_eq!((summary.passed, summary.failed, summary.skipped), (1, 0, 1));
        assert_eq!(summary.exit_code(), 0);

        let with_failure = vec![outcome("c", Status::Fail, &["boom"])];
        assert_eq!(Summary::of(&with_failure).exit_code(), 1);
    }

    #[test]
    fn human_output_lists_failure_messages() {
        let outcomes = vec![
            outcome("health.ok", Status::Pass, &[]),
            outcome("auth.me", Status::Fail, &["status: expected 401, got 500"]),
        ];
        let mut buf = Vec::new();
        write_human(&mut buf, &outcomes, false).unwrap();
        let text = String::from_utf8(buf).unwrap();
        assert!(text.contains("PASS health.ok"));
        assert!(text.contains("- status: expected 401, got 500"));
        assert!(text.contains("2 cases: 1 passed, 1 failed, 0 skipped"));
    }

    #[test]
    fn json_report_round_trips() {
        let dir = std::env::temp_dir().join(format!("um-contract-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("report.json");
        let outcomes = vec![outcome("a", Status::Fail, &["nope"])];
        write_json(&path, "run", vec!["A".into()], &outcomes).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["failed"], 1);
        assert_eq!(value["cases"][0]["status"], "fail");
        std::fs::remove_dir_all(&dir).ok();
    }
}
