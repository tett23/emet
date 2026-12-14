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
fn adr0070_i6_nightly_fuzz_runs_thirteen_targets_with_peg_hs() {
    let (triggers, jobs) = SCHEDULED.split_once("\njobs:\n").expect("jobs");
    assert!(triggers.contains("  schedule:\n    - cron: '23 18 * * *'\n  workflow_dispatch:"));
    assert!(triggers.contains("permissions:\n  contents: read"));
    let (matrix, steps) = jobs.split_once("\n    steps:\n").expect("matrix and steps");
    let assigned: Vec<_> = matrix
        .lines()
        .filter_map(|line| line.strip_prefix("          - "))
        .collect();
    assert_eq!(assigned.len(), 13);
    assert!(assigned.contains(&"cst_fmt"));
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
    let (install, build) = before_smoke
        .split_once("      - name: Build fuzz ")
        .expect("separate build step");
    // Emet ADR 0070 I6: every target job caches and sets up peg-hs before the build.
    let (_, peg_hs) = install
        .split_once("      - uses: actions/cache@")
        .expect("peg-hs cache step after the nightly install");
    assert!(peg_hs.contains("          path: ~/.cache/emet-peg-hs\n"));
    assert!(peg_hs.contains(
        "key: ${{ runner.os }}-${{ runner.arch }}-peg-hs-${{ hashFiles('scripts/setup-peg-hs.sh', 'scripts/ci/peg-hs-env.sh') }}"
    ));
    let (_, setup) = peg_hs
        .split_once("      - name: Set up the pinned peg-hs")
        .expect("peg-hs setup step after the cache step");
    assert!(setup.contains(
        "run: sh scripts/ci/peg-hs-env.sh all \"$HOME/.cache/emet-peg-hs\" >> \"$GITHUB_ENV\""
    ));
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

#[test]
fn adr0070_i6_fuzz_suppresses_only_ghc_runtime_leaks() {
    // With peg-hs set up (ADR 0070), the GHC runtime in libpeghs keeps one
    // allocation for the life of the process; LeakSanitizer must ignore only that.
    let supp = include_str!("../fuzz/lsan-ghc-rts.supp");
    let rules: Vec<_> = supp
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect();
    assert_eq!(rules, ["leak:libHSghc-internal", "leak:libHSrts"]);
    let run_sh = include_str!("../fuzz/run.sh");
    assert!(run_sh.contains(
        r#"LSAN_OPTIONS="suppressions=$fuzz_dir/lsan-ghc-rts.supp${LSAN_OPTIONS:+:$LSAN_OPTIONS}""#
    ));
    assert!(run_sh.contains("export LSAN_OPTIONS"));
}
