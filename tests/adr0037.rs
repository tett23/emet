use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Mutex;

static WASI_CARGO_LOCK: Mutex<()> = Mutex::new(());

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn run_wasi_cargo(args: &[&str], rustflags: Option<&str>) -> Output {
    let _guard = WASI_CARGO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut cmd = Command::new("cargo");
    cmd.current_dir(repo_root())
        .env("CARGO_INCREMENTAL", "0")
        .args(args);
    if let Some(flags) = rustflags {
        cmd.env("RUSTFLAGS", flags);
    }
    cmd.output().expect("spawn cargo for wasm32-wasip1")
}

fn assert_no_warnings(output: &Output, context: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let warning_lines: Vec<&str> = stderr
        .lines()
        .filter(|line| line.starts_with("warning:"))
        .collect();
    assert!(
        warning_lines.is_empty(),
        "{context}: unexpected compiler/cargo warnings:\n{stderr}"
    );
}

fn parse_ar_symbol_table(archive_bytes: &[u8]) -> BTreeSet<String> {
    assert!(
        archive_bytes.starts_with(b"!<arch>\n"),
        "archive must start with !<arch>\\n"
    );
    let mut pos = 8usize;
    let mut symbols = BTreeSet::new();
    while pos + 60 <= archive_bytes.len() {
        let hdr = &archive_bytes[pos..pos + 60];
        assert_eq!(&hdr[58..60], b"`\n", "invalid ar member header magic");
        let name = std::str::from_utf8(&hdr[0..16])
            .expect("ascii member name")
            .trim();
        let size_str = std::str::from_utf8(&hdr[48..58])
            .expect("ascii member size")
            .trim();
        let size: usize = size_str.parse().expect("parse ar member size");
        let body_start = pos + 60;
        let body_end = body_start + size;
        assert!(body_end <= archive_bytes.len(), "truncated ar member");
        if name == "/" {
            let body = &archive_bytes[body_start..body_end];
            if body.len() >= 4 {
                let count = u32::from_be_bytes([body[0], body[1], body[2], body[3]]) as usize;
                let strtab_start = 4 + count * 4;
                if strtab_start <= body.len() {
                    for sym in body[strtab_start..].split(|&b| b == 0).take(count) {
                        if let Ok(s) = std::str::from_utf8(sym)
                            && !s.is_empty()
                        {
                            symbols.insert(s.to_owned());
                        }
                    }
                }
            }
            break;
        }
        pos = body_end + (body_end & 1);
    }
    symbols
}

#[test]
fn adr0037_i1_wasm32_wasip1_staticlib_builds_cleanly() {
    // 1. Default invocation (`cargo build --target wasm32-wasip1 --locked`) with `-D warnings`
    //    must compile cleanly and produce `target/wasm32-wasip1/debug/libemet.a`.
    let out_default = run_wasi_cargo(
        &["build", "--target", "wasm32-wasip1", "--locked"],
        Some("-D warnings"),
    );
    let stderr_default = String::from_utf8_lossy(&out_default.stderr);
    assert!(
        out_default.status.success(),
        "cargo build --target wasm32-wasip1 --locked failed (exit {:?}):\n{stderr_default}",
        out_default.status.code()
    );

    // 2. Library-only invocation (`--lib`) avoids the `bin` vs `cdylib` `emet.wasm` filename
    //    collision warning and must finish with zero warnings.
    let out_lib = run_wasi_cargo(
        &["build", "--target", "wasm32-wasip1", "--lib", "--locked"],
        Some("-D warnings"),
    );
    let stderr_lib = String::from_utf8_lossy(&out_lib.stderr);
    assert!(
        out_lib.status.success(),
        "cargo build --target wasm32-wasip1 --lib --locked failed (exit {:?}):\n{stderr_lib}",
        out_lib.status.code()
    );
    assert_no_warnings(&out_lib, "wasm32-wasip1 --lib debug build");

    let staticlib = repo_root().join("target/wasm32-wasip1/debug/libemet.a");
    assert!(
        staticlib.is_file(),
        "expected staticlib at {}",
        staticlib.display()
    );
    let bytes = fs::read(&staticlib).expect("read debug libemet.a");
    assert!(
        bytes.starts_with(b"!<arch>\n"),
        "debug libemet.a must be a valid ar archive"
    );
    assert!(bytes.len() > 1024, "debug libemet.a must be non-empty");
}

#[test]
fn adr0037_i2_wasi_staticlib_exports_c_abi_and_cargo_only_mimoid() {
    let root = repo_root();
    let cargo_toml = fs::read_to_string(root.join("Cargo.toml")).expect("read Cargo.toml");
    let deps_section = cargo_toml
        .split("[dependencies]")
        .nth(1)
        .and_then(|s| s.split("\n[").next())
        .expect("[dependencies] section in Cargo.toml");
    let dep_names: Vec<&str> = deps_section
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.split('=').next().map(str::trim))
        .collect();
    assert_eq!(
        dep_names,
        vec!["mimoid"],
        "Cargo.toml [dependencies] must contain only mimoid, got {dep_names:?}"
    );

    let cargo_lock = fs::read_to_string(root.join("Cargo.lock")).expect("read Cargo.lock");
    for forbidden in ["\"wasi\"", "\"libc\"", "\"getrandom\"", "\"wasi-libc\""] {
        assert!(
            !cargo_lock.contains(forbidden),
            "Cargo.lock must not contain {forbidden}"
        );
    }

    let out = run_wasi_cargo(
        &["build", "--target", "wasm32-wasip1", "--lib", "--locked"],
        Some("-D warnings"),
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "cargo build --target wasm32-wasip1 --lib --locked failed:\n{stderr}"
    );
    assert_no_warnings(&out, "wasm32-wasip1 --lib build");

    let staticlib = root.join("target/wasm32-wasip1/debug/libemet.a");
    assert!(staticlib.is_file(), "libemet.a must exist");

    let ar_out = Command::new("ar")
        .arg("-t")
        .arg(&staticlib)
        .output()
        .expect("run ar -t on libemet.a");
    assert!(
        ar_out.status.success(),
        "ar -t failed: {}",
        String::from_utf8_lossy(&ar_out.stderr)
    );
    let ar_list = String::from_utf8_lossy(&ar_out.stdout);
    assert!(
        ar_list
            .lines()
            .any(|l| l.trim().ends_with(".o") || l.trim().starts_with('/')),
        "libemet.a must contain archive members, got:\n{ar_list}"
    );

    let archive_bytes = fs::read(&staticlib).expect("read libemet.a");
    let symbols = parse_ar_symbol_table(&archive_bytes);
    let required_c_abi_symbols = [
        "emet_engine_new",
        "emet_engine_free",
        "emet_engine_set_host_callback",
        "emet_load_memory_project",
        "emet_program_free",
        "emet_call_cbor",
        "emet_compile_cbor",
        "emet_ide_query_cbor",
        "emet_buffer_free",
    ];
    for sym in required_c_abi_symbols {
        assert!(
            symbols.contains(sym),
            "libemet.a symbol index must export C ABI symbol `{sym}`"
        );
    }

    assert!(
        archive_bytes
            .windows(b"wasi_snapshot_preview1".len())
            .any(|w| w == b"wasi_snapshot_preview1"),
        "libemet.a must declare wasi_snapshot_preview1 import"
    );
    assert!(
        archive_bytes
            .windows(b"random_get".len())
            .any(|w| w == b"random_get"),
        "libemet.a must reference random_get WASI primitive"
    );
    assert!(
        !archive_bytes
            .windows(b"wasi-libc".len())
            .any(|w| w == b"wasi-libc"),
        "libemet.a must not depend on wasi-libc"
    );
}

#[test]
fn adr0037_i3_native_os_and_musl_runtime_tests_preserved() {
    use emet::runtime::os::{self, SigNote};
    use emet::runtime::x509::CertPool;

    let pid = os::pid().expect("host os::pid");
    assert!(pid > 0, "pid must be positive");

    let t0 = os::monotonic_nanos().expect("monotonic_nanos t0");
    os::sleep_ms(1).expect("sleep_ms(1)");
    let t1 = os::monotonic_nanos().expect("monotonic_nanos t1");
    assert!(t1 >= t0, "monotonic clock must be non-decreasing");

    let wall = os::wall_time_secs().expect("wall_time_secs");
    assert!(wall > 1_700_000_000, "unexpected wall_time_secs: {wall}");

    let mut entropy = [0u8; 32];
    os::random_bytes(&mut entropy).expect("random_bytes");
    assert!(
        entropy.iter().any(|&b| b != 0),
        "random_bytes must not return all-zero entropy"
    );

    let note = SigNote::new().expect("SigNote::new");
    assert!(!note.read_is_nonblocking());
    assert!(note.write_is_nonblocking());
    note.wake().expect("SigNote::wake");
    assert!(note.try_wait().expect("SigNote::try_wait after wake"));
    assert!(!note.try_wait().expect("SigNote::try_wait drained"));
    note.wake().expect("SigNote::wake before wait");
    note.wait().expect("SigNote::wait");

    let roots = CertPool::load_system_roots();
    if cfg!(target_os = "macos") {
        assert!(roots.is_system_trust());
    } else if cfg!(target_os = "linux") {
        assert!(!roots.is_system_trust());
    }
}

#[test]
fn adr0037_a1_wasi_runtime_compiles_without_warnings_and_produces_staticlib() {
    let clippy = run_wasi_cargo(
        &[
            "clippy",
            "--target",
            "wasm32-wasip1",
            "--lib",
            "--locked",
            "--",
            "-D",
            "warnings",
        ],
        None,
    );
    let clippy_err = String::from_utf8_lossy(&clippy.stderr);
    assert!(
        clippy.status.success(),
        "cargo clippy --target wasm32-wasip1 --lib --locked -- -D warnings failed:\n{clippy_err}"
    );
    assert_no_warnings(&clippy, "wasm32-wasip1 clippy");

    let release = run_wasi_cargo(
        &[
            "build",
            "--target",
            "wasm32-wasip1",
            "--lib",
            "--release",
            "--locked",
        ],
        Some("-D warnings"),
    );
    let release_err = String::from_utf8_lossy(&release.stderr);
    assert!(
        release.status.success(),
        "cargo build --target wasm32-wasip1 --lib --release --locked failed:\n{release_err}"
    );
    assert_no_warnings(&release, "wasm32-wasip1 --lib release build");

    let rel_staticlib = repo_root().join("target/wasm32-wasip1/release/libemet.a");
    assert!(
        rel_staticlib.is_file(),
        "expected release staticlib at {}",
        rel_staticlib.display()
    );
    let bytes = fs::read(&rel_staticlib).expect("read release libemet.a");
    let symbols = parse_ar_symbol_table(&bytes);
    assert!(
        symbols.contains("emet_engine_new"),
        "release libemet.a must export emet_engine_new"
    );
}

fn assert_all_uses_pinned_to_sha(workflow_path: &Path) {
    let text = fs::read_to_string(workflow_path).expect("read workflow");
    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed
            .strip_prefix("uses:")
            .or_else(|| trimmed.strip_prefix("- uses:"))
        {
            let target = rest.trim().split('#').next().unwrap().trim();
            let (_action, rev) = target.split_once('@').unwrap_or_else(|| {
                panic!(
                    "{}:{}: uses target `{target}` missing @SHA",
                    workflow_path.display(),
                    idx + 1
                )
            });
            assert!(
                rev.len() == 40 && rev.bytes().all(|b| b.is_ascii_hexdigit()),
                "{}:{}: action ref `{rev}` must be 40-char hex SHA",
                workflow_path.display(),
                idx + 1
            );
        }
    }
}

#[test]
fn adr0037_a2_ci_workflow_verifies_wasm32_wasip1_build() {
    let ci_path = repo_root().join(".github/workflows/ci.yml");
    let ci_yml = fs::read_to_string(&ci_path).expect("read .github/workflows/ci.yml");

    assert!(
        ci_yml.contains("rustup target add wasm32-wasip1"),
        "ci.yml must install wasm32-wasip1 target"
    );
    assert!(
        ci_yml.contains("cargo build") && ci_yml.contains("--target wasm32-wasip1"),
        "ci.yml must build wasm32-wasip1 target"
    );
    assert!(
        ci_yml.contains("libemet.a"),
        "ci.yml must verify libemet.a artifact"
    );
    assert!(
        ci_yml.contains("x86_64-unknown-linux-musl") && ci_yml.contains("+crt-static"),
        "ci.yml must preserve static musl verification"
    );
    assert!(
        ci_yml.contains("validate-budgets.sh"),
        "ci.yml must preserve budget validation"
    );

    assert_all_uses_pinned_to_sha(&ci_path);
}

#[test]
fn adr0037_a3_docs_specs_readme_and_musl_synced() {
    let root = repo_root();
    let adr0037 = fs::read_to_string(root.join("docs/adr/0037-wasm32-wasip1-staticlib-support.md"))
        .expect("read ADR 0037");
    let specs = fs::read_to_string(root.join("docs/specifications.md")).expect("read specs");
    let roadmap = fs::read_to_string(root.join("docs/roadmap.md")).expect("read roadmap");
    let readme = fs::read_to_string(root.join("README.md")).expect("read README.md");
    let readme_ja = fs::read_to_string(root.join("README.ja.md")).expect("read README.ja.md");
    let ci_yml = fs::read_to_string(root.join(".github/workflows/ci.yml")).expect("read ci.yml");

    assert!(
        adr0037.contains("\nStatus: accepted\n"),
        "ADR 0037 must have Status: accepted"
    );
    assert!(
        specs.contains("0037-wasm32-wasip1-staticlib-support.md"),
        "docs/specifications.md must link to ADR 0037"
    );
    assert!(
        specs.contains("wasm32-wasip1") && specs.contains("libemet.a"),
        "docs/specifications.md must document wasm32-wasip1 staticlib support"
    );
    assert!(
        !roadmap.contains("wasm32-wasip1` 静的ライブラリ対応（未実装）"),
        "docs/roadmap.md must remove implemented ADR 0037 item"
    );
    assert!(
        readme.contains("wasm32-wasip1") && readme.contains("libemet.a"),
        "README.md must mention wasm32-wasip1 and libemet.a"
    );
    assert!(
        readme_ja.contains("wasm32-wasip1") && readme_ja.contains("libemet.a"),
        "README.ja.md must mention wasm32-wasip1 and libemet.a"
    );
    assert!(
        ci_yml.contains("x86_64-unknown-linux-musl") && ci_yml.contains("+crt-static"),
        "ci.yml must preserve static musl contract"
    );
}
