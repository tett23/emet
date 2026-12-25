//! Projects with a Haskell dependency, for the tests of Emet ADR 0142 and 0153.
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use emet::compiler::{BuildConfig, EmitKind, TargetTriple, compile_package_to_artifacts};
use emet::json::JsonValue;
use emet::lsp::{LspServer, path_to_file_uri_str};
use emet::typesys::check_project_dir;

use crate::wasmtime::wasmtime;

static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

const MANIFEST: &str = r#"
[package]
name = "hsproject"
version = "0.1.0"

[dependencies]
h = { path = "hs", lang = "haskell" }
"#;

/// The time that a program may take. It is long, because the tests share the machine.
const TIME_LIMIT: Duration = Duration::from_secs(120);

fn host_target() -> TargetTriple {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        TargetTriple::Aarch64AppleDarwin
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        TargetTriple::Aarch64UnknownLinuxGnu
    } else if cfg!(all(target_os = "linux", target_env = "musl")) {
        TargetTriple::X86_64UnknownLinuxMusl
    } else if cfg!(all(target_os = "windows", target_env = "gnu")) {
        TargetTriple::X86_64PcWindowsGnu
    } else if cfg!(target_os = "windows") {
        TargetTriple::X86_64PcWindowsMsvc
    } else {
        TargetTriple::X86_64UnknownLinuxGnu
    }
}

/// A project in a temporary directory, removed on drop.
pub struct Project(PathBuf);

impl Project {
    pub fn new(hs_files: &[(&str, &str)], main_emet: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "emet_haskell_{}_{}",
            std::process::id(),
            TEST_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src")).expect("create src/");
        fs::create_dir_all(dir.join("hs")).expect("create hs/");
        fs::write(dir.join("emet.toml"), MANIFEST).expect("write emet.toml");
        fs::write(dir.join("src/main.emet"), main_emet).expect("write main.emet");
        for (name, src) in hs_files {
            fs::write(dir.join("hs").join(name), src).expect("write Haskell module");
        }
        Self(dir)
    }

    /// Adds the Haskell dependency `name` to the project.
    pub fn with_dependency(self, name: &str, hs_files: &[(&str, &str)]) -> Self {
        let dir = self.0.join(name);
        fs::create_dir_all(&dir).expect("create the dependency");
        for (file, src) in hs_files {
            fs::write(dir.join(file), src).expect("write Haskell module");
        }
        let manifest = format!("{MANIFEST}{name} = {{ path = \"{name}\", lang = \"haskell\" }}\n");
        fs::write(self.0.join("emet.toml"), manifest).expect("write emet.toml");
        self
    }

    /// Adds the Emet module `name` to the project.
    pub fn with_module(self, name: &str, source: &str) -> Self {
        fs::write(self.0.join("src").join(format!("{name}.emet")), source).expect("write module");
        self
    }

    /// Writes files at paths from the root of the project.
    pub fn with_files(self, files: &[(&str, &str)]) -> Self {
        for (path, text) in files {
            let path = self.0.join(path);
            fs::create_dir_all(path.parent().expect("a file")).expect("create the directory");
            fs::write(path, text).expect("write the file");
        }
        self
    }

    pub fn root(&self) -> &Path {
        &self.0
    }

    pub fn diagnostics(&self) -> Vec<emet::diagnostic::Diagnostic> {
        check_project_dir(&self.0).resolve()
    }

    pub fn assert_checks(&self, label: &str) {
        let bag = check_project_dir(&self.0);
        assert!(!bag.has_errors(false), "{label}: {:#?}", bag.resolve());
    }

    /// The text that the language server shows for the name at `line` and `column` of the
    /// main module.
    pub fn hover(&self, line: usize, column: usize) -> String {
        let path = self.0.join("src/main.emet");
        let uri = path_to_file_uri_str(
            &fs::canonicalize(&path)
                .expect("main.emet")
                .to_string_lossy(),
        );
        let text = fs::read_to_string(&path).expect("read main.emet");
        let string = |s: &str| JsonValue::String(s.to_owned());
        let number = |n: usize| JsonValue::Number(n.to_string());
        let object = |fields: Vec<(&str, JsonValue)>| {
            JsonValue::Object(fields.into_iter().map(|(k, v)| (k.into(), v)).collect())
        };
        let mut lsp = LspServer::new();
        lsp.handle_message(&object(vec![
            ("jsonrpc", string("2.0")),
            ("method", string("textDocument/didOpen")),
            (
                "params",
                object(vec![(
                    "textDocument",
                    object(vec![
                        ("uri", string(&uri)),
                        ("languageId", string("emet")),
                        ("version", number(1)),
                        ("text", string(&text)),
                    ]),
                )]),
            ),
        ]));
        let answer = lsp.handle_message(&object(vec![
            ("jsonrpc", string("2.0")),
            ("id", number(1)),
            ("method", string("textDocument/hover")),
            (
                "params",
                object(vec![
                    ("textDocument", object(vec![("uri", string(&uri))])),
                    (
                        "position",
                        object(vec![("line", number(line)), ("character", number(column))]),
                    ),
                ]),
            ),
        ]));
        format!("{answer:?}")
    }

    fn build(&self, target: TargetTriple, emit: EmitKind, file: &str) -> PathBuf {
        let cfg = BuildConfig {
            target,
            emit,
            ..BuildConfig::default()
        };
        let art = compile_package_to_artifacts(&self.0, &cfg)
            .unwrap_or_else(|e| panic!("build {file}: {:#?}", e.resolve()));
        let path = self.0.join(file);
        fs::write(&path, &art.wasm).expect("write artifact");
        path
    }

    /// Runs the program on the native target, and on wasm32-wasip1.
    /// `None` means that the program did not end in `limit`.
    pub fn run_within(&self, limit: Duration) -> Vec<(&'static str, Option<Output>)> {
        let exe = self.build(host_target(), EmitKind::Exe, "out_exe");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).expect("chmod +x");
        }
        let native = output_within(Command::new(&exe), limit);
        let wasm = self.build(TargetTriple::Wasm32WasiP1, EmitKind::Auto, "out.wasm");
        let mut cmd = Command::new(wasmtime());
        cmd.arg("run").arg(&wasm);
        vec![("native", native), ("wasm", output_within(cmd, limit))]
    }

    /// The least size in bytes of the linear memory in which the program succeeds on
    /// wasm32-wasip1.
    pub fn least_wasm_memory(&self) -> u64 {
        const PAGE: u64 = 1 << 16;
        let wasm = self.build(TargetTriple::Wasm32WasiP1, EmitKind::Auto, "out.wasm");
        let succeeds = |pages: u64| {
            let mut cmd = Command::new(wasmtime());
            cmd.args(["run", "-W"])
                .arg(format!("max-memory-size={}", pages * PAGE))
                .arg(&wasm);
            output_within(cmd, TIME_LIMIT).is_some_and(|out| out.status.success())
        };
        let (mut fails, mut enough) = (0, (4 << 30) / PAGE);
        assert!(succeeds(enough), "the program fails in 4 GiB");
        while fails + 1 < enough {
            let pages = u64::midpoint(fails, enough);
            if succeeds(pages) {
                enough = pages;
            } else {
                fails = pages;
            }
        }
        enough * PAGE
    }

    /// Checks, builds, and runs the program on both targets, and compares its output.
    pub fn assert_runs(&self, label: &str, expected: &str) {
        self.assert_checks(label);
        for (target, out) in self.run_within(TIME_LIMIT) {
            let out = out.unwrap_or_else(|| panic!("{label} ({target}): did not end"));
            assert!(
                out.status.success(),
                "{label} ({target}): exit {:?}: {}",
                out.status.code(),
                String::from_utf8_lossy(&out.stderr)
            );
            let text = String::from_utf8_lossy(&out.stdout);
            assert_eq!(text.trim(), expected, "{label} ({target})");
        }
    }

    /// Checks that the program stops, with all of `has` and none of `lacks` in its messages.
    /// Returns the outputs.
    pub fn assert_fails(&self, label: &str, has: &[&str], lacks: &[&str]) -> Vec<Output> {
        self.assert_checks(label);
        let outputs = self.run_within(TIME_LIMIT).into_iter();
        outputs
            .map(|(target, out)| {
                let out = out.unwrap_or_else(|| panic!("{label} ({target}): did not end"));
                assert!(!out.status.success(), "{label} ({target}): {out:?}");
                let text = String::from_utf8_lossy(&out.stderr);
                for message in has {
                    assert!(text.contains(message), "{label} ({target}): {out:?}");
                }
                for message in lacks {
                    assert!(!text.contains(message), "{label} ({target}): {out:?}");
                }
                out
            })
            .collect()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Starts `cmd`. On Linux a program that this process has just written is busy while a
/// child that another test forked still has the file open, until that child calls `exec`.
fn spawn(cmd: &mut Command) -> std::io::Result<std::process::Child> {
    let start = Instant::now();
    loop {
        match cmd.spawn() {
            Err(e)
                if e.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && start.elapsed() < Duration::from_secs(5) =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            res => return res,
        }
    }
}

fn output_within(mut cmd: Command, limit: Duration) -> Option<Output> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = spawn(&mut cmd).expect("run artifact");
    let start = Instant::now();
    loop {
        if child.try_wait().expect("wait for artifact").is_some() {
            return Some(child.wait_with_output().expect("read the output"));
        }
        if start.elapsed() > limit {
            child.kill().expect("stop artifact");
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Checks, builds, and runs the program on both targets, and compares its output.
pub fn assert_runs(label: &str, hs_files: &[(&str, &str)], main_emet: &str, expected: &str) {
    Project::new(hs_files, main_emet).assert_runs(label, expected);
}

/// Checks that the program compiles and fails on both targets. `message` is a part of what it
/// writes to the standard error.
pub fn assert_fails(label: &str, hs_files: &[(&str, &str)], main_emet: &str, message: &str) {
    Project::new(hs_files, main_emet).assert_fails(label, &[message], &[]);
}

/// Checks that the program has one diagnostic with `code`, on the line that has `at`.
/// `message` and `help` are parts of its text.
pub fn assert_rejected(
    label: &str,
    hs_files: &[(&str, &str)],
    main_emet: &str,
    code: &str,
    at: &str,
    message: &str,
    help: &str,
) {
    let diags = Project::new(hs_files, main_emet).diagnostics();
    let found: Vec<_> = diags.iter().filter(|d| d.code().as_str() == code).collect();
    assert_eq!(found.len(), 1, "{label}: {diags:#?}");
    let line = main_emet
        .lines()
        .position(|l| l.contains(at))
        .expect("marker line")
        + 1;
    assert_eq!(found[0].span().line, line, "{label}: {diags:#?}");
    assert!(
        found[0].message().contains(message),
        "{label}: `{message}` not in {diags:#?}"
    );
    assert!(
        found[0].help().unwrap_or_default().contains(help),
        "{label}: `{help}` not in {diags:#?}"
    );
}
