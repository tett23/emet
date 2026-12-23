//! Emet ADR 0162: a test that needs `wasmtime` fails without it.

#[path = "support/wasmtime.rs"]
mod wasmtime;

use std::process::Command;

/// Set for the child process, which only looks for `wasmtime`.
const CHILD: &str = "EMET_ADR0162_CHILD";

/// The child process keeps the change of the environment away from other tests.
#[test]
fn adr0162_i1_missing_wasmtime_fails() {
    if std::env::var_os(CHILD).is_some() {
        wasmtime::wasmtime();
        return;
    }
    let out = Command::new(std::env::current_exe().expect("the test executable"))
        .args(["--exact", "adr0162_i1_missing_wasmtime_fails"])
        .env(CHILD, "1")
        .env("EMET_WASMTIME", "/nonexistent/wasmtime")
        .output()
        .expect("run the test in a child process");
    let output = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!out.status.success(), "{output}");
    assert!(
        output.contains("cannot run `/nonexistent/wasmtime`"),
        "{output}"
    );
    assert!(output.contains("set EMET_WASMTIME to its path"), "{output}");
}
