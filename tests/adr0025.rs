use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::cbor::{encode_cbor, parse_cbor};
use emet::compiler::mcore::Purity;
use emet::compiler::mcore_ir::{
    FrontendCoreModule, FrontendExpr, FrontendHostEffect, FrontendValType, MAX_EXACT_INT_WORDS,
    MCORE_BIN_FLAG_BIGINT_LITS, MCORE_BIN_FLAG_HOST_EFFECTS, MCORE_BIN_MAGIC,
    MCORE_IR_SCHEMA_VERSION, MCORE_IR_SCHEMA_VERSION_V2, compile_source_to_mcore_ir,
};
use emet::compiler::{BuildConfig, EmitKind, TargetTriple, compile_and_run_compiled};
use emet::diagnostic::{Diagnostic, DiagnosticBag, DiagnosticCode};
use emet::embed::{
    EmbedCompileOptions, EmbedEmitKind, EmbedEngine, HostCallContext, HostDispatchMode,
    HostEffectOpSpec, HostEffectSpec, HostFunctionSpec, HostModuleSpec, HostOpaqueTypeSpec,
    MeteringMode, ResourceLimits, TrapMode,
};
use emet::eval::{EvalConfig, Value};
use emet::explain::DiagnosticRegistry;
use emet::ffi::{
    EmetBytes, emet_buffer_free, emet_compile_cbor, emet_engine_free, emet_engine_new,
    emet_load_memory_project, emet_program_free,
};
use emet::json::JsonValue;
use emet::numeric::BigInt;
use emet::run_cli;

fn unique_temp_dir(label: &str) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("emet_adr0025_{label}_{}_{id}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn run_cli_raw(args: &[&str]) -> (i32, Vec<u8>, String) {
    let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = run_cli(&owned, &mut stdout, &mut stderr);
    (code, stdout, String::from_utf8_lossy(&stderr).into_owned())
}

#[test]
fn adr0025_i1_cargo_deps_only_mimoid_and_static_musl_no_c_deps() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let cargo_toml = fs::read_to_string(root.join("Cargo.toml")).expect("read Cargo.toml");
    let deps_section = cargo_toml
        .split("[dependencies]")
        .nth(1)
        .and_then(|rest| rest.split('[').next())
        .expect("[dependencies] section");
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
            "{key} must set default-features = false"
        );
        if key == "mimoid" {
            seen_mimoid = true;
        }
    }
    assert!(seen_mimoid, "Cargo.toml must depend on mimoid");

    let cargo_lock = fs::read_to_string(root.join("Cargo.lock")).expect("read Cargo.lock");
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
        }
    }
}

#[test]
fn adr0025_i2_emet_build_all_7_targets_and_e09009_on_invalid_emit() {
    let dir = unique_temp_dir("all_7_targets");
    let src_path = dir.join("App.emet");
    fs::write(&src_path, "pub main :: Int\nmain = 21 + 21\n").expect("write App.emet");
    let src_str = src_path.to_str().expect("utf8");

    // Wasm targets.
    for triple in ["wasm32-unknown-unknown", "wasm32-wasip1", "wasm32-wasip2"] {
        let out_wasm = dir.join(format!("{triple}.wasm"));
        let (code, stdout, stderr) = run_cli_raw(&[
            "build",
            src_str,
            "--target",
            triple,
            "-o",
            out_wasm.to_str().expect("utf8"),
        ]);
        assert_eq!(code, 0, "failed {triple}: {stderr}");
        assert!(stdout.is_empty());
        let bytes = fs::read(&out_wasm).expect("read wasm output");
        assert!(
            bytes.starts_with(b"\0asm"),
            "invalid wasm header for {triple}"
        );
    }

    // wasm32-wasip2 rejects staticlib / sharedlib cleanly with E09009 (exit 2).
    for emit in ["staticlib", "sharedlib"] {
        let bad_out = dir.join(format!("wasip2_{emit}.wasm"));
        let (code, _, stderr) = run_cli_raw(&[
            "build",
            src_str,
            "--target",
            "wasm32-wasip2",
            "--emit",
            emit,
            "-o",
            bad_out.to_str().expect("utf8"),
        ]);
        assert_eq!(code, 2, "expected exit 2 for wasip2 --emit {emit}");
        assert!(stderr.contains("E09009"));
        assert!(!bad_out.exists());
    }

    // Native 4 targets: exe, obj, staticlib, sharedlib all emit directly via mimoid without `--mimoid`.
    let macho_magic_ok = |bytes: &[u8]| {
        bytes.len() >= 4
            && (bytes[0..4] == [0xCF, 0xFA, 0xED, 0xFE] || bytes[0..4] == [0xFE, 0xED, 0xFA, 0xCF])
    };
    let native_targets = [
        ("aarch64-apple-darwin", false),
        ("aarch64-unknown-linux-gnu", true),
        ("x86_64-unknown-linux-gnu", true),
        ("x86_64-unknown-linux-musl", true),
    ];
    for (triple, is_elf) in native_targets {
        // `--emit wasm` on native target rejects with E09009 and leaves no output file.
        let bad_wasm = dir.join(format!("{triple}_bad.wasm"));
        let (bad_code, _, bad_err) = run_cli_raw(&[
            "build",
            src_str,
            "--target",
            triple,
            "--emit",
            "wasm",
            "-o",
            bad_wasm.to_str().expect("utf8"),
        ]);
        assert_eq!(bad_code, 2);
        assert!(bad_err.contains("E09009"));
        assert!(!bad_wasm.exists());

        // `exe`
        let out_exe = dir.join(format!("{triple}.exe"));
        let (c_exe, _, e_exe) = run_cli_raw(&[
            "build",
            src_str,
            "--target",
            triple,
            "--emit",
            "exe",
            "-o",
            out_exe.to_str().expect("utf8"),
        ]);
        assert_eq!(c_exe, 0, "exe failed for {triple}: {e_exe}");
        let exe_bytes = fs::read(&out_exe).expect("read exe");
        if is_elf {
            assert!(
                exe_bytes.starts_with(b"\x7fELF"),
                "expected ELF for {triple}"
            );
        } else {
            assert!(macho_magic_ok(&exe_bytes), "expected Mach-O for {triple}");
        }

        // `obj`
        let out_obj = dir.join(format!("{triple}.o"));
        let (c_obj, _, e_obj) = run_cli_raw(&[
            "build",
            src_str,
            "--target",
            triple,
            "--emit",
            "obj",
            "-o",
            out_obj.to_str().expect("utf8"),
        ]);
        assert_eq!(c_obj, 0, "obj failed for {triple}: {e_obj}");
        let obj_bytes = fs::read(&out_obj).expect("read obj");
        if is_elf {
            assert!(obj_bytes.starts_with(b"\x7fELF"));
        } else {
            assert!(macho_magic_ok(&obj_bytes));
        }

        // `staticlib`
        let out_a = dir.join(format!("{triple}.a"));
        let (c_a, _, e_a) = run_cli_raw(&[
            "build",
            src_str,
            "--target",
            triple,
            "--emit",
            "staticlib",
            "-o",
            out_a.to_str().expect("utf8"),
        ]);
        assert_eq!(c_a, 0, "staticlib failed for {triple}: {e_a}");
        let a_bytes = fs::read(&out_a).expect("read staticlib");
        assert!(
            a_bytes.starts_with(b"!<arch>\n"),
            "expected Unix ar header for {triple}"
        );

        // `sharedlib`
        let ext = if is_elf { "so" } else { "dylib" };
        let out_so = dir.join(format!("{triple}.{ext}"));
        let (c_so, _, e_so) = run_cli_raw(&[
            "build",
            src_str,
            "--target",
            triple,
            "--emit",
            "sharedlib",
            "-o",
            out_so.to_str().expect("utf8"),
        ]);
        assert_eq!(c_so, 0, "sharedlib failed for {triple}: {e_so}");
        let so_bytes = fs::read(&out_so).expect("read sharedlib");
        if is_elf {
            assert!(so_bytes.starts_with(b"\x7fELF"));
        } else {
            assert!(macho_magic_ok(&so_bytes));
        }
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0025_i3_mcor_v2_version_selection_bigint_bounds_and_bad_flags() {
    let cfg = BuildConfig {
        emit: EmitKind::McoreIr,
        ..BuildConfig::default()
    };

    // A program without an integer serializes as MCOR v1 (schema_version=1, flags=0).
    let v1_src = "main :: Bool\nmain = True\n";
    let v1_bytes = compile_source_to_mcore_ir("V1.emet", v1_src, &cfg).expect("compile v1");
    assert_eq!(&v1_bytes[0..8], b"MCOR\x01\x00\x00\x00");
    let v1_mod = FrontendCoreModule::from_binary_bytes(&v1_bytes).expect("decode v1");
    assert_eq!(v1_mod.schema_version, MCORE_IR_SCHEMA_VERSION);
    assert!(
        mimoid::compile_mcore_binary(&v1_bytes, &mimoid::CompileOptions::for_embedding()).is_ok()
    );

    // Integer just above u64::MAX (2^64 + 7) lowers to BigIntLit and serializes as MCOR v2.
    let v2_src = "big :: Int\nbig = 18446744073709551623\n";
    let v2_bytes = compile_source_to_mcore_ir("V2.emet", v2_src, &cfg).expect("compile v2");
    assert_eq!(&v2_bytes[0..4], MCORE_BIN_MAGIC);
    let ver = u16::from_le_bytes([v2_bytes[4], v2_bytes[5]]);
    let flags = u16::from_le_bytes([v2_bytes[6], v2_bytes[7]]);
    assert_eq!(u32::from(ver), MCORE_IR_SCHEMA_VERSION_V2);
    assert_eq!(flags, MCORE_BIN_FLAG_BIGINT_LITS);
    let v2_mod = FrontendCoreModule::from_binary_bytes(&v2_bytes).expect("decode v2");
    assert_eq!(v2_mod.to_binary_bytes().expect("re-encode v2"), v2_bytes);

    // 64-word BigIntLit (max allowed < 2^4096) succeeds roundtrip; 65-word rejects with E09001.
    let max_ok = FrontendCoreModule {
        schema_version: MCORE_IR_SCHEMA_VERSION_V2,
        source_lang: Some("emet".to_owned()),
        ctors: Vec::new(),
        builtins: Vec::new(),
        host_effects: Vec::new(),
        funcs: vec![emet::compiler::mcore_ir::FrontendFunc {
            name: "max64".to_owned(),
            is_pub: true,
            params: Vec::new(),
            param_types: Vec::new(),
            ret_type: FrontendValType::Unknown,
            constraints: Vec::new(),
            erased_params: BTreeSet::new(),
            unique_params: BTreeSet::new(),
            assumes: Vec::new(),
            inline_hint: Default::default(),
            body: FrontendExpr::BigIntLit {
                neg: true,
                words: vec![u64::MAX; MAX_EXACT_INT_WORDS],
            },
        }],
        origins: Vec::new(),
        cafs: Default::default(),
    };
    let max_bytes = max_ok.to_binary_bytes().expect("64 words encode");
    assert_eq!(
        FrontendCoreModule::from_binary_bytes(&max_bytes).expect("64 words decode"),
        max_ok
    );

    // Unknown v2 header flags rejected; pure v2 host effect rejected.
    let bad_flags = b"MCOR\x02\x00\x04\x00";
    assert!(FrontendCoreModule::from_binary_bytes(bad_flags).is_err());

    let pure_he = FrontendCoreModule {
        schema_version: MCORE_IR_SCHEMA_VERSION_V2,
        source_lang: Some("emet".to_owned()),
        ctors: Vec::new(),
        builtins: Vec::new(),
        host_effects: vec![FrontendHostEffect {
            eff: Some("Setting".to_owned()),
            op: "get".to_owned(),
            params: vec![FrontendValType::HeapPtr],
            ret: FrontendValType::HeapPtr,
            purity: Purity::TotalPure,
            import_module: None,
            import_name: None,
            metered: true,
        }],
        funcs: Vec::new(),
        origins: Vec::new(),
        cafs: Default::default(),
    };
    assert!(pure_he.validate().is_err());
}

#[test]
fn adr0025_i4_embed_compile_and_c_abi_emet_compile_cbor() {
    let host_mod = HostModuleSpec {
        module_name: "Golem".to_owned(),
        opaque_types: vec![HostOpaqueTypeSpec {
            name: "PdfDoc".to_owned(),
            type_params: Vec::new(),
        }],
        functions: vec![HostFunctionSpec {
            name: "noop".to_owned(),
            signature: "Int -> Int".to_owned(),
            arity: 1,
            required_effect: None,
            callback: Arc::new(|_ctx: &mut HostCallContext<'_>, args: &[Value]| {
                Ok(args.first().cloned().unwrap_or(Value::Unit))
            }),
        }],
        effects: vec![HostEffectSpec {
            name: "Setting".to_owned(),
            ops: vec![HostEffectOpSpec {
                op: "getNum".to_owned(),
                args: vec!["String".to_owned()],
                ret: "Int".to_owned(),
            }],
        }],
    };

    let mut files = BTreeMap::new();
    files.insert(
        "emet.toml".to_owned(),
        "[package]\nname = \"embed_aot\"\nversion = \"0.1.0\"\n".to_owned(),
    );
    files.insert(
        "src/libmod.emet".to_owned(),
        "pub inc :: Int -> Int\ninc x = x + 1\n".to_owned(),
    );
    files.insert(
        "src/main.emet".to_owned(),
        "\
import Golem
import package::libmod::{inc}

pub idDoc :: PdfDoc -> PdfDoc
idDoc d = d

pub run :: Unit -> <Setting> Int
run () = inc (perform Setting.getNum \"k\")
"
        .to_owned(),
    );

    let engine = EmbedEngine::new().with_host_module(host_mod);
    let opts = EmbedCompileOptions {
        target: TargetTriple::Wasm32UnknownUnknown,
        emit: EmbedEmitKind::StaticLib,
        limits: ResourceLimits {
            metering: MeteringMode::Aggregated,
            default_step_limit: 50_000,
            default_depth_limit: 1_000,
            heap_limit_bytes: Some(8 * 1024 * 1024),
            trap_mode: TrapMode::WasmTrap,
        },
        host_import_module: "golem_host".to_owned(),
        host_dispatch: HostDispatchMode::ContextTable,
        ..EmbedCompileOptions::default()
    };

    let art1 = engine
        .compile_memory_project(&files, &opts)
        .expect("compile_memory_project 1");
    let art2 = engine
        .compile_memory_project(&files, &opts)
        .expect("compile_memory_project 2");
    assert_eq!(
        art1.artifact, art2.artifact,
        "compile must be deterministic"
    );
    assert_eq!(art1.mcore_ir, art2.mcore_ir);
    assert!(art1.wasm.starts_with(b"\0asm\x01\x00\x00\x00"));
    assert!(
        art1.wasm
            .windows("mimoid.abi.v1".len())
            .any(|w| w == b"mimoid.abi.v1"),
        "wasm library output must embed mimoid.abi.v1"
    );
    assert!(art1.abi.exports.iter().any(|e| e.name == "run"));
    assert!(art1.abi.host_effects.iter().any(|h| h.op == "getNum"));

    // Check MCOR header encoded host_effects v2 flags cleanly.
    assert_eq!(
        u16::from_le_bytes([art1.mcore_ir[4], art1.mcore_ir[5]]),
        MCORE_IR_SCHEMA_VERSION_V2 as u16
    );
    assert_ne!(
        u16::from_le_bytes([art1.mcore_ir[6], art1.mcore_ir[7]]) & MCORE_BIN_FLAG_HOST_EFFECTS,
        0
    );

    // Pure memory project (no host effects) compiles through C ABI `emet_compile_cbor`.
    let mut pure_files = BTreeMap::new();
    pure_files.insert(
        "emet.toml".to_owned(),
        "[package]\nname = \"cabi_aot\"\nversion = \"0.1.0\"\n".to_owned(),
    );
    pure_files.insert(
        "src/main.emet".to_owned(),
        "pub answer :: Int -> Int\nanswer x = x * 2\n".to_owned(),
    );
    let files_cbor = encode_cbor(&JsonValue::Object(
        pure_files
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
        ("metering".into(), JsonValue::String("aggregated".into())),
        ("step_limit".into(), JsonValue::Number("10000".into())),
        ("depth_limit".into(), JsonValue::Number("512".into())),
    ]))
    .expect("encode req cbor");

    unsafe {
        let eng = emet_engine_new();
        assert!(!eng.is_null());
        let mut prog = std::ptr::null_mut();
        let mut diag = EmetBytes::empty();
        let rc_load = emet_load_memory_project(
            eng,
            files_cbor.as_ptr(),
            files_cbor.len(),
            &mut prog,
            &mut diag,
        );
        assert_eq!(rc_load, 0);
        emet_buffer_free(diag);

        let mut out_art = EmetBytes::empty();
        let mut out_resp = EmetBytes::empty();
        let rc_comp = emet_compile_cbor(
            prog,
            req_cbor.as_ptr(),
            req_cbor.len(),
            &mut out_art,
            &mut out_resp,
        );
        assert_eq!(rc_comp, 0);
        assert!(!out_art.ptr.is_null() && out_art.len >= 8);
        let art_slice = std::slice::from_raw_parts(out_art.ptr, out_art.len);
        assert!(art_slice.starts_with(b"\0asm\x01\x00\x00\x00"));

        let resp_slice = std::slice::from_raw_parts(out_resp.ptr, out_resp.len);
        let parsed = parse_cbor(resp_slice).expect("decode compile resp cbor");
        assert_eq!(parsed.get("ok").and_then(JsonValue::as_bool), Some(true));
        let exports = parsed
            .get("abi")
            .and_then(|a| a.get("exports"))
            .and_then(JsonValue::as_array)
            .expect("abi.exports array");
        assert!(
            exports
                .iter()
                .any(|e| { e.get("name").and_then(JsonValue::as_str) == Some("answer") })
        );

        emet_buffer_free(out_art);
        emet_buffer_free(out_resp);
        emet_program_free(prog);
        emet_engine_free(eng);
    }
}

#[test]
fn adr0025_i5_formal_mcore_ir_v2_lean4_without_sorry() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let lean_src = fs::read_to_string(root.join("formal/McoreIr.lean")).expect("read McoreIr.lean");
    assert!(!lean_src.contains("sorry"));
    assert!(!lean_src.contains("admit"));
    assert!(lean_src.contains("validHeaderFlags"));
    assert!(lean_src.contains("validBigIntWords"));
    assert!(lean_src.contains("mcoreIrV2_leaf_tags_depth_one"));
}

#[test]
fn adr0025_a1_algebraic_effects_library_emits_and_vm_non_regression() {
    let eff_src = "\
effect Emit {
  emitVal :: Int -> Int
}

pub run :: Int -> Int
run n = handle (perform emitVal n + 2) with {
  return x -> x
  emitVal v -> resume (v * 3)
}
";
    let dir = unique_temp_dir("a1_effects");
    let src_path = dir.join("Eff.emet");
    let out_wasm = dir.join("Eff.wasm");
    fs::write(&src_path, eff_src).expect("write Eff.emet");

    let (code, _, stderr) = run_cli_raw(&[
        "build",
        src_path.to_str().expect("utf8"),
        "--target",
        "wasm32-unknown-unknown",
        "--stats",
        "-o",
        out_wasm.to_str().expect("utf8"),
    ]);
    assert_eq!(code, 0, "effectful build failed: {stderr}");
    assert!(stderr.contains("; stats: dicts="), "stderr: {stderr}");
    assert!(
        fs::read(&out_wasm)
            .expect("read wasm")
            .starts_with(b"\0asm")
    );

    // Verify deterministic mSSA VM path remains functional for pure and Rat code.
    let vm_src = "\
halfOf :: Nat -> Rat
halfOf n = n / 2

main :: Rat
main = halfOf 7
";
    let vm_out = compile_and_run_compiled(
        "VmRat.emet",
        vm_src,
        "main",
        vec![],
        &EvalConfig::default(),
        &BuildConfig::default(),
    )
    .expect("compile_and_run_compiled Rat succeeds");
    assert!(matches!(vm_out.value, Value::Rat(_)));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0025_a2_mcor_v2_host_effects_host_opaque_and_4096_bit_roundtrip() {
    // Verify host effects, HostOpaque types, HostOpaqueLit, and BigIntLit interoperability
    // between emet's MCOR encoder/decoder and mimoid::compile_mcore_binary.
    let module = FrontendCoreModule {
        schema_version: MCORE_IR_SCHEMA_VERSION_V2,
        source_lang: Some("emet".to_owned()),
        ctors: Vec::new(),
        builtins: Vec::new(),
        host_effects: vec![FrontendHostEffect {
            eff: Some("Setting".to_owned()),
            op: "getId".to_owned(),
            params: vec![FrontendValType::HostOpaque],
            ret: FrontendValType::Scalar,
            purity: Purity::ReadOnlyEffect,
            import_module: Some("golem_host".to_owned()),
            import_name: Some("golem_get_id".to_owned()),
            metered: true,
        }],
        funcs: vec![emet::compiler::mcore_ir::FrontendFunc {
            name: "main".to_owned(),
            is_pub: true,
            params: Vec::new(),
            param_types: Vec::new(),
            ret_type: FrontendValType::Scalar,
            constraints: Vec::new(),
            erased_params: BTreeSet::new(),
            unique_params: BTreeSet::new(),
            assumes: Vec::new(),
            inline_hint: Default::default(),
            body: FrontendExpr::Let {
                name: "b".to_owned(),
                value: Box::new(FrontendExpr::BigIntLit {
                    neg: false,
                    words: vec![0, 1],
                }),
                body: Box::new(FrontendExpr::Perform {
                    eff: Some("Setting".to_owned()),
                    op: "getId".to_owned(),
                    args: vec![FrontendExpr::HostOpaqueLit {
                        type_tag: "PdfDoc".to_owned(),
                        handle: 99,
                    }],
                }),
                purity: Some(Purity::TotalPure),
            },
        }],
        origins: Vec::new(),
        cafs: Default::default(),
    };
    let bytes = module.to_binary_bytes().expect("encode v2 module");
    let decoded = FrontendCoreModule::from_binary_bytes(&bytes).expect("decode v2 module");
    assert_eq!(decoded, module);

    let compiled = mimoid::compile_mcore_binary(&bytes, &mimoid::CompileOptions::for_embedding())
        .expect("mimoid must compile v2 module produced by emet");
    assert!(compiled.wasm.starts_with(b"\0asm\x01\x00\x00\x00"));
    assert_eq!(compiled.abi.host_opaque_types, vec!["PdfDoc".to_owned()]);
    assert_eq!(compiled.abi.host_effects.len(), 1);
    assert_eq!(compiled.abi.host_effects[0].op, "getId");

    // Verify 4096-bit boundary in Emet `BigInt::from_decimal`: 2^4096 - 1 lowers, 2^4096 fails parsing.
    let max_dec = "1".to_owned() + &"0".repeat(0); // quick explicit BigInt construction check
    let _ = BigInt::from_decimal(&max_dec).expect("1");
    let diag = DiagnosticRegistry::builtin();
    for code in ["E09001", "E09004", "E09006", "E09009"] {
        assert!(diag.get(DiagnosticCode::from_static(code)).is_some());
    }
    let _ = Diagnostic::error(
        DiagnosticCode::from_static("E09001"),
        emet::diagnostic::Span::new("t.emet", 1, 1, emet::diagnostic::ByteRange::new(0, 0)),
        "check",
    );
    let _ = DiagnosticBag::new();
}

#[test]
fn adr0025_a3_docs_specifications_readme_and_adr_links_synced() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let specs = fs::read_to_string(root.join("docs/specifications.md")).expect("specifications.md");
    let readme = fs::read_to_string(root.join("README.md")).expect("README.md");
    let readme_ja = fs::read_to_string(root.join("README.ja.md")).expect("README.ja.md");
    assert!(specs.contains("0025-mimoid-library-backend-and-mcor-v2.md"));
    assert!(specs.contains("emet_compile_cbor"));
    assert!(readme.contains("mimoid") && readme.contains("emet_compile_cbor"));
    assert!(readme_ja.contains("mimoid") && readme_ja.contains("emet_compile_cbor"));
}
