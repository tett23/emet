use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use emet::json::parse_json;
use emet::run_cli;

fn unique_temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!(
        "emet_adr0101_{label}_{}_{nanos}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn run_cli_captured(args: &[&str]) -> (i32, String, String) {
    let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = run_cli(&owned, &mut stdout, &mut stderr);
    (
        code,
        String::from_utf8_lossy(&stdout).into_owned(),
        String::from_utf8_lossy(&stderr).into_owned(),
    )
}

fn collect_relative_files(root: &Path) -> BTreeSet<PathBuf> {
    fn walk(base: &Path, cur: &Path, out: &mut BTreeSet<PathBuf>) {
        let entries = fs::read_dir(cur).expect("read_dir");
        for entry in entries {
            let entry = entry.expect("dir entry");
            let path = entry.path();
            if path.is_dir() {
                walk(base, &path, out);
            } else {
                let rel = path.strip_prefix(base).expect("strip_prefix").to_path_buf();
                out.insert(rel);
            }
        }
    }
    let mut out = BTreeSet::new();
    walk(root, root, &mut out);
    out
}

fn write_sample_project(dir: &Path) {
    fs::create_dir_all(dir.join("src")).expect("create src");
    fs::write(
        dir.join("emet.toml"),
        "[package]\nname = \"check_pkg\"\nversion = \"0.1.0\"\n",
    )
    .expect("write emet.toml");
    fs::write(
        dir.join("src/math.emet"),
        "\
pub addOne :: Int -> Int
addOne x = x + 1
",
    )
    .expect("write math.emet");
    fs::write(
        dir.join("src/main.emet"),
        "\
import package::math::{addOne}

pub main :: Int
main = addOne 41
",
    )
    .expect("write main.emet");
}

#[test]
fn adr0101_i1_check_passes_without_writing_artifacts() {
    // 1. Single `.emet` file passes and writes no artifact files.
    let single_dir = unique_temp_dir("single_ok");
    let src_path = single_dir.join("sample.emet");
    fs::write(
        &src_path,
        "\
add :: Int -> Int -> Int
add x y = x + y

main :: Int
main = add 20 22
",
    )
    .expect("write sample.emet");
    let before_single = collect_relative_files(&single_dir);

    let (code, out, err) = run_cli_captured(&["check", src_path.to_str().expect("utf8")]);
    assert_eq!(code, 0, "check stderr: {err}");
    assert!(out.is_empty(), "expected empty stdout, got: {out}");
    assert!(err.is_empty(), "expected empty stderr, got: {err}");
    assert_eq!(
        collect_relative_files(&single_dir),
        before_single,
        "check must not create any artifact files"
    );

    // `--no-opt` and `--target` / `--emit` flags also succeed without artifacts.
    let (noopt_code, noopt_out, noopt_err) = run_cli_captured(&[
        "check",
        "--no-opt",
        "--target",
        "x86_64-unknown-linux-gnu",
        "--emit",
        "exe",
        src_path.to_str().expect("utf8"),
    ]);
    assert_eq!(noopt_code, 0, "check --no-opt stderr: {noopt_err}");
    assert!(noopt_out.is_empty());
    assert!(noopt_err.is_empty());
    assert_eq!(collect_relative_files(&single_dir), before_single);

    // 2. `emet.toml` project passes via explicit directory path and via default `.` cwd.
    let pkg_dir = unique_temp_dir("pkg_ok");
    write_sample_project(&pkg_dir);
    let before_pkg = collect_relative_files(&pkg_dir);

    let (pkg_code, pkg_out, pkg_err) =
        run_cli_captured(&["check", pkg_dir.to_str().expect("utf8")]);
    assert_eq!(pkg_code, 0, "pkg check stderr: {pkg_err}");
    assert!(pkg_out.is_empty());
    assert!(pkg_err.is_empty());
    assert_eq!(collect_relative_files(&pkg_dir), before_pkg);

    let cwd_out = Command::new(env!("CARGO_BIN_EXE_emet"))
        .current_dir(&pkg_dir)
        .args(["check"])
        .output()
        .expect("run emet check in project root");
    assert_eq!(
        cwd_out.status.code(),
        Some(0),
        "cwd check stderr: {}",
        String::from_utf8_lossy(&cwd_out.stderr)
    );
    assert!(cwd_out.stdout.is_empty());
    assert!(cwd_out.stderr.is_empty());
    assert_eq!(collect_relative_files(&pkg_dir), before_pkg);

    let _ = fs::remove_dir_all(&single_dir);
    let _ = fs::remove_dir_all(&pkg_dir);
}

#[test]
fn adr0101_i2_check_reports_compile_and_target_errors() {
    let dir = unique_temp_dir("errors");

    // 1. Type error exits 1 with diagnostics on stderr and creates no files.
    let type_err_file = dir.join("type_err.emet");
    fs::write(
        &type_err_file,
        "\
bad :: Int -> Int
bad x = x + True
",
    )
    .expect("write type_err.emet");
    let before = collect_relative_files(&dir);

    let (te_code, te_out, te_err) =
        run_cli_captured(&["check", type_err_file.to_str().expect("utf8")]);
    assert_eq!(
        te_code, 1,
        "expected exit 1 for type error, stderr: {te_err}"
    );
    assert!(te_out.is_empty());
    assert!(!te_err.is_empty());
    assert_eq!(collect_relative_files(&dir), before);

    // 2. Syntax error exits 1 and creates no files.
    let syntax_err_file = dir.join("syntax_err.emet");
    fs::write(&syntax_err_file, "broken :: Int ->\nbroken x =\n").expect("write syntax_err.emet");
    let before_syntax = collect_relative_files(&dir);

    let (se_code, se_out, se_err) =
        run_cli_captured(&["check", syntax_err_file.to_str().expect("utf8")]);
    assert_eq!(
        se_code, 1,
        "expected exit 1 for syntax error, stderr: {se_err}"
    );
    assert!(se_out.is_empty());
    assert!(!se_err.is_empty());
    assert_eq!(collect_relative_files(&dir), before_syntax);

    // 3. Incompatible --target / --emit exits 1 with E09009 diagnostic.
    let (tgt_code, tgt_out, tgt_err) = run_cli_captured(&[
        "check",
        "--target",
        "aarch64-apple-darwin",
        "--emit",
        "wasm",
    ]);
    assert_eq!(
        tgt_code, 1,
        "expected exit 1 for target/emit mismatch: {tgt_err}"
    );
    assert!(tgt_out.is_empty());
    assert!(
        tgt_err.contains("E09009"),
        "expected E09009 in stderr, got: {tgt_err}"
    );
    assert_eq!(collect_relative_files(&dir), before_syntax);

    // 4. CLI usage error and missing input path exit 2.
    let (unk_code, _, unk_err) = run_cli_captured(&["check", "--unknown-option"]);
    assert_eq!(unk_code, 2, "expected exit 2 for unknown flag: {unk_err}");

    let missing = dir.join("does_not_exist.emet");
    let (miss_code, _, miss_err) = run_cli_captured(&["check", missing.to_str().expect("utf8")]);
    assert_eq!(miss_code, 2, "expected exit 2 for missing path: {miss_err}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0101_i3_check_help_and_json_format() {
    // 1. GLOBAL_HELP lists `check`, and `emet help check` matches `emet check --help` / `-h`.
    let (g_code, g_out, g_err) = run_cli_captured(&["--help"]);
    assert_eq!(g_code, 0);
    assert!(g_err.is_empty());
    assert!(g_out.contains("check"), "global help missing `check`");

    let (h1_code, h1_out, h1_err) = run_cli_captured(&["help", "check"]);
    let (h2_code, h2_out, h2_err) = run_cli_captured(&["check", "--help"]);
    let (h3_code, h3_out, h3_err) = run_cli_captured(&["check", "-h"]);
    assert_eq!(h1_code, 0);
    assert_eq!(h2_code, 0);
    assert_eq!(h3_code, 0);
    assert!(h1_err.is_empty());
    assert!(h2_err.is_empty());
    assert!(h3_err.is_empty());
    assert_eq!(h1_out, h2_out, "`help check` and `check --help` must match");
    assert_eq!(h2_out, h3_out, "`check --help` and `check -h` must match");
    assert!(h1_out.contains("Usage:"));
    assert!(h1_out.contains("--target"));
    assert!(h1_out.contains("--emit"));
    assert!(h1_out.contains("--stdlib"));
    assert!(h1_out.contains("--no-opt"));
    assert!(h1_out.contains("--format"));

    // 2. `--format json` produces empty output on success and valid JSON lines on error.
    let dir = unique_temp_dir("json");
    let ok_file = dir.join("ok.emet");
    fs::write(&ok_file, "main :: Int\nmain = 1\n").expect("write ok.emet");
    let (ok_code, ok_out, ok_err) =
        run_cli_captured(&["check", "--format", "json", ok_file.to_str().expect("utf8")]);
    assert_eq!(ok_code, 0, "json ok stderr: {ok_err}");
    assert!(ok_out.is_empty());
    assert!(ok_err.is_empty());

    let err_file = dir.join("err.emet");
    fs::write(&err_file, "bad :: Int\nbad = True\n").expect("write err.emet");
    let before = collect_relative_files(&dir);
    let (err_code, err_out, err_err) = run_cli_captured(&[
        "check",
        "--format",
        "json",
        err_file.to_str().expect("utf8"),
    ]);
    assert_eq!(err_code, 1, "expected exit 1 for json type error");
    assert!(err_out.is_empty());
    assert!(!err_err.is_empty(), "expected json diagnostics on stderr");
    for line in err_err.lines() {
        let parsed = parse_json(line).expect("check json line");
        assert!(
            parsed.get("code").is_some(),
            "json diagnostic missing code: {line}"
        );
    }
    assert_eq!(collect_relative_files(&dir), before);

    let _ = fs::remove_dir_all(&dir);
}
