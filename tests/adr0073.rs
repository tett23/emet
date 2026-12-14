//! ADR 0073: LSP budget overruns warn in PR CI instead of failing it.
//!
//! I2 and I3 (the LSP budget job's verdicts) are checked by
//! `adr0073_i2_i3_lsp_budget_results` in `scripts/ci/test-host-build-layout.sh`,
//! which `adr0060_i1_i2_i3_host_build_layout` in `tests/adr0030.rs` runs.

use std::fs;
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

#[test]
fn adr0073_i4_integration_tests_do_not_assert_lsp_latency() {
    let root = repo_root();
    for rel in ["tests/adr0031.rs", "tests/adr0036.rs", "tests/adr0043.rs"] {
        let text = fs::read_to_string(root.join(rel)).unwrap();
        for forbidden in [
            "elapsed_ms <= 16",
            "elapsed().as_secs_f64()",
            "<= 16 ms, got",
        ] {
            assert!(
                !text.contains(forbidden),
                "`{rel}` must not compare the hover response time with 16 ms: found `{forbidden}`"
            );
        }
    }
}

#[test]
fn adr0073_i5_pr_ci_cannot_write_issues() {
    let ci_yml = fs::read_to_string(repo_root().join(".github/workflows/ci.yml")).unwrap();
    let compact: String = ci_yml.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(
        !compact.contains("issues:write"),
        "the PR CI workflow must not hold the `issues: write` permission"
    );
    assert!(
        !compact.contains("permissions:write-all"),
        "the PR CI workflow must not hold write-all permissions"
    );
}
