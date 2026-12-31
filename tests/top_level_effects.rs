//! A top-level 0-arity binding with an effect row is evaluated at each reference, under the
//! handler of that reference (Emet ADR 0134). The tree evaluator, the native backend, and
//! wasm32-wasip1 agree. The built-in mSSA VM has no handlers.

#[path = "support/wasmtime.rs"]
mod wasmtime;

use std::path::PathBuf;
use std::process::Command;

use emet::eval::{EvalConfig, Value, compile_and_eval};
use emet::numeric::BigInt;
use wasmtime::wasmtime;

const EFFECT: &str = "\
effect Src {
  get :: Unit -> Int
}

";

/// Each reference runs under a handler of its own, so the answers differ.
fn two_handlers(decls: &str) -> String {
    format!(
        "{EFFECT}{decls}
run :: Int -> Int
run n = handle body with {{
  Src.get () -> resume n
}}

pub main :: Int
main = run 3 * 100 + run 7
"
    )
}

fn rows() -> Vec<(&'static str, String)> {
    vec![
        (
            "effect row",
            two_handlers("body :: <Src> Int\nbody = perform Src.get () + 1\n"),
        ),
        (
            "synonym of an effectful type",
            two_handlers(
                "type Action = <Src> Int\n\nbody :: Action\nbody = perform Src.get () + 1\n",
            ),
        ),
        (
            "synonym with a parameter",
            two_handlers(
                "type Action a = <Src> a\n\nbody :: Action Int\nbody = perform Src.get () + 1\n",
            ),
        ),
        (
            "called through another binding",
            two_handlers(
                "one :: <Src> Int\none = perform Src.get ()\n\nbody :: <Src> Int\nbody = one + 1\n",
            ),
        ),
    ]
}

#[test]
fn effectful_bindings_run_at_each_reference() {
    let expected = Value::Int(BigInt::from_i64(408));
    for (name, src) in rows() {
        let tree = compile_and_eval("t.emet", &src, "main", vec![], &EvalConfig::default());
        let tree = tree.unwrap_or_else(|bag| panic!("{name}: {:?}", bag.resolve()));
        assert_eq!(tree.value, expected, "{name}");
    }
}

fn host_target() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Some("aarch64-apple-darwin"),
        ("linux", "aarch64") => Some("aarch64-unknown-linux-gnu"),
        ("linux", "x86_64") => Some("x86_64-unknown-linux-gnu"),
        _ => None,
    }
}

fn build(dir: &std::path::Path, emit: &str, target: &str, out: &str) -> PathBuf {
    let output = dir.join(out);
    let built = Command::new(env!("CARGO_BIN_EXE_emet"))
        .arg("build")
        .arg(dir.join("main.emet"))
        .args(["--emit", emit, "--target", target, "-o"])
        .arg(&output)
        .output()
        .expect("emet runs");
    assert!(
        built.status.success(),
        "{emit}: {}",
        String::from_utf8_lossy(&built.stderr)
    );
    output
}

#[test]
fn compiled_effectful_bindings_run_at_each_reference() {
    for (index, (name, src)) in rows().into_iter().enumerate() {
        let dir = std::env::temp_dir().join(format!("emet_effects_{}_{index}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temporary directory");
        std::fs::write(dir.join("main.emet"), &src).expect("source is written");
        let native =
            host_target().map(|target| Command::new(build(&dir, "exe", target, "main.bin")));
        let mut wasm = Command::new(wasmtime());
        wasm.arg("run")
            .arg(build(&dir, "wasm", "wasm32-wasip1", "main.wasm"));
        for mut cmd in native.into_iter().chain([wasm]) {
            let ran = cmd.output().expect("the program runs");
            assert_eq!(
                String::from_utf8_lossy(&ran.stdout).trim(),
                "408",
                "{name}, {cmd:?}: {}",
                String::from_utf8_lossy(&ran.stderr)
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
