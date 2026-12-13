use std::collections::BTreeSet;
use std::process::Command;

const CI: &str = include_str!("../.github/workflows/ci.yml");
const SCHEDULED: &str = include_str!("../.github/workflows/fuzz-scheduled.yml");
const FUZZ_MANIFEST: &str = include_str!("../fuzz/Cargo.toml");

fn targets() -> BTreeSet<&'static str> {
    FUZZ_MANIFEST
        .lines()
        .filter_map(|line| line.strip_prefix("name = \""))
        .filter_map(|name| name.strip_suffix('"'))
        .filter(|name| *name != "emet-fuzz")
        .collect()
}

#[test]
fn adr0057_i1_i5_regular_ci_keeps_regressions() {
    assert!(CI.contains("    branches: [main]\n  pull_request:"));
    assert!(!CI.contains("\n  fuzz:\n"));
    assert!(!CI.contains("cargo-fuzz"));
    assert!(CI.contains("cargo test --locked --lib --bins --examples --benches"));
    assert!(CI.contains("sh scripts/ci/native-test-targets.sh run ${{ matrix.shard }}"));

    let docs = include_str!("../.github/workflows/docs.yml");
    assert!(docs.contains("\n  adr:\n"));
    assert!(docs.contains("\n  docs:\n"));
    let classification = Command::new("sh")
        .arg("scripts/ci/test-classify-changes.sh")
        .output()
        .expect("run docs-only classification tests");
    assert!(classification.status.success(), "{classification:?}");
}

#[test]
fn adr0057_i2_i3_scheduled_fuzz_targets_and_ref() {
    let (triggers, jobs) = SCHEDULED.split_once("\njobs:\n").expect("jobs");
    assert!(triggers.contains("  schedule:\n    - cron: '23 18 * * *'\n  workflow_dispatch:"));
    assert!(triggers.contains("permissions:\n  contents: read"));
    let (matrix, steps) = jobs.split_once("\n    steps:\n").expect("matrix and steps");
    let assigned: Vec<_> = matrix
        .lines()
        .filter_map(|line| line.strip_prefix("          - "))
        .collect();
    assert_eq!(assigned.len(), 12);
    assert_eq!(assigned.into_iter().collect::<BTreeSet<_>>(), targets());

    let (checkout, rest) = steps
        .split_once("      - name: Install nightly")
        .expect("checkout and install");
    assert!(checkout.contains("actions/checkout@"));
    assert!(checkout.contains("persist-credentials: false"));
    assert!(!checkout.contains("ref:"));
    let (before_smoke, smoke) = rest
        .split_once("      - name: Fuzz ")
        .expect("separate smoke step");
    let (_, build) = before_smoke
        .split_once("      - name: Build fuzz ")
        .expect("separate build step");
    assert!(build.contains("working-directory: fuzz"));
    assert!(build.contains("FUZZ_TARGET: ${{ matrix.target }}"));
    assert!(build.contains(
        r#"cargo +"$(tr -d '[:space:]' < nightly.txt)" fuzz build --verbose "$FUZZ_TARGET""#
    ));
    assert!(smoke.contains("sh fuzz/run.sh --seeds ${{ matrix.target }} 600"));
}

#[test]
fn adr0057_i4_failure_artifacts() {
    assert!(SCHEDULED.contains("strategy:\n      fail-fast: false"));
    assert!(SCHEDULED.contains("      - name: Save corpus\n        if: always()"));
    assert!(
        SCHEDULED.contains("      - name: Upload fuzz artifacts on failure\n        if: failure()")
    );
    assert!(SCHEDULED.contains("          name: fuzz-artifacts-${{ matrix.target }}"));
    assert!(SCHEDULED.contains("          path: fuzz/artifacts/${{ matrix.target }}"));
}
