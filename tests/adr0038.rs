use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::Mutex;

use emet::cbor::{encode_cbor, parse_cbor};
use emet::compiler::TargetTriple;
use emet::compiler::mcore_ir::{
    FrontendCoreModule, FrontendCtor, FrontendExpr, FrontendFunc, FrontendValType,
    MCORE_IR_SCHEMA_VERSION_V2,
};
use emet::embed::{EmbedCompileOptions, EmbedEmitKind, EmbedEngine, MimoidValType};
use emet::ffi::{
    EmetBytes, emet_buffer_free, emet_compile_cbor, emet_engine_free, emet_engine_new,
    emet_load_memory_project, emet_program_free,
};
use emet::json::JsonValue;

const EXPECTED_MIMOID_REV: &str = "fb775e01a6c0bed3d04fa6cf4c68834269005757";
const OLD_MIMOID_REV: &str = "cf3770237104445c85b99651a9b9874612c142fd";

static WASI_CARGO_LOCK: Mutex<()> = Mutex::new(());

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn target_dir() -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| repo_root().join("target"))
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

#[test]
fn adr0098_a1_adr0090_i2_adr0062_i1_adr0061_i1_adr0038_i1_cargo_mimoid_head_rev_and_fuzz_lock_zero_deps()
 {
    let root = repo_root();

    let cargo_toml = fs::read_to_string(root.join("Cargo.toml")).expect("read Cargo.toml");
    let deps_section = cargo_toml
        .split("[dependencies]")
        .nth(1)
        .and_then(|rest| rest.split("\n[").next())
        .expect("[dependencies] section in Cargo.toml");
    let mut seen_mimoid = false;
    for line in deps_section.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let key = trimmed.split('=').next().unwrap_or("").trim();
        assert!(
            matches!(key, "mimoid" | "mimoid-hs"),
            "unexpected dependency `{trimmed}`"
        );
        assert!(
            trimmed.contains("default-features = false"),
            "Cargo.toml {key} must keep default-features = false: {trimmed}"
        );
        assert!(
            trimmed.contains(EXPECTED_MIMOID_REV),
            "Cargo.toml {key} rev must be {EXPECTED_MIMOID_REV}: {trimmed}"
        );
        if key == "mimoid" {
            seen_mimoid = true;
        }
    }
    assert!(seen_mimoid, "Cargo.toml must depend on mimoid");

    let cargo_lock = fs::read_to_string(root.join("Cargo.lock")).expect("read Cargo.lock");
    let mut lock_pkgs = Vec::new();
    let mut saw_mimoid_lock = false;
    for line in cargo_lock.lines() {
        if let Some(pkg) = line.strip_prefix("name = \"") {
            let name = pkg.trim_end_matches('"');
            assert!(
                matches!(
                    name,
                    "emet"
                        | "mimoid"
                        | "mimoid-hs"
                        | "mimoid-ir"
                        | "mimoid-lang-common"
                        | "mimoid-native"
                        | "mimoid-wasm"
                ),
                "Cargo.lock must contain only emet and mimoid workspace crates, found `{name}`"
            );
            lock_pkgs.push(name.to_owned());
        }
        if line.contains("mimoid.git") && line.contains(EXPECTED_MIMOID_REV) {
            saw_mimoid_lock = true;
        }
    }
    assert_eq!(
        lock_pkgs,
        vec![
            "emet".to_owned(),
            "mimoid".to_owned(),
            "mimoid-hs".to_owned(),
            "mimoid-ir".to_owned(),
            "mimoid-lang-common".to_owned(),
            "mimoid-native".to_owned(),
            "mimoid-wasm".to_owned(),
        ],
        "Cargo.lock must contain exactly emet and mimoid workspace crates"
    );
    assert!(
        saw_mimoid_lock,
        "Cargo.lock must pin mimoid rev {EXPECTED_MIMOID_REV}"
    );
    assert!(
        !cargo_lock.contains(OLD_MIMOID_REV),
        "Cargo.lock must not retain old mimoid rev {OLD_MIMOID_REV}"
    );

    let fuzz_lock = fs::read_to_string(root.join("fuzz/Cargo.lock")).expect("read fuzz/Cargo.lock");
    assert!(
        fuzz_lock
            .lines()
            .any(|l| l.contains("mimoid.git") && l.contains(EXPECTED_MIMOID_REV)),
        "fuzz/Cargo.lock must pin mimoid rev {EXPECTED_MIMOID_REV}"
    );
    assert!(
        !fuzz_lock.contains(OLD_MIMOID_REV),
        "fuzz/Cargo.lock must not retain old mimoid rev {OLD_MIMOID_REV}"
    );
}

#[test]
fn adr0038_i2_embed_compile_options_default_and_abi_ctors_reachable_pruning() {
    let root = repo_root();
    let embed_src = fs::read_to_string(root.join("src/embed.rs")).expect("read src/embed.rs");
    let default_spreads = embed_src
        .matches("..mimoid::CompileOptions::default()")
        .count();
    assert!(
        default_spreads >= 2,
        "src/embed.rs must use `..mimoid::CompileOptions::default()` in both compile paths, found {default_spreads}"
    );
    let compiler_mod_src =
        fs::read_to_string(root.join("src/compiler/mod.rs")).expect("read src/compiler/mod.rs");
    assert!(
        compiler_mod_src.contains("..mimoid::CompileOptions::default()"),
        "src/compiler/mod.rs must use `..mimoid::CompileOptions::default()`"
    );

    let mut files = BTreeMap::new();
    files.insert(
        "emet.toml".to_owned(),
        "[package]\nname = \"adr0038_ctors\"\nversion = \"0.1.0\"\n".to_owned(),
    );
    files.insert(
        "src/main.emet".to_owned(),
        "\
pub data Choice = PickA | PickB

data UnusedChoice = UnusedOnly

pub pick :: Int -> Choice
pick n = n == 0 ? PickA : PickB

pub tagNum :: Choice -> Int
tagNum c = case c of {
  PickA -> 1
  PickB -> 2
}
"
        .to_owned(),
    );

    let engine = EmbedEngine::new();
    let opts = EmbedCompileOptions {
        target: TargetTriple::Wasm32UnknownUnknown,
        emit: EmbedEmitKind::StaticLib,
        ..EmbedCompileOptions::default()
    };

    let compiled_mem = engine
        .compile_memory_project(&files, &opts)
        .expect("compile_memory_project");
    let loaded = engine
        .load_memory_project(&files)
        .expect("load_memory_project");
    let compiled_loaded = loaded.compile(&opts).expect("LoadedProgram::compile");
    assert_eq!(compiled_mem.artifact, compiled_loaded.artifact);
    assert_eq!(compiled_mem.abi, compiled_loaded.abi);

    let ctor_names: BTreeSet<&str> = compiled_loaded
        .abi
        .ctors
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert!(
        ctor_names.contains("PickA") && ctor_names.contains("PickB"),
        "reachable user ctors must remain in AbiManifest.ctors: {ctor_names:?}"
    );
    for forbidden_unused in [
        "Nothing",
        "Just",
        "Left",
        "Right",
        "UnusedOnly",
        "__TrampEnv",
    ] {
        assert!(
            !ctor_names.contains(forbidden_unused),
            "unused/internal ctor `{forbidden_unused}` must be excluded from AbiManifest.ctors: {ctor_names:?}"
        );
    }
    assert!(
        ctor_names.iter().all(|name| !name.starts_with("__")),
        "AbiManifest.ctors must not expose internal `__*` constructors: {ctor_names:?}"
    );

    // Also test EmbedEngine::link_and_compile_mcore_binaries pruning unused and internal ctors.
    let mcor_mod = FrontendCoreModule {
        schema_version: MCORE_IR_SCHEMA_VERSION_V2,
        source_lang: Some("emet".to_owned()),
        ctors: vec![
            FrontendCtor {
                name: "UsedBox".to_owned(),
                tag: 0,
                arity: 1,
                field_names: vec!["v".to_owned()],
                field_types: vec![FrontendValType::Float64],
            },
            FrontendCtor {
                name: "UnusedBox".to_owned(),
                tag: 1,
                arity: 0,
                field_names: Vec::new(),
                field_types: Vec::new(),
            },
            FrontendCtor {
                name: "__TrampEnv".to_owned(),
                tag: 2,
                arity: 1,
                field_names: vec!["k".to_owned()],
                field_types: vec![FrontendValType::Unknown],
            },
        ],
        builtins: Vec::new(),
        host_effects: Vec::new(),
        funcs: vec![FrontendFunc {
            name: "make_used".to_owned(),
            is_pub: true,
            params: vec!["x".to_owned()],
            param_types: vec![FrontendValType::Float64],
            ret_type: FrontendValType::Unknown,
            constraints: Vec::new(),
            erased_params: BTreeSet::new(),
            unique_params: BTreeSet::new(),
            assumes: Vec::new(),
            inline_hint: Default::default(),
            body: FrontendExpr::MakeCon {
                tag: 0,
                ctor_name: "UsedBox".to_owned(),
                fields: vec![FrontendExpr::Var("x".to_owned())],
            },
        }],
        origins: Vec::new(),
        cafs: Default::default(),
    };
    let bin = mcor_mod.to_binary_bytes().expect("encode mcor_mod");
    let linked = engine
        .link_and_compile_mcore_binaries(&[&bin], &opts)
        .expect("link_and_compile_mcore_binaries");
    let linked_ctors: BTreeSet<&str> = linked.abi.ctors.iter().map(|c| c.name.as_str()).collect();
    assert!(
        linked_ctors.contains("UsedBox"),
        "linked AbiManifest.ctors must retain reachable UsedBox: {linked_ctors:?}"
    );
    assert!(
        !linked_ctors.contains("UnusedBox"),
        "linked AbiManifest.ctors must prune unreachable UnusedBox: {linked_ctors:?}"
    );
    assert!(
        !linked_ctors.contains("__TrampEnv"),
        "linked AbiManifest.ctors must exclude internal __TrampEnv: {linked_ctors:?}"
    );
    let sig = linked
        .abi
        .exports
        .iter()
        .find(|e| e.name == "make_used")
        .expect("make_used export");
    assert_eq!(sig.params, vec![MimoidValType::Float64]);
}

#[test]
fn adr0038_i3_wasi_staticlib_musl_and_cps_trampoline_deep_recursion() {
    let mut files = BTreeMap::new();
    files.insert(
        "emet.toml".to_owned(),
        "[package]\nname = \"adr0038_cps\"\nversion = \"0.1.0\"\n".to_owned(),
    );
    files.insert(
        "src/main.emet".to_owned(),
        "\
pub sumNonTail :: Int -> Int
sumNonTail n = n <= 0 ? 0 : n + sumNonTail (n - 1)

pub main :: Int
main = sumNonTail 10
"
        .to_owned(),
    );

    let engine = EmbedEngine::new();
    let loaded = engine
        .load_memory_project(&files)
        .expect("load non-tail recursive program");

    let wasm_art = loaded
        .compile(&EmbedCompileOptions {
            target: TargetTriple::Wasm32UnknownUnknown,
            emit: EmbedEmitKind::StaticLib,
            ..EmbedCompileOptions::default()
        })
        .expect("compile non-tail recursive module to Wasm");
    assert!(
        wasm_art.wasm.starts_with(b"\0asm\x01\x00\x00\x00"),
        "output must have valid Wasm magic header"
    );
    assert!(
        wasm_art.abi.exports.iter().any(|e| e.name == "sumNonTail"),
        "AbiManifest must export sumNonTail"
    );

    let musl_art = loaded
        .compile(&EmbedCompileOptions {
            target: TargetTriple::X86_64UnknownLinuxMusl,
            emit: EmbedEmitKind::Obj,
            ..EmbedCompileOptions::default()
        })
        .expect("compile non-tail recursive module to x86_64-unknown-linux-musl obj");
    assert!(
        musl_art.artifact.starts_with(b"\x7fELF"),
        "musl obj output must have valid ELF header"
    );

    let wasi_build = run_wasi_cargo(
        &["build", "--target", "wasm32-wasip1", "--lib", "--locked"],
        Some("-D warnings"),
    );
    let wasi_err = String::from_utf8_lossy(&wasi_build.stderr);
    assert!(
        wasi_build.status.success(),
        "cargo build --target wasm32-wasip1 --lib --locked failed:\n{wasi_err}"
    );
    assert_no_warnings(&wasi_build, "wasm32-wasip1 --lib build");

    let staticlib = target_dir().join("wasm32-wasip1/debug/libemet.a");
    assert!(staticlib.is_file(), "libemet.a must be generated");
    let bytes = fs::read(&staticlib).expect("read libemet.a");
    assert!(
        bytes.starts_with(b"!<arch>\n"),
        "libemet.a must be a valid ar archive"
    );
}

#[test]
fn adr0038_a1_clippy_all_targets_and_wasi_staticlib_clean() {
    let clippy_wasi = run_wasi_cargo(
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
    let clippy_err = String::from_utf8_lossy(&clippy_wasi.stderr);
    assert!(
        clippy_wasi.status.success(),
        "cargo clippy --target wasm32-wasip1 --lib --locked -- -D warnings failed:\n{clippy_err}"
    );
    assert_no_warnings(&clippy_wasi, "wasm32-wasip1 --lib clippy");

    let build_wasi = run_wasi_cargo(
        &["build", "--target", "wasm32-wasip1", "--lib", "--locked"],
        Some("-D warnings"),
    );
    let build_err = String::from_utf8_lossy(&build_wasi.stderr);
    assert!(
        build_wasi.status.success(),
        "cargo build --target wasm32-wasip1 --lib --locked failed:\n{build_err}"
    );
    assert_no_warnings(&build_wasi, "wasm32-wasip1 --lib build");

    let staticlib = target_dir().join("wasm32-wasip1/debug/libemet.a");
    assert!(
        staticlib.is_file(),
        "expected staticlib at {}",
        staticlib.display()
    );
}

#[test]
fn adr0038_a2_all_existing_suites_and_lsp_budget_preserved() {
    let root = repo_root();

    let mut files = BTreeMap::new();
    files.insert(
        "emet.toml".to_owned(),
        "[package]\nname = \"adr0038_compat\"\nversion = \"0.1.0\"\n".to_owned(),
    );
    files.insert(
        "src/main.emet".to_owned(),
        "pub double :: Int -> Int\ndouble x = x + x\n".to_owned(),
    );

    let engine = EmbedEngine::new();
    let loaded = engine
        .load_memory_project(&files)
        .expect("load_memory_project");
    let compiled = loaded
        .compile(&EmbedCompileOptions {
            target: TargetTriple::Wasm32UnknownUnknown,
            emit: EmbedEmitKind::StaticLib,
            ..EmbedCompileOptions::default()
        })
        .expect("LoadedProgram::compile");
    assert!(compiled.wasm.starts_with(b"\0asm\x01\x00\x00\x00"));
    assert!(compiled.abi.exports.iter().any(|e| e.name == "double"));

    let files_cbor = encode_cbor(&JsonValue::Object(
        files
            .into_iter()
            .map(|(k, v)| (k, JsonValue::String(v)))
            .collect(),
    ))
    .expect("encode files cbor");
    let req_cbor = encode_cbor(&JsonValue::Object(vec![
        (
            "target".into(),
            JsonValue::String("wasm32-unknown-unknown".into()),
        ),
        ("emit".into(), JsonValue::String("staticlib".into())),
        ("optimize".into(), JsonValue::Bool(true)),
    ]))
    .expect("encode req cbor");

    unsafe {
        let eng = emet_engine_new();
        assert!(!eng.is_null());
        let mut prog = std::ptr::null_mut();
        let mut diag = EmetBytes::empty();
        assert_eq!(
            emet_load_memory_project(
                eng,
                files_cbor.as_ptr(),
                files_cbor.len(),
                &mut prog,
                &mut diag,
            ),
            0
        );
        emet_buffer_free(diag);

        let mut out_art = EmetBytes::empty();
        let mut out_resp = EmetBytes::empty();
        assert_eq!(
            emet_compile_cbor(
                prog,
                req_cbor.as_ptr(),
                req_cbor.len(),
                &mut out_art,
                &mut out_resp,
            ),
            0
        );
        assert!(out_art.len >= 8);
        let resp = parse_cbor(std::slice::from_raw_parts(out_resp.ptr, out_resp.len))
            .expect("parse emet_compile_cbor response");
        assert_eq!(resp.get("ok").and_then(JsonValue::as_bool), Some(true));

        emet_buffer_free(out_art);
        emet_buffer_free(out_resp);
        emet_program_free(prog);
        emet_engine_free(eng);
    }

    let budgets = fs::read_to_string(root.join("docs/budgets.md")).expect("read docs/budgets.md");
    assert!(
        budgets.contains("`16`") && budgets.contains("LSP didChange"),
        "docs/budgets.md must preserve 16 ms LSP budget"
    );
    assert!(
        budgets.contains("`300`") && budgets.contains("プルリクエスト CI 所要時間"),
        "docs/budgets.md must preserve 300 s PR CI budget"
    );
    assert!(root.join("scripts/ci/validate-budgets.sh").is_file());
    assert!(root.join("scripts/bench/lsp-budget.sh").is_file());
}

#[test]
fn adr0038_a3_docs_specs_readme_and_adr0027_superseded_synced() {
    let root = repo_root();
    let adr0038 =
        fs::read_to_string(root.join("docs/adr/0038-mimoid-head-sync-and-compile-options.md"))
            .expect("read ADR 0038");
    let adr0027 =
        fs::read_to_string(root.join("docs/adr/0027-mimoid-poc-sync-and-mcor-v2-extensions.md"))
            .expect("read ADR 0027");
    let specs = fs::read_to_string(root.join("docs/specifications.md")).expect("read specs");
    let readme = fs::read_to_string(root.join("README.md")).expect("read README.md");
    let readme_ja = fs::read_to_string(root.join("README.ja.md")).expect("read README.ja.md");

    assert!(
        adr0038.contains("\nStatus: superseded [")
            && adr0038.contains("docs/adr/0061-sync-mimoid-head.md"),
        "ADR 0038 must point to ADR 0061 for the superseded mimoid revision"
    );
    assert!(
        adr0027.contains("\nStatus: superseded [")
            && adr0027.contains("0038-mimoid-head-sync-and-compile-options.md"),
        "ADR 0027 must be superseded by ADR 0038"
    );
    assert!(
        specs.lines().any(|line| {
            line.contains("0038-mimoid-head-sync-and-compile-options.md)（`superseded`")
                && line.contains("0061-sync-mimoid-head.md")
        }),
        "docs/specifications.md must list the partial supersession of ADR 0038 by ADR 0061"
    );
    assert!(
        specs.contains("0027-mimoid-poc-sync-and-mcor-v2-extensions.md)（`superseded`"),
        "docs/specifications.md must list ADR 0027 as superseded"
    );
    assert!(
        specs.contains("0038-mimoid-head-sync-and-compile-options.md")
            && specs.contains("CompileOptions::default()")
            && specs.contains("AbiManifest.ctors"),
        "docs/specifications.md must document mimoid HEAD sync, CompileOptions::default(), and AbiManifest.ctors pruning"
    );
    assert!(
        readme.contains("reachable constructors") && readme.contains("mimoid"),
        "README.md must mention reachable constructors in AbiManifest"
    );
    assert!(
        readme_ja.contains("到達可能") && readme_ja.contains("mimoid"),
        "README.ja.md must mention reachable constructors in AbiManifest"
    );
}
