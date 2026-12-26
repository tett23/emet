#![cfg(feature = "haskell-import")]
//! Standalone WASI host effects chosen from the entry's reachable effects (Emet ADR 0175).

mod haskell_project;
#[path = "support/wasmtime.rs"]
mod wasmtime;

use haskell_project::Project;
use std::time::Duration;

#[test]
fn adr0175_i1_i3_haskell_stdout_before_cycle() {
    let project = Project::new(
        &[(
            "Output.hs",
            "module Output (value) where\nimport System.IO.Unsafe (unsafePerformIO)\nx :: Int\nx = x + 1\nvalue :: Int\nvalue = unsafePerformIO (putStrLn \"before\" >> pure x)\n",
        )],
        "import std::Haskell\nimport h::{value}\npub main :: Int\nmain = Haskell.toInt value\n",
    );
    let outputs = project.run_within(Duration::from_secs(120));
    for (target, output) in outputs {
        let output = output.unwrap_or_else(|| panic!("{target}: timed out"));
        assert_eq!(output.status.code(), Some(70), "{target}: {output:?}");
        assert_eq!(output.stdout, b"before\n", "{target}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("Output.x"),
            "{target}: {output:?}"
        );
    }
}

#[test]
fn adr0175_i1_i3_haskell_stderr() {
    let project = Project::new(
        &[(
            "Output.hs",
            "module Output (value) where\nimport System.IO (stderr, hPutStrLn)\nimport System.IO.Unsafe (unsafePerformIO)\nvalue :: Int\nvalue = unsafePerformIO (hPutStrLn stderr \"err\" >> pure 4)\n",
        )],
        "import std::Haskell\nimport h::{value}\npub main :: Int\nmain = Haskell.toInt value\n",
    );
    for (target, output) in project.run_within(Duration::from_secs(120)) {
        let output = output.unwrap_or_else(|| panic!("{target}: timed out"));
        assert_eq!(output.status.code(), Some(0), "{target}: {output:?}");
        assert_eq!(output.stdout, b"4\n", "{target}");
        assert_eq!(output.stderr, b"err\n", "{target}");
    }
}

#[test]
fn adr0175_i2_file_effect_retains_host_import() {
    use emet::compiler::{BuildConfig, EmitKind, TargetTriple, compile_package_to_artifacts};
    let project = Project::new(
        &[(
            "Output.hs",
            "module Output (value) where\nimport System.Directory (doesFileExist)\nimport System.IO.Unsafe (unsafePerformIO)\nvalue :: Int\nvalue = unsafePerformIO (doesFileExist \"/etc/hosts\" >>= \\e -> pure (if e then 1 else 0))\n",
        )],
        "import std::Haskell\nimport h::{value}\npub main :: Int\nmain = Haskell.toInt value\n",
    );
    let cfg = BuildConfig {
        target: TargetTriple::Wasm32WasiP1,
        emit: EmitKind::Auto,
        ..BuildConfig::default()
    };
    let art = compile_package_to_artifacts(project.root(), &cfg).expect("compile file effect");
    assert!(
        art.wasm
            .windows(b"golem_host".len())
            .any(|w| w == b"golem_host")
    );
    assert!(
        art.wasm
            .windows(b"rt_does_file_exist".len())
            .any(|w| w == b"rt_does_file_exist")
    );
}

#[test]
fn adr0175_i1_i3_haskell_arguments() {
    use emet::compiler::{BuildConfig, EmitKind, TargetTriple, compile_package_to_artifacts};
    use std::fs;
    use std::process::Command;

    let project = Project::new(
        &[(
            "Args.hs",
            "module Args (value) where\nimport System.Environment (getArgs)\nimport System.IO.Unsafe (unsafePerformIO)\nvalue :: Int\nvalue = unsafePerformIO (do args <- getArgs; pure (length args))\n",
        )],
        "import std::Haskell\nimport h::{value}\npub main :: Int\nmain = Haskell.toInt value\n",
    );
    let wasm = compile_package_to_artifacts(
        project.root(),
        &BuildConfig {
            target: TargetTriple::Wasm32WasiP1,
            emit: EmitKind::Auto,
            ..BuildConfig::default()
        },
    )
    .expect("compile Haskell arguments");
    assert!(
        !wasm
            .wasm
            .windows(b"golem_host".len())
            .any(|w| w == b"golem_host")
    );
    let path = project.root().join("args.wasm");
    fs::write(&path, wasm.wasm).expect("write wasm");
    let out = Command::new(wasmtime::wasmtime())
        .arg("run")
        .arg(&path)
        .args(["alpha", "beta"])
        .output()
        .expect("run wasm");
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(out.stdout, b"2\n");
}

#[test]
fn adr0175_i1_i3_haskell_stdin_to_stdout() {
    use emet::compiler::{BuildConfig, EmitKind, TargetTriple, compile_package_to_artifacts};
    use std::fs;
    use std::io::Write;
    use std::process::{Command, Stdio};

    let project = Project::new(
        &[(
            "Echo.hs",
            "module Echo (value) where\nimport qualified Data.ByteString as BS\nimport System.IO (stdout)\nimport System.IO.Unsafe (unsafePerformIO)\nvalue :: Int\nvalue = unsafePerformIO (do bytes <- BS.getContents; BS.hPut stdout bytes; pure 0)\n",
        )],
        "import std::Haskell\nimport h::{value}\npub main :: Int\nmain = Haskell.toInt value\n",
    );
    let wasm = compile_package_to_artifacts(
        project.root(),
        &BuildConfig {
            target: TargetTriple::Wasm32WasiP1,
            emit: EmitKind::Auto,
            ..BuildConfig::default()
        },
    )
    .expect("compile Haskell stdin");
    assert!(
        !wasm
            .wasm
            .windows(b"golem_host".len())
            .any(|w| w == b"golem_host")
    );
    let path = project.root().join("echo.wasm");
    fs::write(&path, wasm.wasm).expect("write wasm");
    let mut child = Command::new(wasmtime::wasmtime())
        .arg("run")
        .arg(&path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("run wasm");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(b"hello\n")
        .expect("send input");
    let out = child.wait_with_output().expect("read output");
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(out.stdout, b"hello\n0\n");
}

#[test]
fn adr0175_i2_unused_public_unsupported_effect_retains_import() {
    use emet::compiler::{BuildConfig, EmitKind, TargetTriple, compile_package_to_artifacts};
    let project = Project::new(
        &[(
            "Extra.hs",
            "module Extra (unused) where\nimport Control.Concurrent (forkIO)\nimport System.IO.Unsafe (unsafePerformIO)\nunused :: Int\nunused = unsafePerformIO (forkIO (pure ()) >> pure 1)\n",
        )],
        "import std::Haskell\nimport h::{unused}\npub unusedFn :: Int\nunusedFn = Haskell.toInt unused\npub main :: Int\nmain = 42\n",
    );
    let cfg = BuildConfig {
        target: TargetTriple::Wasm32WasiP1,
        emit: EmitKind::Auto,
        ..BuildConfig::default()
    };
    let art =
        compile_package_to_artifacts(project.root(), &cfg).expect("compile unused public effect");
    assert!(
        art.wasm
            .windows(b"golem_host".len())
            .any(|w| w == b"golem_host")
    );
    assert!(
        art.wasm
            .windows(b"rt_thread_fork".len())
            .any(|w| w == b"rt_thread_fork")
    );
    assert!(
        art.wasm
            .windows(b"unusedFn".len())
            .any(|w| w == b"unusedFn")
    );
}
