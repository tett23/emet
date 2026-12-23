//! The one place where the tests look for `wasmtime` (Emet ADR 0162).

use std::path::PathBuf;
use std::process::Command;

/// The `wasmtime` executable: `EMET_WASMTIME`, or `wasmtime` on `PATH`. Panics when it
/// does not run, because a test must not pass without running its Wasm part.
pub fn wasmtime() -> PathBuf {
    let bin =
        std::env::var_os("EMET_WASMTIME").map_or_else(|| PathBuf::from("wasmtime"), PathBuf::from);
    let problem = match Command::new(&bin).arg("--version").output() {
        Ok(out) if out.status.success() => return bin,
        Ok(out) => out.status.to_string(),
        Err(e) => e.to_string(),
    };
    panic!(
        "cannot run `{}`: {problem}. The Wasm tests need wasmtime: install it, or set \
         EMET_WASMTIME to its path (Emet ADR 0162)",
        bin.display()
    );
}
