//! End-to-end tests for the runner itself.
//!
//! Three things get proved here, and they are the reasons the harness can be trusted before the
//! a real run:
//!   1. the shipped manifest passes clean against a target that implements the contract,
//!   2. compare mode finds real drift and does not flag the fields tolerance covers,
//!   3. the same case list reaches a real service (um-indexer) and the old app-shaped mock, and
//!      diffs them.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use um_contract::manifest::{AuthLevel, Manifest, Tier};
use um_contract::report::Summary;
use um_contract::runner::{self, Selection, Status};
use um_contract::stub::{self, StubConfig, DEFAULT_ADMIN, DEFAULT_USER};
use um_contract::target::{AuthMode, Credentials, Target};

fn manifest_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("manifests/unified-media.toml")
}

fn manifest() -> Manifest {
    Manifest::load(&manifest_path()).expect("the shipped manifest must load and validate")
}

/// The environment the manifest's `${…}` placeholders resolve against. Real runs read the process
/// environment; tests inject the stub's own throwaway credentials instead.
fn test_env() -> BTreeMap<String, String> {
    BTreeMap::from([
        ("UMC_USER_USERNAME".to_string(), DEFAULT_USER.0.to_string()),
        ("UMC_USER_PASSWORD".to_string(), DEFAULT_USER.1.to_string()),
        (
            "UMC_ADMIN_USERNAME".to_string(),
            DEFAULT_ADMIN.0.to_string(),
        ),
        (
            "UMC_ADMIN_PASSWORD".to_string(),
            DEFAULT_ADMIN.1.to_string(),
        ),
    ])
}

async fn start_stub(drift: bool) -> SocketAddr {
    let config = StubConfig {
        drift,
        ..StubConfig::default()
    };
    let (addr, _handle) = stub::spawn("127.0.0.1:0".parse().unwrap(), config)
        .await
        .expect("stub must bind");
    addr
}

fn stub_target(name: &str, addr: SocketAddr) -> Target {
    let mut target = Target::new(name, &format!("http://{addr}"), None, false).unwrap();
    target.user_creds = Some(Credentials {
        username: DEFAULT_USER.0.into(),
        password: DEFAULT_USER.1.into(),
    });
    target.admin_creds = Some(Credentials {
        username: DEFAULT_ADMIN.0.into(),
        password: DEFAULT_ADMIN.1.into(),
    });
    target
}

fn describe(outcomes: &[runner::Outcome]) -> String {
    outcomes
        .iter()
        .filter(|o| o.status != Status::Pass)
        .map(|o| {
            format!(
                "{} [{}]: {}",
                o.id,
                um_contract::report::status_label(o.status),
                o.messages.join("; ")
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn read_tier_passes_against_a_conforming_target() {
    let addr = start_stub(false).await;
    let manifest = manifest();
    let selection = Selection::read_only();
    let mut target = stub_target("stub", addr);

    let unavailable = runner::establish_sessions(&mut target, &manifest, &selection, true)
        .await
        .expect("stub logins must succeed");
    assert!(unavailable.is_empty());

    let outcomes = runner::run(&target, &manifest, &selection, &test_env(), &unavailable).await;
    let summary = Summary::of(&outcomes);
    assert_eq!(
        summary.failed,
        0,
        "unexpected failures:\n{}",
        describe(&outcomes)
    );
    assert_eq!(
        summary.skipped,
        0,
        "unexpected skips:\n{}",
        describe(&outcomes)
    );
    assert!(summary.passed >= 15, "only {} cases ran", summary.passed);
}

#[tokio::test]
async fn mutating_tier_is_opt_in_and_passes_when_selected() {
    let addr = start_stub(false).await;
    let manifest = manifest();

    // Default selection must not include a single mutating case.
    let read_only = Selection::read_only();
    assert!(!manifest
        .cases
        .iter()
        .filter(|c| read_only.matches(c))
        .any(|c| c.tier == Tier::Mutate));

    let both = Selection {
        tiers: vec![Tier::Read, Tier::Mutate],
        ..Default::default()
    };
    let mut target = stub_target("stub", addr);
    let unavailable = runner::establish_sessions(&mut target, &manifest, &both, true)
        .await
        .unwrap();
    let outcomes = runner::run(&target, &manifest, &both, &test_env(), &unavailable).await;
    let summary = Summary::of(&outcomes);
    assert_eq!(
        summary.failed,
        0,
        "unexpected failures:\n{}",
        describe(&outcomes)
    );
    assert!(
        outcomes.iter().any(|o| o.tier == Tier::Mutate),
        "the mutating tier ran no cases"
    );
}

#[tokio::test]
async fn missing_credentials_skip_rather_than_pass() {
    let addr = start_stub(false).await;
    let manifest = manifest();
    let selection = Selection::read_only();

    // A target with no credentials at all: authed cases must be reported as skipped, never as
    // passing, and the anonymous ones must still run.
    let mut target = Target::new("stub", &format!("http://{addr}"), None, false).unwrap();
    let unavailable = runner::establish_sessions(&mut target, &manifest, &selection, false)
        .await
        .unwrap();
    assert_eq!(
        unavailable.len(),
        2,
        "user and admin should both be missing"
    );

    let outcomes = runner::run(&target, &manifest, &selection, &test_env(), &unavailable).await;
    let summary = Summary::of(&outcomes);
    assert!(summary.skipped > 0);
    assert_eq!(summary.failed, 0, "{}", describe(&outcomes));
    for outcome in outcomes.iter().filter(|o| o.auth != AuthLevel::Anonymous) {
        assert_eq!(
            outcome.status,
            Status::Skip,
            "{} should be skipped",
            outcome.id
        );
    }

    // …and --require-auth turns the same situation into a hard error instead.
    let mut strict = Target::new("stub", &format!("http://{addr}"), None, false).unwrap();
    assert!(
        runner::establish_sessions(&mut strict, &manifest, &selection, true)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn compare_finds_drift_and_tolerates_volatile_fields() {
    let reference = start_stub(false).await;
    let candidate = start_stub(true).await;
    let manifest = manifest();
    let selection = Selection::read_only();

    let mut left = stub_target("ts", reference);
    let mut right = stub_target("new", candidate);
    let no_gaps = runner::establish_sessions(&mut left, &manifest, &selection, true)
        .await
        .unwrap();
    let right_gaps = runner::establish_sessions(&mut right, &manifest, &selection, true)
        .await
        .unwrap();

    let outcomes = runner::run_compare(
        &left,
        &right,
        &manifest,
        &selection,
        &test_env(),
        &no_gaps,
        &right_gaps,
    )
    .await;

    let failed: Vec<&str> = outcomes
        .iter()
        .filter(|o| o.status == Status::Fail)
        .map(|o| o.id.as_str())
        .collect();

    // The drifted stub reorders the library array and changes a count. Both must be caught.
    assert!(
        failed.contains(&"library.items.recent"),
        "reordered library items were not caught: {failed:?}"
    );
    assert!(
        failed.contains(&"library.stats.admin"),
        "changed counts were not caught: {failed:?}"
    );
    // The health timestamp differs by six years between the two stubs and must not be a finding.
    assert!(
        !failed.contains(&"health.ok"),
        "the ignored timestamp was reported as drift"
    );

    let diff = outcomes
        .iter()
        .find(|o| o.id == "library.stats.admin")
        .and_then(|o| o.diff.as_ref())
        .expect("a compare run records a diff");
    assert!(diff.differences.iter().any(|d| d.path == "$.series"));
}

#[tokio::test]
async fn identical_targets_compare_clean() {
    let a = start_stub(false).await;
    let b = start_stub(false).await;
    let manifest = manifest();
    let selection = Selection::read_only();

    let mut left = stub_target("a", a);
    let mut right = stub_target("b", b);
    let gaps_left = runner::establish_sessions(&mut left, &manifest, &selection, true)
        .await
        .unwrap();
    let gaps_right = runner::establish_sessions(&mut right, &manifest, &selection, true)
        .await
        .unwrap();

    let outcomes = runner::run_compare(
        &left,
        &right,
        &manifest,
        &selection,
        &test_env(),
        &gaps_left,
        &gaps_right,
    )
    .await;
    assert_eq!(
        Summary::of(&outcomes).failed,
        0,
        "two identical implementations differ:\n{}",
        describe(&outcomes)
    );
}

/// The Prometheus recorder is process-global and can only be installed once, so every test that
/// needs um-indexer shares one handle.
fn metrics_handle() -> metrics_exporter_prometheus::PrometheusHandle {
    static HANDLE: OnceLock<metrics_exporter_prometheus::PrometheusHandle> = OnceLock::new();
    HANDLE
        .get_or_init(|| um_indexer::metrics::init().expect("installing the Prometheus recorder"))
        .clone()
}

/// The first real cross-implementation diff: the old app-shaped mock of `/api/torznab/search` against
/// um-indexer's `/search`, the route with an implementation here to compare against.
///
/// The database has the baseline schema and no indexer rows, so the fan-out has nothing to call
/// and makes no outbound request — the case is about the envelope and the 400, which is the part
/// of the contract that has to survive the move. Result counts are deliberately outside the diff:
/// only one of the live database's 24 enabled indexers is a torznab type today, the other 23 are
/// native adapters um-indexer reports as skipped, so counts cannot match until those are ported.
#[tokio::test]
async fn um_indexer_matches_the_ts_search_envelope() {
    let ts_addr = start_stub(false).await;

    let db = um_db::testing::TestDb::new()
        .await
        .expect("migrated test database");
    let state = Arc::new(um_indexer::AppState {
        pool: db.pool().clone(),
        fanout: um_indexer::FanOut::new(um_clients::indexer::ClientRegistry::new(
            reqwest::Client::new(),
        )),
        metrics: metrics_handle(),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let new_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, um_indexer::router(state)).await;
    });

    let manifest = manifest();
    // Only the cases that are meaningful for a bare service: the indexer routes, minus everything
    // that asserts the old app's own auth gating.
    let selection = Selection {
        tiers: vec![Tier::Read],
        tags: vec!["indexer".into()],
        exclude_tags: vec!["ts-gate".into()],
        ..Default::default()
    };
    assert!(
        manifest
            .cases
            .iter()
            .filter(|c| selection.matches(c))
            .count()
            >= 2,
        "the indexer slice is empty"
    );

    let mut left = stub_target("ts", ts_addr);
    let mut right = Target::new("new", &format!("http://{new_addr}"), None, false).unwrap();
    // um-indexer has no auth of its own and spells the route differently.
    right.auth_mode = AuthMode::None;
    right.path_rewrites = vec![("/api/torznab".to_string(), String::new())];

    let gaps_left = runner::establish_sessions(&mut left, &manifest, &selection, true)
        .await
        .unwrap();
    let gaps_right = runner::establish_sessions(&mut right, &manifest, &selection, false)
        .await
        .unwrap();
    assert!(gaps_right.is_empty(), "a no-auth target needs no sessions");

    let outcomes = runner::run_compare(
        &left,
        &right,
        &manifest,
        &selection,
        &test_env(),
        &gaps_left,
        &gaps_right,
    )
    .await;

    assert_eq!(
        Summary::of(&outcomes).failed,
        0,
        "um-indexer diverges from the old app search contract:\n{}",
        describe(&outcomes)
    );
    assert!(outcomes
        .iter()
        .any(|o| o.id == "indexer.search.missing_query"));
    assert!(outcomes.iter().any(|o| o.id == "indexer.search.envelope"));
}
