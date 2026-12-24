//! Runs a program in the tree evaluator, the mSSA VM, the native backend, and wasm32-wasip1.

#[path = "wasmtime.rs"]
mod wasmtime;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

use emet::check::check_module;
use emet::compiler::{BuildConfig, compile_and_run_compiled};
use emet::diagnostic::{DiagnosticBag, SourceMap, format_human};
use emet::eval::{EvalConfig, Value, compile_and_eval};
use emet::syntax::parse_module;
use wasmtime::wasmtime;

const FILE: &str = "main.emet";

pub fn render(bag: &DiagnosticBag, src: &str) -> String {
    format_human(&bag.resolve(), &SourceMap::new().with(FILE, src), false)
}

pub fn show(value: &Value) -> String {
    match value {
        Value::Nat(n) => n.to_string(),
        Value::Int(n) => n.to_string(),
        other => format!("{other:?}"),
    }
}

pub fn check(src: &str) {
    let mut bag = DiagnosticBag::new();
    if let Some(module) = parse_module(FILE, src, &mut bag) {
        check_module(FILE, src, &module, &mut bag);
    }
    assert!(!bag.has_errors(false), "{}\n{src}", render(&bag, src));
}

pub fn tree(src: &str) -> String {
    match compile_and_eval(FILE, src, "main", vec![], &EvalConfig::default()) {
        Ok(run) => show(&run.value),
        Err(bag) => render(&bag, src),
    }
}

pub fn vm(src: &str) -> String {
    let (config, build) = (EvalConfig::default(), BuildConfig::default());
    match compile_and_run_compiled(FILE, src, "main", vec![], &config, &build) {
        Ok(run) => show(&run.value),
        Err(bag) => render(&bag, src),
    }
}

pub fn host_target() -> Option<&'static str> {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some("aarch64-apple-darwin")
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        Some("aarch64-unknown-linux-gnu")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("x86_64-unknown-linux-gnu")
    } else {
        None
    }
}

pub fn build(dir: &Path, src: &str, emit: &str, target: &str) -> Result<PathBuf, String> {
    let input = dir.join("main.emet");
    std::fs::write(&input, src).expect("write source");
    let artifact = dir.join("main.out");
    let output = Command::new(env!("CARGO_BIN_EXE_emet"))
        .arg("build")
        .arg(&input)
        .args(["--emit", emit, "--target", target, "-o"])
        .arg(&artifact)
        .output()
        .expect("run emet build");
    if output.status.success() {
        Ok(artifact)
    } else {
        Err(String::from_utf8_lossy(&output.stderr).into_owned())
    }
}

/// The output of the native program, or of the wasm program. `None` when the host cannot run
/// it.
pub fn compiled(src: &str, is_wasm: bool) -> Option<String> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let (emit, target, mut command) = if is_wasm {
        let mut command = Command::new(wasmtime());
        command.arg("run");
        ("wasm", "wasm32-wasip1", Some(command))
    } else {
        ("exe", host_target()?, None)
    };
    let next = NEXT.fetch_add(1, AtomicOrdering::Relaxed);
    let dir = std::env::temp_dir().join(format!("emet_runs_{}_{next}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create a directory");
    let result = match build(&dir, src, emit, target) {
        Ok(artifact) => {
            let command = match &mut command {
                Some(command) => command.arg(artifact),
                None => &mut Command::new(artifact),
            };
            let output = command.output().expect("run the program");
            let stdout = String::from_utf8_lossy(&output.stdout);
            if output.status.success() {
                stdout.trim_end().to_owned()
            } else {
                let stderr = String::from_utf8_lossy(&output.stderr);
                format!("{:?}: {stdout}{stderr}", output.status)
            }
        }
        Err(message) => message,
    };
    let _ = std::fs::remove_dir_all(&dir);
    Some(result)
}

pub fn assert_runs(src: &str, expected: &str, exprs: &[String]) {
    check(src);
    let mut runs = vec![("evaluator", tree(src)), ("mSSA VM", vm(src))];
    runs.extend(compiled(src, false).map(|run| ("native", run)));
    runs.extend(compiled(src, true).map(|run| ("wasm", run)));
    let wrong: Vec<String> = runs
        .into_iter()
        .filter(|(_, actual)| actual != expected)
        .map(|(name, actual)| {
            let differs: Vec<&str> = if actual.len() == expected.len() {
                let digits = actual.chars().zip(expected.chars()).skip(1);
                exprs
                    .iter()
                    .zip(digits)
                    .filter(|(_, (a, b))| a != b)
                    .map(|(expr, _)| expr.as_str())
                    .collect()
            } else {
                Vec::new()
            };
            format!(
                "{name}: expected {expected}, got {actual}\n{}",
                differs.join("\n")
            )
        })
        .collect();
    assert!(wrong.is_empty(), "{}\n{src}", wrong.join("\n"));
}
