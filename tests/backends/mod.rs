//! Runs a program on the evaluator, the mSSA VM, and the native and wasm targets that the
//! host has, for the tests that compare them.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use emet::compiler::{BuildConfig, compile_and_run_compiled};
use emet::diagnostic::{DiagnosticBag, SourceMap, format_human};
use emet::eval::{EvalConfig, Value, compile_and_eval};

pub const FILE: &str = "test.emet";

/// The time after which a program that a test built is stopped.
const LIMIT: Duration = Duration::from_secs(60);

static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

pub fn render(bag: &DiagnosticBag, src: &str) -> String {
    format_human(&bag.resolve(), &SourceMap::new().with(FILE, src), false)
}

pub fn int(value: Result<Value, DiagnosticBag>, src: &str) -> Result<i64, String> {
    match value.map_err(|bag| render(&bag, src))? {
        Value::Int(n) => n.to_string().parse().map_err(|_| n.to_string()),
        other => Err(format!("{other:?}")),
    }
}

pub fn tree_eval(src: &str) -> Result<i64, String> {
    let res = compile_and_eval(FILE, src, "main", vec![], &EvalConfig::default());
    int(res.map(|r| r.value), src)
}

pub fn vm_eval(src: &str) -> Result<i64, String> {
    let res = compile_and_run_compiled(
        FILE,
        src,
        "main",
        vec![],
        &EvalConfig::default(),
        &BuildConfig::default(),
    );
    int(res.map(|r| r.value), src)
}

pub struct Workspace(pub PathBuf);

impl Workspace {
    pub fn new(label: &str) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "emet_backends_{label}_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    pub fn write(&self, path: &str, source: &str) -> PathBuf {
        let path = self.0.join(path);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("create dir");
        std::fs::write(&path, source).expect("write source");
        path
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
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

pub fn wasmtime() -> Option<PathBuf> {
    let bin =
        std::env::var_os("EMET_WASMTIME").map_or_else(|| PathBuf::from("wasmtime"), PathBuf::from);
    let probe = Command::new(&bin).arg("--version").output().ok()?;
    probe.status.success().then_some(bin)
}

/// Starts `cmd`. On Linux a program that this process has just written is busy while a
/// child that another test forked still has the file open, until that child calls `exec`.
pub fn spawn(cmd: &mut Command) -> std::io::Result<std::process::Child> {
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

/// Runs `cmd` for at most [`LIMIT`].
pub fn run_limited(mut cmd: Command) -> Result<std::process::Output, String> {
    let start = Instant::now();
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = spawn(&mut cmd).map_err(|e| e.to_string())?;
    while child.try_wait().map_err(|e| e.to_string())?.is_none() {
        if start.elapsed() > LIMIT {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("timed out after {LIMIT:?}"));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    child.wait_with_output().map_err(|e| e.to_string())
}

/// Builds in this process, which parses the standard library once for all programs.
pub fn build(input: &Path, emit: &str, target: &str, out: &Path) -> Result<(), String> {
    let path = |p: &Path| p.to_str().expect("UTF-8 path").to_owned();
    let args = [
        "build".to_owned(),
        path(input),
        "--emit".to_owned(),
        emit.to_owned(),
        "--target".to_owned(),
        target.to_owned(),
        "-o".to_owned(),
        path(out),
    ];
    let mut stderr = Vec::new();
    match emet::run_cli(&args, &mut std::io::sink(), &mut stderr) {
        0 => Ok(()),
        _ => Err(String::from_utf8_lossy(&stderr).into_owned()),
    }
}

pub fn output_int(cmd: Command) -> Result<i64, String> {
    let out = run_limited(cmd)?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "status {:?}, stdout: {stdout}, stderr: {stderr}",
            out.status.code()
        ));
    }
    stdout.parse().map_err(|_| format!("stdout: {stdout}"))
}

pub fn native(ws: &Workspace, input: &Path) -> Option<Result<i64, String>> {
    let target = host_target()?;
    let exe = ws.0.join("main.bin");
    Some(build(input, "exe", target, &exe).and_then(|()| output_int(Command::new(&exe))))
}

pub fn wasm(ws: &Workspace, input: &Path) -> Option<Result<i64, String>> {
    let bin = wasmtime()?;
    let out = ws.0.join("main.wasm");
    Some(build(input, "wasm", "wasm32-wasip1", &out).and_then(|()| {
        let mut cmd = Command::new(&bin);
        cmd.arg("run").arg(&out);
        output_int(cmd)
    }))
}

/// The result of `src` on each backend that the host has.
pub fn results(name: &str, src: &str) -> Vec<(&'static str, Result<i64, String>)> {
    let ws = Workspace::new(name);
    let input = ws.write("main.emet", src);
    [
        ("tree", Some(tree_eval(src))),
        ("vm", Some(vm_eval(src))),
        ("native", native(&ws, &input)),
        ("wasm", wasm(&ws, &input)),
    ]
    .into_iter()
    .filter_map(|(backend, res)| Some((backend, res?)))
    .collect()
}

pub fn failures(
    name: &str,
    want: i64,
    got: Vec<(&'static str, Result<i64, String>)>,
) -> Vec<String> {
    got.into_iter()
        .filter_map(|(backend, res)| match res {
            Ok(got) if got == want => None,
            Ok(got) => Some(format!("{name} on {backend}: got {got}, want {want}")),
            Err(e) => Some(format!("{name} on {backend}: {e}")),
        })
        .collect()
}

#[track_caller]
pub fn assert_rows(rows: &[(&str, String, i64)]) {
    let failed: Vec<String> = rows
        .iter()
        .flat_map(|(name, src, want)| failures(name, *want, results(name, src)))
        .collect();
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// The evaluator gives `want`, and the other backends reject `src` with `E09008`
/// and `message`.
#[track_caller]
pub fn assert_only_tree(name: &str, src: &str, want: i64, message: &str) {
    for (backend, res) in results(name, src) {
        match res {
            Ok(got) if backend == "tree" => assert_eq!(got, want, "{name} on tree"),
            Err(e) if backend != "tree" => {
                assert!(e.contains("E09008"), "{name} on {backend}: {e}");
                assert!(e.contains(message), "{name} on {backend}: {e}");
            }
            other => panic!("{name} on {backend}: {other:?}"),
        }
    }
}

pub fn check_error(src: &str) -> String {
    tree_eval(src).expect_err("the program must be rejected")
}
