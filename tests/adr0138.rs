//! Emet ADR 0138: `emet check` parses the stdlib signatures in one pass.

use std::path::Path;
use std::process::Command;

/// ADR 0138 A1: the parses of `emet check` besides the stdlib modules are at most 2.
#[test]
fn adr0138_a1_check_parse_count() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let output = Command::new("sh")
        .arg(root.join("scripts/bench/check-parse-count.sh"))
        .env("EMET_BIN", env!("CARGO_BIN_EXE_emet"))
        .output()
        .expect("run scripts/bench/check-parse-count.sh");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "check-parse-count.sh failed (it needs peg-hs via PEG_HS or PATH)\nstdout: {stdout}\nstderr: {stderr}"
    );
    let count: i64 = stdout
        .trim()
        .parse()
        .unwrap_or_else(|e| panic!("{e}: {stdout:?}"));
    assert!(count <= 2, "parses besides the stdlib modules: {count}");
}
