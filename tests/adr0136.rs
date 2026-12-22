//! Emet ADR 0136: the mCore lowering prefers a module's own definitions over
//! Prelude names, lets a guard that fails fall through to the next equation or
//! `case` arm, and resolves `Foldable` methods on lists to the `List`
//! definitions. Native and wasm builds reject builtins that the code generator
//! does not implement, and a match failure stops the compiled program with a
//! non-zero exit code (mimoid root ADR 0163).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use emet::compiler::mcore::{CoreExpr, CoreLit, lower_module_to_mcore_with_meta};
use emet::compiler::mcore_ir::emit_mcore_ir_from_lowered;
use emet::compiler::{BuildConfig, compile_and_run_compiled, link_mcore_binaries_with_mimoid};
use emet::diagnostic::{DiagnosticBag, SourceMap, format_human};
use emet::eval::{EvalConfig, Value, compile_and_eval};
use emet::numeric::BigInt;
use emet::syntax::parse_module;

const FILE: &str = "adr0136.emet";

const LIMIT: Duration = Duration::from_secs(10);

static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

/// Helpers shared by the rows: `enc` maps a list to an integer so that list
/// results can be compared as `Int` on every backend.
const HELPERS: &str = "\
enc :: List Int -> Int
enc [] = 0
enc (x : r) = (x + 1) + 37 * enc r

sub :: Int -> Int -> Int
sub a b = a - b

add :: Int -> Int -> Int
add a b = a + b

single :: Int -> List Int
single x = [x]

";

fn enc(xs: &[i64]) -> i64 {
    xs.iter().rev().fold(0, |acc, x| (x + 1) + 37 * acc)
}

/// A program that imports `std::Prelude` and `std::List`.
fn with_list(main: &str) -> String {
    format!("import std::Prelude\nimport std::List\n\n{HELPERS}pub main :: Int\nmain = {main}\n")
}

/// A program that imports only `std::Prelude`, so that unqualified names
/// resolve through the Prelude.
fn prelude_only(main: &str) -> String {
    format!("import std::Prelude\n\n{HELPERS}pub main :: Int\nmain = {main}\n")
}

fn render(bag: &DiagnosticBag, src: &str) -> String {
    format_human(&bag.resolve(), &SourceMap::new().with(FILE, src), false)
}

fn tree_eval(src: &str) -> Result<Value, String> {
    compile_and_eval(FILE, src, "main", vec![], &EvalConfig::default())
        .map(|r| r.value)
        .map_err(|bag| render(&bag, src))
}

fn vm_eval(src: &str) -> Result<Value, String> {
    compile_and_run_compiled(
        FILE,
        src,
        "main",
        vec![],
        &EvalConfig::default(),
        &BuildConfig::default(),
    )
    .map(|r| r.value)
    .map_err(|bag| render(&bag, src))
}

fn unique_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("emet_adr0136_{label}_{}_{seq}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn host_target() -> Option<&'static str> {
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

fn host_mimoid_target() -> Option<mimoid::TargetTriple> {
    match host_target()? {
        "aarch64-apple-darwin" => Some(mimoid::TargetTriple::Aarch64AppleDarwin),
        "aarch64-unknown-linux-gnu" => Some(mimoid::TargetTriple::Aarch64UnknownLinuxGnu),
        "x86_64-unknown-linux-gnu" => Some(mimoid::TargetTriple::X86_64UnknownLinuxGnu),
        _ => None,
    }
}

fn wasmtime() -> Option<PathBuf> {
    let bin =
        std::env::var_os("EMET_WASMTIME").map_or_else(|| PathBuf::from("wasmtime"), PathBuf::from);
    let probe = Command::new(&bin).arg("--version").output().ok()?;
    probe.status.success().then_some(bin)
}

fn build(dir: &Path, src: &str, emit: &str, target: &str, out: &str) -> Result<PathBuf, String> {
    let input = dir.join("main.emet");
    std::fs::write(&input, src).expect("write source");
    let artifact = dir.join(out);
    let res = Command::new(env!("CARGO_BIN_EXE_emet"))
        .arg("build")
        .arg(&input)
        .args(["--emit", emit, "--target", target, "-o"])
        .arg(&artifact)
        .output()
        .expect("run emet build");
    if res.status.success() {
        Ok(artifact)
    } else {
        Err(String::from_utf8_lossy(&res.stderr).into_owned())
    }
}

fn run_limited(cmd: &mut Command) -> (Option<std::process::Output>, Duration) {
    let start = Instant::now();
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    loop {
        if child.try_wait().expect("wait").is_some() {
            let out = child.wait_with_output().expect("collect output");
            return (Some(out), start.elapsed());
        }
        if start.elapsed() > LIMIT {
            let _ = child.kill();
            let _ = child.wait();
            return (None, start.elapsed());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wasm_cmd(bin: &Path, wasm: &Path) -> Command {
    let mut cmd = Command::new(bin);
    cmd.arg("run").arg(wasm);
    cmd
}

/// Runs a built artifact within the limit and returns its integer output.
fn run_artifact(mut cmd: Command) -> Result<i64, String> {
    let (out, elapsed) = run_limited(&mut cmd);
    let Some(out) = out else {
        return Err(format!("timed out after {elapsed:?}"));
    };
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if !out.status.success() {
        return Err(format!(
            "status {:?}, stdout: {stdout}, stderr: {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    stdout.parse().map_err(|_| format!("stdout: {stdout}"))
}

/// The backends a row runs on.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Backend {
    Tree,
    Vm,
    Native,
    Wasm,
}

const ALL_BACKENDS: [Backend; 4] = [Backend::Tree, Backend::Vm, Backend::Native, Backend::Wasm];

/// Runs `src` on one backend and returns its integer value. `None` when the
/// host has no native target or no `wasmtime`.
fn run_on(backend: Backend, name: &str, src: &str) -> Option<Result<i64, String>> {
    let interp = |res: Result<Value, String>| {
        res.and_then(|v| match v {
            Value::Int(n) => n.to_string().parse().map_err(|_| n.to_string()),
            other => Err(format!("{other:?}")),
        })
    };
    match backend {
        Backend::Tree => Some(interp(tree_eval(src))),
        Backend::Vm => Some(interp(vm_eval(src))),
        Backend::Native => host_target().map(|target| {
            let dir = unique_dir(name);
            let res = build(&dir, src, "exe", target, "main.bin")
                .and_then(|exe| run_artifact(Command::new(exe)));
            let _ = std::fs::remove_dir_all(&dir);
            res
        }),
        Backend::Wasm => wasmtime().map(|bin| {
            let dir = unique_dir(name);
            let res = build(&dir, src, "wasm", "wasm32-wasip1", "main.wasm")
                .and_then(|wasm| run_artifact(wasm_cmd(&bin, &wasm)));
            let _ = std::fs::remove_dir_all(&dir);
            res
        }),
    }
}

fn backend_name(backend: Backend) -> &'static str {
    match backend {
        Backend::Tree => "tree",
        Backend::Vm => "vm",
        Backend::Native => "native",
        Backend::Wasm => "wasm",
    }
}

/// Runs `src` on `backends` and returns one failure line per backend whose
/// value differs from `want` (ADR 0136 A1).
fn backend_failures(name: &str, src: &str, want: i64, backends: &[Backend]) -> Vec<String> {
    backends
        .iter()
        .filter_map(|&backend| {
            let label = backend_name(backend);
            match run_on(backend, name, src)? {
                Ok(got) if got == want => None,
                Ok(got) => Some(format!("{name} on {label}: got {got}, want {want}")),
                Err(e) => Some(format!("{name} on {label}: {e}")),
            }
        })
        .collect()
}

fn assert_rows(rows: Vec<(&str, String, i64)>) {
    let failures: Vec<String> = rows
        .iter()
        .flat_map(|(name, src, want)| backend_failures(name, src, *want, &ALL_BACKENDS))
        .collect();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn fold_map_src() -> String {
    prelude_only("enc (foldMap single [1, 2, 4])")
}

#[test]
fn adr0136_i1_i4_i5_a1_list_functions_agree() {
    let rows = vec![
        ("sum_empty", with_list("List.sum []"), 0),
        ("sum_one", with_list("List.sum [5]"), 5),
        ("sum_three", with_list("List.sum [1, 2, 4]"), 7),
        ("foldl", with_list("List.foldl sub 0 [1, 2, 4]"), -7),
        ("foldl_strict", with_list("List.foldl' add 0 [1, 2, 4]"), 7),
        ("foldr", with_list("List.foldr sub 0 [1, 2, 4]"), 3),
        (
            "unqualified_foldr",
            prelude_only("foldr sub 0 [1, 2, 4]"),
            3,
        ),
        (
            "unqualified_foldl_strict",
            prelude_only("foldl' sub 0 [1, 2, 4]"),
            -7,
        ),
        (
            "unqualified_foldl",
            prelude_only("foldl sub 0 [1, 2, 4]"),
            -7,
        ),
        ("unqualified_sum", prelude_only("sum [1, 2, 4]"), 7),
        (
            "user_foldr",
            "foldr :: (Int -> Int -> Int) -> Int -> List Int -> Int\n\
             foldr _ acc [] = acc\n\
             foldr f acc (x : r) = f x (foldr f acc r)\n\n\
             sub :: Int -> Int -> Int\n\
             sub a b = a - b\n\n\
             pub main :: Int\n\
             main = foldr sub 0 [1, 2, 4]\n"
                .to_owned(),
            3,
        ),
    ];
    assert_rows(rows);
    // `foldMap` on wasm is checked by `adr0136_i4_i5_a1_fold_map_on_wasm`.
    let failures = backend_failures(
        "unqualified_foldmap",
        &fold_map_src(),
        enc(&[1, 2, 4]),
        &[Backend::Tree, Backend::Vm, Backend::Native],
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The wasm row of `foldMap single [1, 2, 4]`. The mCore calls
/// `List.concatMap`, but the mimoid wasm code generator traps on a recursive
/// list append (`f x ++ go r`) on `[1, 2, 4]`, with or without
/// this ADR, so the row cannot pass until mimoid fixes it.
#[test]
#[ignore = "mimoid wasm traps on recursive `++` over [1, 2, 4] (also before ADR 0136)"]
fn adr0136_i4_i5_a1_fold_map_on_wasm() {
    let failures = backend_failures(
        "unqualified_foldmap_wasm",
        &fold_map_src(),
        enc(&[1, 2, 4]),
        &[Backend::Wasm],
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn adr0136_i2_i5_a1_guard_falls_through_equations() {
    let g = "g :: Int -> Int\ng n | n <= 0 = 100\ng n = n + 1\n\n";
    let rows = vec![
        ("take_0", with_list("enc (List.take 0 [1, 2, 4])"), enc(&[])),
        (
            "take_2",
            with_list("enc (List.take 2 [1, 2, 4])"),
            enc(&[1, 2]),
        ),
        (
            "take_3",
            with_list("enc (List.take 3 [1, 2, 4])"),
            enc(&[1, 2, 4]),
        ),
        (
            "take_4",
            with_list("enc (List.take 4 [1, 2, 4])"),
            enc(&[1, 2, 4]),
        ),
        ("take_empty", with_list("enc (List.take 2 [])"), enc(&[])),
        (
            "drop_0",
            with_list("enc (List.drop 0 [1, 2, 4])"),
            enc(&[1, 2, 4]),
        ),
        (
            "drop_1",
            with_list("enc (List.drop 1 [1, 2, 4])"),
            enc(&[2, 4]),
        ),
        ("drop_3", with_list("enc (List.drop 3 [1, 2, 4])"), enc(&[])),
        ("drop_4", with_list("enc (List.drop 4 [1, 2, 4])"), enc(&[])),
        ("g_5", format!("{g}pub main :: Int\nmain = g 5\n"), 6),
        ("g_0", format!("{g}pub main :: Int\nmain = g 0\n"), 100),
    ];
    assert_rows(rows);
}

#[test]
fn adr0136_i3_i5_a1_guard_falls_through_case_arms() {
    let h = "h :: Int -> Int\nh x = case x of {\n  n | n > 10 -> 1\n  n -> n + 1\n}\n\n";
    let rows = vec![
        (
            "case_literal_5",
            "pub main :: Int\nmain = case 5 of {\n  n | n > 10 -> 1\n  n -> n + 1\n}\n".to_owned(),
            6,
        ),
        ("case_arg_5", format!("{h}pub main :: Int\nmain = h 5\n"), 6),
        (
            "case_arg_20",
            format!("{h}pub main :: Int\nmain = h 20\n"),
            1,
        ),
    ];
    assert_rows(rows);
}

/// Lowers `pub main :: Int; main = 1` and replaces the body of `main` with
/// `body`, then encodes the package as an `MCOR` binary.
fn mcor_with_main_body(body: CoreExpr) -> Vec<u8> {
    let src = "pub main :: Int\nmain = 1\n";
    let mut bag = DiagnosticBag::new();
    let module = parse_module(FILE, src, &mut bag).expect("parse");
    let mut lowered = lower_module_to_mcore_with_meta(&module).expect("lower");
    let main = lowered
        .program
        .funcs
        .iter_mut()
        .find(|f| f.name == "main")
        .expect("main");
    main.body = body;
    emit_mcore_ir_from_lowered(lowered, &BuildConfig::default())
        .expect("emit mcore-ir")
        .binary
}

/// The native (host) and wasm32-wasip1 compile options for a mimoid build.
fn compile_targets() -> Vec<(&'static str, mimoid::CompileOptions)> {
    let mut targets = vec![(
        "wasm",
        mimoid::CompileOptions {
            target: mimoid::TargetTriple::Wasm32Wasip1,
            emit: mimoid::EmitKind::Auto,
            ..mimoid::CompileOptions::default()
        },
    )];
    if let Some(target) = host_mimoid_target() {
        targets.push((
            "native",
            mimoid::CompileOptions {
                target,
                emit: mimoid::EmitKind::Exe,
                ..mimoid::CompileOptions::default()
            },
        ));
    }
    targets
}

#[test]
fn adr0136_i7_match_failure_exits_nonzero() {
    let mcor = mcor_with_main_body(CoreExpr::MatchFail);
    let wasmtime = wasmtime();
    let mut failures = Vec::new();
    for (backend, opts) in compile_targets() {
        let out = match link_mcore_binaries_with_mimoid(&[&mcor], &opts) {
            Ok(out) => out,
            Err(bag) => {
                failures.push(format!("{backend}: build failed: {:?}", bag.resolve()));
                continue;
            }
        };
        let dir = unique_dir(&format!("match_fail_{backend}"));
        let cmd = if backend == "wasm" {
            let Some(bin) = wasmtime.as_ref() else {
                continue;
            };
            let path = dir.join("main.wasm");
            std::fs::write(&path, &out.artifact).expect("write wasm");
            wasm_cmd(bin, &path)
        } else {
            let path = dir.join("main.bin");
            std::fs::write(&path, &out.artifact).expect("write exe");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                    .expect("chmod");
            }
            Command::new(path)
        };
        let mut cmd = cmd;
        let (res, elapsed) = run_limited(&mut cmd);
        let _ = std::fs::remove_dir_all(&dir);
        let Some(res) = res else {
            failures.push(format!("{backend}: timed out after {elapsed:?}"));
            continue;
        };
        let stderr = String::from_utf8_lossy(&res.stderr);
        // mimoid root ADR 0163: the run writes the match-failure message to
        // standard error and exits with 70.
        if res.status.code() != Some(70)
            || !stderr.starts_with("mimoid: runtime error 7: match failure")
        {
            failures.push(format!(
                "{backend}: status {:?}, stdout: {}, stderr: {stderr}",
                res.status.code(),
                String::from_utf8_lossy(&res.stdout)
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn adr0136_i6_a2_unknown_builtin_rejected_at_build() {
    // `Foldable.foldr` is a standard-library canonical name without a
    // definition, so the mcore-ir lowering passes it as a `Stub` builtin that
    // no code generator implements.
    let lit = |n| CoreExpr::Lit(CoreLit::Int(BigInt::from_i64(n)));
    let mcor = mcor_with_main_body(CoreExpr::App {
        func: "Foldable.foldr".to_owned(),
        args: vec![lit(0), lit(0), lit(0)],
        is_tail: false,
    });
    let mut failures = Vec::new();
    for (backend, opts) in compile_targets() {
        match link_mcore_binaries_with_mimoid(&[&mcor], &opts) {
            Ok(_) => failures.push(format!("{backend}: build succeeded")),
            Err(bag) => {
                let diags = bag.resolve();
                let ok = diags.iter().any(|d| {
                    d.code().as_str() == "E09008" && d.message().contains("Foldable.foldr")
                });
                if !ok {
                    failures.push(format!("{backend}: {diags:?}"));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
