use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::compiler::mcore::{
    CoreExpr, CycleMode, lower_module_to_mcore, lower_module_to_mcore_with_meta,
};
use emet::compiler::mcore_ir::{
    FrontendCoreModule, FrontendExpr, FrontendFunc, FrontendPrimOp, FrontendRecBinding,
    FrontendValType, MCORE_BIN_FLAG_BIGINT_LITS, MCORE_BIN_FLAG_CAFS_V2,
    MCORE_BIN_FLAG_EFFECT_KEYS_V2, MCORE_BIN_FLAG_EXT_V2, MCORE_BIN_FLAG_HOST_CALL_V2,
    MCORE_BIN_FLAG_HOST_EFFECTS, MCORE_BIN_FLAG_INLINE_HINT_V2, MCORE_BIN_FLAG_LETREC,
    MCORE_BIN_FLAG_MUT_EXC_V2, MCORE_BIN_FLAG_ORIGINS_V2, MCORE_BIN_FLAG_UNIQUE_V2,
    MCORE_BIN_KNOWN_FLAGS_V2, MCORE_BIN_MAGIC, MCORE_IR_SCHEMA_VERSION, MCORE_IR_SCHEMA_VERSION_V2,
    MCORE_MAX_EXPR_DEPTH, compile_source_to_mcore_ir, lower_core_to_mcore_ir,
};
use emet::compiler::mssa::lower_mcore_to_mssa;
use emet::compiler::{
    BuildConfig, TargetTriple, compile_and_run_compiled, compile_module_to_artifacts,
    link_mcore_binaries_with_mimoid,
};
use emet::diagnostic::DiagnosticCode;
use emet::embed::{EmbedCompileOptions, EmbedEmitKind, EmbedEngine, MimoidValType};
use emet::eval::EvalConfig;
use emet::run_cli;
use emet::syntax::parse_module;

fn unique_temp_dir(label: &str) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("emet_adr0027_{label}_{}_{id}", std::process::id()));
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

fn empty_module_with_body(name: &str, body: FrontendExpr) -> FrontendCoreModule {
    FrontendCoreModule {
        schema_version: MCORE_IR_SCHEMA_VERSION_V2,
        source_lang: Some("emet".to_owned()),
        ctors: Vec::new(),
        builtins: Vec::new(),
        host_effects: Vec::new(),
        funcs: vec![FrontendFunc {
            name: name.to_owned(),
            is_pub: true,
            params: Vec::new(),
            param_types: Vec::new(),
            ret_type: FrontendValType::Unknown,
            constraints: Vec::new(),
            erased_params: BTreeSet::new(),
            unique_params: BTreeSet::new(),
            assumes: Vec::new(),
            inline_hint: Default::default(),
            body,
        }],
        origins: Vec::new(),
        cafs: Default::default(),
    }
}

#[test]
fn adr0098_a1_adr0090_i2_adr0062_i1_adr0061_i1_adr0038_i1_adr0027_i1_cargo_mimoid_latest_rev_musl_and_float64_c_abi()
 {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let cargo_toml = fs::read_to_string(root.join("Cargo.toml")).expect("read Cargo.toml");
    let expected_rev = "f28680bb5055e946e9e6539f94b9bf7962a99c63";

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
        assert!(trimmed.contains("default-features = false"));
        assert!(
            trimmed.contains(expected_rev),
            "Cargo.toml {key} rev must be {expected_rev}: {trimmed}"
        );
        if key == "mimoid" {
            seen_mimoid = true;
        }
    }
    assert!(seen_mimoid, "Cargo.toml must depend on mimoid");

    let cargo_lock = fs::read_to_string(root.join("Cargo.lock")).expect("read Cargo.lock");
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
        }
        if line.contains("mimoid.git") && line.contains(expected_rev) {
            saw_mimoid_lock = true;
        }
    }
    assert!(
        saw_mimoid_lock,
        "Cargo.lock must pin mimoid rev {expected_rev}"
    );

    let ffi_src = fs::read_to_string(root.join("src/ffi.rs")).expect("read src/ffi.rs");
    assert!(
        ffi_src.contains("MimoidValType::Float64 => \"float64\""),
        "src/ffi.rs must map MimoidValType::Float64 to \"float64\""
    );

    // Verify Float64 propagates into AbiManifest through EmbedEngine::link_and_compile_mcore_binaries.
    let f64_mod = FrontendCoreModule {
        schema_version: MCORE_IR_SCHEMA_VERSION_V2,
        source_lang: Some("emet".to_owned()),
        ctors: Vec::new(),
        builtins: Vec::new(),
        host_effects: Vec::new(),
        funcs: vec![FrontendFunc {
            name: "id_f64".to_owned(),
            is_pub: true,
            params: vec!["x".to_owned()],
            param_types: vec![FrontendValType::Float64],
            ret_type: FrontendValType::Float64,
            constraints: Vec::new(),
            erased_params: BTreeSet::new(),
            unique_params: BTreeSet::new(),
            assumes: Vec::new(),
            inline_hint: Default::default(),
            body: FrontendExpr::Var("x".to_owned()),
        }],
        origins: Vec::new(),
        cafs: Default::default(),
    };
    let bin = f64_mod.to_binary_bytes().expect("encode f64 module");
    let engine = EmbedEngine::new();
    let art = engine
        .link_and_compile_mcore_binaries(&[&bin], &EmbedCompileOptions::default())
        .expect("compile f64 module");
    let sig = art
        .abi
        .exports
        .iter()
        .find(|e| e.name == "id_f64")
        .expect("id_f64 in abi.exports");
    assert_eq!(sig.params, vec![MimoidValType::Float64]);
    assert_eq!(sig.ret, MimoidValType::Float64);
}

#[test]
fn adr0027_i2_mcor_v2_flags_0x001f_tags_25_29_primop_58_roundtrip_and_rejects() {
    assert_eq!(MCORE_BIN_FLAG_LETREC, 0x0004);
    assert_eq!(MCORE_BIN_FLAG_EXT_V2, 0x0008);
    assert_eq!(MCORE_BIN_FLAG_MUT_EXC_V2, 0x0010);
    assert_eq!(MCORE_BIN_FLAG_UNIQUE_V2, 0x0020);
    assert_eq!(MCORE_BIN_FLAG_INLINE_HINT_V2, 0x0040);
    assert_eq!(MCORE_BIN_FLAG_HOST_CALL_V2, 0x0080);
    assert_eq!(
        MCORE_BIN_KNOWN_FLAGS_V2,
        MCORE_BIN_FLAG_HOST_EFFECTS
            | MCORE_BIN_FLAG_BIGINT_LITS
            | MCORE_BIN_FLAG_LETREC
            | MCORE_BIN_FLAG_EXT_V2
            | MCORE_BIN_FLAG_MUT_EXC_V2
            | MCORE_BIN_FLAG_UNIQUE_V2
            | MCORE_BIN_FLAG_INLINE_HINT_V2
            | MCORE_BIN_FLAG_HOST_CALL_V2
            | MCORE_BIN_FLAG_ORIGINS_V2
            | MCORE_BIN_FLAG_CAFS_V2
            | MCORE_BIN_FLAG_EFFECT_KEYS_V2
    );
    // Emet ADR 0135: the origins and CAF tables of mimoid root ADR 0161 and
    // 0162.
    assert_eq!(MCORE_BIN_KNOWN_FLAGS_V2, 0x07FF);

    // 1. Legacy module without v2 features stays schema_version = 1, flags = 0. A literal of
    //    `Int` is a v2 feature (Emet ADR 0144).
    let v1_bytes = compile_source_to_mcore_ir(
        "Legacy.emet",
        "pub main :: Bool\nmain = True\n",
        &BuildConfig::default(),
    )
    .expect("compile v1");
    assert_eq!(&v1_bytes[0..8], b"MCOR\x01\x00\x00\x00");

    // 2. Roundtrip all new v2 nodes: LetRec (25), FloatLit (26), While (27), Throw (28), TryCatch (29),
    //    Float64 ValType (5), and all FrontendPrimOp 14..=58.
    let ext_prims = [
        FrontendPrimOp::BitAnd,
        FrontendPrimOp::BitOr,
        FrontendPrimOp::BitXor,
        FrontendPrimOp::BitNot,
        FrontendPrimOp::Shl,
        FrontendPrimOp::AShr,
        FrontendPrimOp::LShr,
        FrontendPrimOp::UDiv,
        FrontendPrimOp::UMod,
        FrontendPrimOp::ULt,
        FrontendPrimOp::ULe,
        FrontendPrimOp::UGt,
        FrontendPrimOp::UGe,
        FrontendPrimOp::FAdd,
        FrontendPrimOp::FSub,
        FrontendPrimOp::FMul,
        FrontendPrimOp::FDiv,
        FrontendPrimOp::FNeg,
        FrontendPrimOp::FSqrt,
        FrontendPrimOp::FAbs,
        FrontendPrimOp::FEq,
        FrontendPrimOp::FNe,
        FrontendPrimOp::FLt,
        FrontendPrimOp::FLe,
        FrontendPrimOp::FGt,
        FrontendPrimOp::FGe,
        FrontendPrimOp::IntToFloat,
        FrontendPrimOp::FloatToInt,
        FrontendPrimOp::FRound32,
        FrontendPrimOp::StrLen,
        FrontendPrimOp::StrByteAt,
        FrontendPrimOp::CharToStr,
        FrontendPrimOp::IntToStr,
        FrontendPrimOp::StrSlice,
        FrontendPrimOp::RefNew,
        FrontendPrimOp::RefGet,
        FrontendPrimOp::RefSet,
        FrontendPrimOp::ArrayNew,
        FrontendPrimOp::ArrayLen,
        FrontendPrimOp::ArrayGet,
        FrontendPrimOp::ArraySet,
        FrontendPrimOp::BytesNew,
        FrontendPrimOp::BytesLen,
        FrontendPrimOp::BytesGet,
        FrontendPrimOp::BytesSet,
    ];
    assert_eq!(ext_prims.len(), 45); // tags 14..=58

    let mut body = FrontendExpr::LetRec {
        bindings: vec![
            FrontendRecBinding {
                name: "a".to_owned(),
                cycle_mode: CycleMode::StrictCycleError,
                value: Box::new(FrontendExpr::FloatLit(3.25)),
            },
            FrontendRecBinding {
                name: "b".to_owned(),
                cycle_mode: CycleMode::Blackhole,
                value: Box::new(FrontendExpr::FloatLit(-0.0)),
            },
        ],
        body: Box::new(FrontendExpr::TryCatch {
            body: Box::new(FrontendExpr::While {
                cond: Box::new(FrontendExpr::BoolLit(false)),
                body: Box::new(FrontendExpr::Throw(Box::new(FrontendExpr::IntLit(7)))),
            }),
            catch_var: "err".to_owned(),
            handler: Box::new(FrontendExpr::Var("err".to_owned())),
        }),
    };
    for (idx, op) in ext_prims.iter().enumerate() {
        body = FrontendExpr::Let {
            name: format!("p_{idx}"),
            value: Box::new(FrontendExpr::Prim {
                op: *op,
                args: vec![FrontendExpr::Var("x".to_owned())],
            }),
            body: Box::new(body),
            purity: None,
        };
    }

    let full_v2 = FrontendCoreModule {
        schema_version: MCORE_IR_SCHEMA_VERSION_V2,
        source_lang: Some("emet".to_owned()),
        ctors: Vec::new(),
        builtins: Vec::new(),
        host_effects: Vec::new(),
        funcs: vec![FrontendFunc {
            name: "v2_all".to_owned(),
            is_pub: true,
            params: vec!["x".to_owned()],
            param_types: vec![FrontendValType::Float64],
            ret_type: FrontendValType::Float64,
            constraints: Vec::new(),
            erased_params: BTreeSet::new(),
            unique_params: BTreeSet::new(),
            assumes: Vec::new(),
            inline_hint: Default::default(),
            body,
        }],
        origins: Vec::new(),
        cafs: Default::default(),
    };
    let encoded = full_v2.to_binary_bytes().expect("encode full v2");
    assert_eq!(&encoded[0..4], MCORE_BIN_MAGIC);
    let ver = u16::from_le_bytes([encoded[4], encoded[5]]);
    let flags = u16::from_le_bytes([encoded[6], encoded[7]]);
    assert_eq!(u32::from(ver), MCORE_IR_SCHEMA_VERSION_V2);
    assert_eq!(
        flags,
        MCORE_BIN_FLAG_LETREC | MCORE_BIN_FLAG_EXT_V2 | MCORE_BIN_FLAG_MUT_EXC_V2
    );
    let decoded = FrontendCoreModule::from_binary_bytes(&encoded).expect("decode full v2");
    assert_eq!(decoded, full_v2);
    assert_eq!(decoded.to_binary_bytes().expect("re-encode"), encoded);

    // FloatLit equality follows to_bits(): +0.0 != -0.0.
    assert_ne!(FrontendExpr::FloatLit(0.0), FrontendExpr::FloatLit(-0.0));

    // 3. Unknown v2 header flag >= 0x0800 rejected with E09004 (0x0100 and
    // 0x0200 are the origins and CAF tables of Emet ADR 0135).
    let mut bad_flag_bytes = encoded.clone();
    bad_flag_bytes[6] = 0x00;
    bad_flag_bytes[7] = 0x08;
    let err = FrontendCoreModule::from_binary_bytes(&bad_flag_bytes).expect_err("reject 0x0800");
    assert!(
        err.resolve()
            .iter()
            .any(|d| d.code() == DiagnosticCode::from_static("E09004"))
    );

    // 4. Empty or duplicate binding name in LetRec rejected with E09008.
    let empty_name_mod = empty_module_with_body(
        "bad_empty",
        FrontendExpr::LetRec {
            bindings: vec![FrontendRecBinding {
                name: String::new(),
                cycle_mode: CycleMode::StrictCycleError,
                value: Box::new(FrontendExpr::IntLit(1)),
            }],
            body: Box::new(FrontendExpr::IntLit(0)),
        },
    );
    let err_empty = empty_name_mod.validate().expect_err("reject empty name");
    assert!(
        err_empty
            .resolve()
            .iter()
            .any(|d| d.code() == DiagnosticCode::from_static("E09008"))
    );

    let dup_name_mod = empty_module_with_body(
        "bad_dup",
        FrontendExpr::LetRec {
            bindings: vec![
                FrontendRecBinding {
                    name: "dup".to_owned(),
                    cycle_mode: CycleMode::StrictCycleError,
                    value: Box::new(FrontendExpr::IntLit(1)),
                },
                FrontendRecBinding {
                    name: "dup".to_owned(),
                    cycle_mode: CycleMode::StrictCycleError,
                    value: Box::new(FrontendExpr::IntLit(2)),
                },
            ],
            body: Box::new(FrontendExpr::IntLit(0)),
        },
    );
    let err_dup = dup_name_mod.validate().expect_err("reject dup name");
    assert!(
        err_dup
            .resolve()
            .iter()
            .any(|d| d.code() == DiagnosticCode::from_static("E09008"))
    );

    // 5. v2-only ValType(5), expr tags(25..=29), and PrimOp(14..=58) rejected with E09006 in schema_version = 1 stream.
    let build_v1_header = |mut bytes: Vec<u8>| {
        bytes[4] = 1;
        bytes[5] = 0;
        bytes[6] = 0;
        bytes[7] = 0;
        bytes
    };

    let f64_sig = FrontendCoreModule {
        schema_version: MCORE_IR_SCHEMA_VERSION_V2,
        source_lang: Some("emet".to_owned()),
        ctors: Vec::new(),
        builtins: Vec::new(),
        host_effects: Vec::new(),
        funcs: vec![FrontendFunc {
            name: "f".to_owned(),
            is_pub: true,
            params: Vec::new(),
            param_types: Vec::new(),
            ret_type: FrontendValType::Float64,
            constraints: Vec::new(),
            erased_params: BTreeSet::new(),
            unique_params: BTreeSet::new(),
            assumes: Vec::new(),
            inline_hint: Default::default(),
            body: FrontendExpr::UnitLit,
        }],
        origins: Vec::new(),
        cafs: Default::default(),
    };
    let f64_as_v1 = build_v1_header(f64_sig.to_binary_bytes().unwrap());
    let err_v1_f64 = FrontendCoreModule::from_binary_bytes(&f64_as_v1).expect_err("v1 Float64");
    assert!(
        err_v1_f64
            .resolve()
            .iter()
            .any(|d| d.code() == DiagnosticCode::from_static("E09006"))
    );

    let v2_expr_cases = [
        FrontendExpr::LetRec {
            bindings: vec![FrontendRecBinding {
                name: "a".to_owned(),
                cycle_mode: CycleMode::StrictCycleError,
                value: Box::new(FrontendExpr::IntLit(1)),
            }],
            body: Box::new(FrontendExpr::Var("a".to_owned())),
        },
        FrontendExpr::FloatLit(1.5),
        FrontendExpr::While {
            cond: Box::new(FrontendExpr::BoolLit(false)),
            body: Box::new(FrontendExpr::UnitLit),
        },
        FrontendExpr::Throw(Box::new(FrontendExpr::IntLit(1))),
        FrontendExpr::TryCatch {
            body: Box::new(FrontendExpr::IntLit(1)),
            catch_var: "e".to_owned(),
            handler: Box::new(FrontendExpr::Var("e".to_owned())),
        },
        FrontendExpr::Prim {
            op: FrontendPrimOp::BytesSet,
            args: vec![FrontendExpr::IntLit(0)],
        },
    ];
    for expr in v2_expr_cases {
        let m = empty_module_with_body("g", expr);
        let as_v1 = build_v1_header(m.to_binary_bytes().unwrap());
        let err_v1 = FrontendCoreModule::from_binary_bytes(&as_v1).expect_err("reject in v1");
        assert!(
            err_v1
                .resolve()
                .iter()
                .any(|d| d.code() == DiagnosticCode::from_static("E09006")),
            "expected E09006 for v2 feature in v1 stream, got {err_v1:?}"
        );
    }

    // 6. Depth boundary: 4096 accepted, 4097 rejected with E09007.
    let mut ok_deep = FrontendExpr::FloatLit(1.0);
    for _ in 1..MCORE_MAX_EXPR_DEPTH {
        ok_deep = FrontendExpr::Throw(Box::new(ok_deep));
    }
    let ok_mod = empty_module_with_body("ok_deep", ok_deep);
    let ok_bytes = ok_mod.to_binary_bytes().expect("4096 depth encodes");
    assert_eq!(
        FrontendCoreModule::from_binary_bytes(&ok_bytes).expect("4096 depth decodes"),
        ok_mod
    );

    let too_deep = empty_module_with_body(
        "too_deep",
        FrontendExpr::Throw(Box::new(ok_mod.funcs[0].body.clone())),
    );
    let err_depth = too_deep.validate().expect_err("4097 depth rejected");
    assert!(
        err_depth
            .resolve()
            .iter()
            .any(|d| d.code() == DiagnosticCode::from_static("E09007"))
    );
}

#[test]
fn adr0027_i3_mutual_where_letrec_lowering_link_mcor_and_conflict_rejection() {
    // 1. Mutually recursive 0-arg `where` bindings (MakeCon) lower to CoreExpr::LetRec
    //    and FrontendExpr::LetRec with MCORE_BIN_FLAG_LETREC (0x0004), and compile via mimoid.
    let mutual_src = "\
data Stream = SCons Int Stream

pub headPair :: Int -> Int
headPair _x = case a of {
  SCons h _ -> h
}
  where {
    a = SCons 10 b
    b = SCons 20 a
  }
";
    let mut bag = emet::diagnostic::DiagnosticBag::new();
    let parsed = parse_module("Mutual.emet", mutual_src, &mut bag).expect("parse");
    let lowered = lower_module_to_mcore_with_meta(&parsed).expect("lower to mcore");
    let head_fn = lowered
        .program
        .funcs
        .iter()
        .find(|f| f.name == "headPair")
        .expect("headPair");
    assert!(
        matches!(head_fn.body, CoreExpr::LetRec { .. }),
        "mutually recursive 0-arg where must lower to CoreExpr::LetRec, got {:?}",
        head_fn.body
    );
    if let CoreExpr::LetRec { bindings, .. } = &head_fn.body {
        assert_eq!(bindings.len(), 2);
        // Emet ADR 0134: bindings that request each other are `Blackhole`
        // thunks, so that the cycle is `E04102` instead of a cyclic value.
        // Emet ADR 0135: each names its origin (`BlackholeAt`).
        assert!(bindings.iter().all(|b| b.cycle_mode.is_blackhole()));
    }

    let frontend = lower_core_to_mcore_ir(&lowered.program).expect("lower to mcore-ir");
    let mcor_bytes = frontend.to_binary_bytes().expect("encode mcor");
    assert_eq!(
        u16::from_le_bytes([mcor_bytes[4], mcor_bytes[5]]),
        MCORE_IR_SCHEMA_VERSION_V2 as u16
    );
    assert_ne!(
        u16::from_le_bytes([mcor_bytes[6], mcor_bytes[7]]) & MCORE_BIN_FLAG_LETREC,
        0
    );

    // Emet ADR 0135: the strict constructor cycle is `E02126` in type
    // checking, before mimoid and the VM; the run-time `E04102` of cycles the
    // check does not prove is tested in `tests/adr0135.rs`.
    let has_e02126 = |bag: &emet::diagnostic::DiagnosticBag| {
        bag.resolve()
            .iter()
            .any(|d| d.code() == DiagnosticCode::from_static("E02126"))
    };
    let art_err =
        compile_module_to_artifacts("Mutual.emet", mutual_src, &parsed, &BuildConfig::default())
            .map(|_| ())
            .expect_err("the strict constructor cycle is E02126");
    assert!(has_e02126(&art_err), "{:?}", art_err.resolve());

    // 2. VM path lowers LetRec (Emet ADR 0134).
    lower_mcore_to_mssa(&lowered.program).expect("VM lowers LetRec");
    let vm_err = compile_and_run_compiled(
        "Mutual.emet",
        mutual_src,
        "headPair",
        vec![emet::eval::Value::Int(emet::numeric::BigInt::from_i64(10))],
        &EvalConfig::default(),
        &BuildConfig::default(),
    )
    .expect_err("the strict constructor cycle is E02126");
    assert!(has_e02126(&vm_err), "{:?}", vm_err.resolve());

    // 3. Single where binding & non-forward bindings preserve LetThunk (no LetRec flag).
    let single_src = "\
pub f :: Int -> Int
f x = x + y
  where {
    y = 20 + 22
  }
";
    let single_mod = parse_module("Single.emet", single_src, &mut bag).expect("parse single");
    let single_core = lower_module_to_mcore(&single_mod).expect("lower single");
    let f_fn = single_core.funcs.iter().find(|f| f.name == "f").unwrap();
    assert!(!matches!(f_fn.body, CoreExpr::LetRec { .. }));
    let single_mcor =
        compile_source_to_mcore_ir("Single.emet", single_src, &BuildConfig::default())
            .expect("single mcor");
    assert_eq!(
        u16::from_le_bytes([single_mcor[6], single_mcor[7]]) & MCORE_BIN_FLAG_LETREC,
        0
    );

    // 4. Cyclic computed expressions in mutually recursive where are E02126
    //    in type checking (Emet ADR 0135).
    let cyclic_calc_src = "\
pub bad :: Int -> Int
bad _x = a
  where {
    a = b + 1
    b = a + 2
  }
";
    let cyclic_mod = parse_module("CyclicCalc.emet", cyclic_calc_src, &mut bag).expect("parse");
    let cyclic_err = compile_module_to_artifacts(
        "CyclicCalc.emet",
        cyclic_calc_src,
        &cyclic_mod,
        &BuildConfig::default(),
    )
    .map(|_| ())
    .expect_err("cyclic computation is E02126");
    assert!(has_e02126(&cyclic_err), "{:?}", cyclic_err.resolve());
    let cyclic_run = compile_and_run_compiled(
        "CyclicCalc.emet",
        cyclic_calc_src,
        "bad",
        vec![emet::eval::Value::Int(emet::numeric::BigInt::from_i64(0))],
        &EvalConfig::default(),
        &BuildConfig::default(),
    )
    .expect_err("cyclic computation is E02126");
    assert!(has_e02126(&cyclic_run), "{:?}", cyclic_run.resolve());

    // 5. Multi-module .mcor linking via link_mcore_binaries_with_mimoid, CLI `--link-mcor`,
    //    and EmbedEngine::link_and_compile_mcore_binaries, plus E09008 on definition conflict.
    let dir = unique_temp_dir("link_mcor");
    let mod_a = empty_module_with_body("helper", FrontendExpr::IntLit(20));
    let mod_b = FrontendCoreModule {
        schema_version: MCORE_IR_SCHEMA_VERSION,
        source_lang: Some("emet".to_owned()),
        ctors: Vec::new(),
        builtins: Vec::new(),
        host_effects: Vec::new(),
        funcs: vec![FrontendFunc {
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
            body: FrontendExpr::Prim {
                op: FrontendPrimOp::Add,
                args: vec![
                    FrontendExpr::App {
                        func: "helper".to_owned(),
                        args: Vec::new(),
                        is_tail: false,
                    },
                    FrontendExpr::IntLit(22),
                ],
            },
        }],
        origins: Vec::new(),
        cafs: Default::default(),
    };
    let bytes_a = mod_a.to_binary_bytes().unwrap();
    let bytes_b = mod_b.to_binary_bytes().unwrap();

    let linked_out = link_mcore_binaries_with_mimoid(
        &[&bytes_a, &bytes_b],
        &mimoid::CompileOptions::for_embedding(),
    )
    .expect("link_mcore_binaries_with_mimoid");
    assert!(linked_out.wasm.starts_with(b"\0asm\x01\x00\x00\x00"));

    let engine = EmbedEngine::new();
    let embed_art = engine
        .link_and_compile_mcore_binaries(&[&bytes_a, &bytes_b], &EmbedCompileOptions::default())
        .expect("EmbedEngine::link_and_compile_mcore_binaries");
    assert!(embed_art.wasm.starts_with(b"\0asm\x01\x00\x00\x00"));
    assert!(embed_art.abi.exports.iter().any(|e| e.name == "main"));

    // CLI `--link-mcor` repeatable linking with an .emet entry file.
    let helper_path = dir.join("helper.mcor");
    let extra_path = dir.join("extra.mcor");
    let app_path = dir.join("App.emet");
    let out_wasm = dir.join("linked.wasm");
    let mod_extra = empty_module_with_body("extra_val", FrontendExpr::IntLit(2));
    fs::write(&helper_path, &bytes_a).unwrap();
    fs::write(&extra_path, mod_extra.to_binary_bytes().unwrap()).unwrap();
    fs::write(&app_path, "pub answer :: Int\nanswer = 40\n").unwrap();
    let (cli_code, _, cli_err) = run_cli_raw(&[
        "build",
        app_path.to_str().unwrap(),
        "--link-mcor",
        helper_path.to_str().unwrap(),
        "--link-mcor",
        extra_path.to_str().unwrap(),
        "-o",
        out_wasm.to_str().unwrap(),
    ]);
    assert_eq!(cli_code, 0, "cli --link-mcor failed: {cli_err}");
    assert!(fs::read(&out_wasm).unwrap().starts_with(b"\0asm"));

    // Conflicting function definitions across .mcor files fail with E09008.
    let mod_conflict = empty_module_with_body("helper", FrontendExpr::IntLit(99));
    let bytes_conflict = mod_conflict.to_binary_bytes().unwrap();
    let conflict_err = engine
        .link_and_compile_mcore_binaries(
            &[&bytes_a, &bytes_conflict],
            &EmbedCompileOptions::default(),
        )
        .expect_err("conflicting definitions must fail");
    assert!(
        conflict_err
            .resolve()
            .iter()
            .any(|d| d.code() == DiagnosticCode::from_static("E09008"))
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0027_i4_formal_mcore_ir_v2_mask_31_and_tag_29_termination_without_sorry() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let lean_src = fs::read_to_string(root.join("formal/McoreIr.lean")).expect("McoreIr.lean");
    assert!(!lean_src.contains("sorry"));
    assert!(!lean_src.contains("admit"));

    for sym in [
        "def v2KnownFlagsMask : Nat := 255",
        "validHeaderFlags",
        "v2_flags_within_known_mask",
        "invalid_v2_flags_rejected",
        "validValTypeTag",
        "validPrimOpTag",
        "validHostCallFlag",
        "hostCall_requires_v2_and_flag",
        "v1_rejects_hostCall_flag",
        "decodeExprFuel",
        "decodeExprFuel_depth_le",
        "validBigIntWords",
        "mcoreIrV2_leaf_tags_depth_one",
        "handlerKind_exhaustive",
        "handlerKind_unique",
    ] {
        assert!(
            lean_src.contains(sym),
            "formal/McoreIr.lean missing `{sym}`"
        );
    }

    assert!(
        lean_src.contains("flags ≤ 255") && lean_src.contains("255 < flags"),
        "McoreIr.lean theorems must verify mask 255"
    );
    for tag_marker in [
        "tag = 25", "tag = 26", "tag = 27", "tag = 28", "tag = 29", "tag = 33",
    ] {
        assert!(
            lean_src.contains(tag_marker),
            "decodeExprFuel must model `{tag_marker}`"
        );
    }
}

#[test]
fn adr0027_a1_mimoid_poc_sync_abi_manifest_and_clippy_tests() {
    // Verify existing EmbedEngine memory compilation and AbiManifest remain intact after mimoid rev update.
    let mut files = BTreeMap::new();
    files.insert(
        "emet.toml".to_owned(),
        "[package]\nname = \"poc_sync\"\nversion = \"0.1.0\"\n".to_owned(),
    );
    files.insert(
        "src/main.emet".to_owned(),
        "pub double :: Int -> Int\ndouble x = x * 2\n".to_owned(),
    );
    let engine = EmbedEngine::new();
    let art = engine
        .compile_memory_project(&files, &EmbedCompileOptions::default())
        .expect("compile_memory_project");
    assert!(art.wasm.starts_with(b"\0asm\x01\x00\x00\x00"));
    assert!(art.abi.exports.iter().any(|e| e.name == "double"));
}

#[test]
fn adr0027_a2_float64_letrec_while_throw_and_link_mimoid_compile_integration() {
    // End-to-end mimoid compilation through EmbedEngine::link_and_compile_mcore_binaries
    // exercising Float64, FloatLit, LetRec (MakeCon + Closure), While, Throw, TryCatch, and PrimOp 14..=58.
    let lib_mod = FrontendCoreModule {
        schema_version: MCORE_IR_SCHEMA_VERSION_V2,
        source_lang: Some("emet".to_owned()),
        ctors: vec![emet::compiler::mcore_ir::FrontendCtor {
            name: "Pair".to_owned(),
            tag: 0,
            arity: 2,
            field_names: vec!["fst".to_owned(), "snd".to_owned()],
            field_types: vec![FrontendValType::Scalar, FrontendValType::HeapPtr],
        }],
        builtins: Vec::new(),
        host_effects: Vec::new(),
        funcs: vec![
            FrontendFunc {
                name: "add_f64".to_owned(),
                is_pub: true,
                params: vec!["x".to_owned()],
                param_types: vec![FrontendValType::Float64],
                ret_type: FrontendValType::Float64,
                constraints: Vec::new(),
                erased_params: BTreeSet::new(),
                unique_params: BTreeSet::new(),
                assumes: Vec::new(),
                inline_hint: Default::default(),
                body: FrontendExpr::Prim {
                    op: FrontendPrimOp::FAdd,
                    args: vec![
                        FrontendExpr::Var("x".to_owned()),
                        FrontendExpr::FloatLit(1.5),
                    ],
                },
            },
            FrontendFunc {
                name: "mut_exc_demo".to_owned(),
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
                    name: "r".to_owned(),
                    value: Box::new(FrontendExpr::Prim {
                        op: FrontendPrimOp::RefNew,
                        args: vec![FrontendExpr::IntLit(0)],
                    }),
                    body: Box::new(FrontendExpr::TryCatch {
                        body: Box::new(FrontendExpr::While {
                            cond: Box::new(FrontendExpr::Prim {
                                op: FrontendPrimOp::Lt,
                                args: vec![
                                    FrontendExpr::Prim {
                                        op: FrontendPrimOp::RefGet,
                                        args: vec![FrontendExpr::Var("r".to_owned())],
                                    },
                                    FrontendExpr::IntLit(3),
                                ],
                            }),
                            body: Box::new(FrontendExpr::Let {
                                name: "_u".to_owned(),
                                value: Box::new(FrontendExpr::Prim {
                                    op: FrontendPrimOp::RefSet,
                                    args: vec![
                                        FrontendExpr::Var("r".to_owned()),
                                        FrontendExpr::Prim {
                                            op: FrontendPrimOp::Add,
                                            args: vec![
                                                FrontendExpr::Prim {
                                                    op: FrontendPrimOp::RefGet,
                                                    args: vec![FrontendExpr::Var("r".to_owned())],
                                                },
                                                FrontendExpr::IntLit(1),
                                            ],
                                        },
                                    ],
                                }),
                                body: Box::new(FrontendExpr::Throw(Box::new(
                                    FrontendExpr::IntLit(42),
                                ))),
                                purity: None,
                            }),
                        }),
                        catch_var: "e".to_owned(),
                        handler: Box::new(FrontendExpr::Var("e".to_owned())),
                    }),
                    purity: None,
                },
            },
        ],
        origins: Vec::new(),
        cafs: Default::default(),
    };

    let main_mod = FrontendCoreModule {
        schema_version: MCORE_IR_SCHEMA_VERSION_V2,
        source_lang: Some("emet".to_owned()),
        ctors: lib_mod.ctors.clone(),
        builtins: Vec::new(),
        host_effects: Vec::new(),
        funcs: vec![FrontendFunc {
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
            body: FrontendExpr::LetRec {
                bindings: vec![
                    FrontendRecBinding {
                        name: "p1".to_owned(),
                        cycle_mode: CycleMode::StrictCycleError,
                        value: Box::new(FrontendExpr::MakeCon {
                            tag: 0,
                            ctor_name: "Pair".to_owned(),
                            fields: vec![
                                FrontendExpr::IntLit(1),
                                FrontendExpr::Var("p2".to_owned()),
                            ],
                        }),
                    },
                    FrontendRecBinding {
                        name: "p2".to_owned(),
                        cycle_mode: CycleMode::StrictCycleError,
                        value: Box::new(FrontendExpr::MakeCon {
                            tag: 0,
                            ctor_name: "Pair".to_owned(),
                            fields: vec![
                                FrontendExpr::IntLit(2),
                                FrontendExpr::Var("p1".to_owned()),
                            ],
                        }),
                    },
                ],
                body: Box::new(FrontendExpr::App {
                    func: "mut_exc_demo".to_owned(),
                    args: Vec::new(),
                    is_tail: true,
                }),
            },
        }],
        origins: Vec::new(),
        cafs: Default::default(),
    };

    let lib_bytes = lib_mod.to_binary_bytes().expect("encode lib_mod");
    let main_bytes = main_mod.to_binary_bytes().expect("encode main_mod");
    let engine = EmbedEngine::new();
    let wasm_art = engine
        .link_and_compile_mcore_binaries(
            &[&lib_bytes, &main_bytes],
            &EmbedCompileOptions::default(),
        )
        .expect("link & compile wasm");
    assert!(wasm_art.wasm.starts_with(b"\0asm\x01\x00\x00\x00"));
    assert!(
        wasm_art
            .abi
            .exports
            .iter()
            .any(|e| e.name == "add_f64" && e.ret == MimoidValType::Float64)
    );

    let musl_art = engine
        .link_and_compile_mcore_binaries(
            &[&lib_bytes, &main_bytes],
            &EmbedCompileOptions {
                target: TargetTriple::X86_64UnknownLinuxMusl,
                emit: EmbedEmitKind::Obj,
                ..EmbedCompileOptions::default()
            },
        )
        .expect("link & compile musl obj");
    assert!(musl_art.artifact.starts_with(b"\x7fELF"));
}

#[test]
fn adr0038_a3_adr0027_a3_docs_specifications_formal_table_and_readme_synced() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let adr27 =
        fs::read_to_string(root.join("docs/adr/0027-mimoid-poc-sync-and-mcor-v2-extensions.md"))
            .expect("read ADR 0027");
    let specs = fs::read_to_string(root.join("docs/specifications.md")).expect("specifications.md");
    let roadmap = fs::read_to_string(root.join("docs/roadmap.md")).expect("roadmap.md");
    let formal_doc = fs::read_to_string(root.join("docs/research/formal-verification-models.md"))
        .expect("formal-verification-models.md");
    let readme = fs::read_to_string(root.join("README.md")).expect("README.md");
    let readme_ja = fs::read_to_string(root.join("README.ja.md")).expect("README.ja.md");

    assert!(adr27.contains("Status: superseded ["));
    assert!(specs.contains("0027-mimoid-poc-sync-and-mcor-v2-extensions.md)（`superseded`"));
    assert!(specs.contains("0x00FF") || specs.contains("0x00ff"));
    assert!(specs.contains("--link-mcor"));
    assert!(specs.contains("link_and_compile_mcore_binaries"));
    assert!(!roadmap.contains("0027-mimoid-poc-sync-and-mcor-v2-extensions.md"));

    assert!(!formal_doc.contains("flags <= 3）"));
    assert!(!formal_doc.contains("flags <= 31"));
    assert!(!formal_doc.contains("0x001F"));
    assert!(formal_doc.contains("flags <= 255"));
    assert!(formal_doc.contains("0x00FF"));
    assert!(formal_doc.contains("29"));
    assert!(formal_doc.contains("33"));

    assert!(readme.contains("--link-mcor"));
    assert!(readme.contains("link_and_compile_mcore_binaries"));
    assert!(readme_ja.contains("--link-mcor"));
    assert!(readme_ja.contains("link_and_compile_mcore_binaries"));
}
