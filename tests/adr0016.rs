use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use emet::compiler::mcore::{
    CoreAlt, CoreAltTag, CoreExpr, CoreFunc, CoreLit, CoreProgram, CtorMeta, CycleMode,
    OperandRepr, PrimOp as CorePrimOp, Purity,
};
use emet::compiler::mcore_ir::{
    BuiltinKind, ConstraintPred, FrontendAlt, FrontendBuiltin, FrontendCoreModule, FrontendCtor,
    FrontendExpr, FrontendFunc, FrontendHandler, FrontendPrimOp, FrontendValType, HandlerKind,
    MAX_EXACT_INT_WORDS, MCORE_BIN_FLAG_BIGINT_LITS, MCORE_BIN_MAGIC, MCORE_IR_SCHEMA_VERSION,
    MCORE_IR_SCHEMA_VERSION_V2, MCORE_MAX_EXPR_DEPTH, compile_source_to_mcore_ir,
    emit_mcore_ir_from_module, lower_core_to_mcore_ir,
};
use emet::compiler::{BuildConfig, EmitKind};
use emet::diagnostic::{DiagnosticBag, DiagnosticCode};
use emet::explain::{DiagnosticRegistry, run_explain};
use emet::run_cli;
use emet::syntax::parse_module;

fn unique_temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!(
        "emet_adr0016_{label}_{}_{nanos}",
        std::process::id()
    ));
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

fn read_uleb128_at(bytes: &[u8], pos: &mut usize) -> u64 {
    let mut val = 0u64;
    let mut shift = 0u32;
    loop {
        let b = bytes[*pos];
        *pos += 1;
        val |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return val;
        }
        shift += 7;
    }
}

fn extract_string_table(bytes: &[u8]) -> Vec<String> {
    assert!(bytes.len() >= 8);
    assert_eq!(&bytes[0..4], MCORE_BIN_MAGIC);
    let mut pos = 8usize;
    let count = usize::try_from(read_uleb128_at(bytes, &mut pos)).expect("str count");
    let mut entries = Vec::with_capacity(count);
    for _ in 0..count {
        let len = usize::try_from(read_uleb128_at(bytes, &mut pos)).expect("str len");
        let s = std::str::from_utf8(&bytes[pos..pos + len])
            .expect("valid utf8")
            .to_owned();
        pos += len;
        entries.push(s);
    }
    entries
}

fn first_code(bag: &DiagnosticBag) -> Option<DiagnosticCode> {
    bag.resolve().into_iter().next().map(|d| d.code())
}

fn make_chain_expr(depth: usize) -> FrontendExpr {
    let mut cur = FrontendExpr::UnitLit;
    for _ in 1..depth {
        cur = FrontendExpr::Force(Box::new(cur));
    }
    cur
}

#[test]
fn adr0016_i1_generated_mcor_binary_roundtrip_and_string_dedup() {
    let empty_mod = FrontendCoreModule {
        schema_version: MCORE_IR_SCHEMA_VERSION,
        source_lang: Some("emet".to_owned()),
        ctors: Vec::new(),
        builtins: Vec::new(),
        host_effects: Vec::new(),
        funcs: Vec::new(),
        origins: Vec::new(),
        cafs: Default::default(),
    };
    let empty_bytes = empty_mod.to_binary_bytes().expect("encode empty module");
    assert_eq!(&empty_bytes[0..8], b"MCOR\x01\x00\x00\x00");
    let decoded_empty = FrontendCoreModule::from_binary_bytes(&empty_bytes).expect("decode empty");
    assert_eq!(decoded_empty, empty_mod);

    let src = "\
data Box a = Empty | Full a

sumTupleAndList :: (Int, Int) -> List Int -> Bool -> String -> Int
sumTupleAndList (a, b) [x, y] True \"ok\" = a + b + x + y + bonus
sumTupleAndList (a, b) _ _ _ = a + b
  where {
    bonus = 10
  }

boundaryMin :: Int
boundaryMin = -9223372036854775808

boundaryMax :: Int
boundaryMax = 9223372036854775807

main :: Int
main = sumTupleAndList (1, 2) [3, 4] True \"ok\"
";
    for optimize in [true, false] {
        let cfg = BuildConfig {
            optimize,
            emit: EmitKind::McoreIr,
            ..BuildConfig::default()
        };
        let bytes = compile_source_to_mcore_ir("Sample.emet", src, &cfg)
            .unwrap_or_else(|e| panic!("compile failed (opt={optimize}): {:?}", e.resolve()));
        assert_eq!(&bytes[0..4], MCORE_BIN_MAGIC);
        assert_eq!(
            u16::from_le_bytes([bytes[4], bytes[5]]),
            u16::try_from(MCORE_IR_SCHEMA_VERSION_V2).unwrap()
        );
        // An `Int` literal is an exact integer (ADR 0144).
        let flags = u16::from_le_bytes([bytes[6], bytes[7]]);
        assert_ne!(flags & MCORE_BIN_FLAG_BIGINT_LITS, 0);

        let table = extract_string_table(&bytes);
        let unique: BTreeSet<&str> = table.iter().map(String::as_str).collect();
        assert_eq!(
            table.len(),
            unique.len(),
            "string table must not contain duplicate entries"
        );
        assert!(unique.contains("emet"));
        assert!(unique.contains("ok"));

        let decoded =
            FrontendCoreModule::from_binary_bytes(&bytes).expect("roundtrip decode must succeed");
        assert_eq!(decoded.source_lang.as_deref(), Some("emet"));
        let reencoded = decoded.to_binary_bytes().expect("reencode");
        assert_eq!(bytes, reencoded, "binary encoding must be deterministic");
    }
}

#[test]
fn adr0025_i3_adr0016_i2_out_of_range_literals_bad_headers_and_depth_4097_rejected() {
    let registry = DiagnosticRegistry::builtin();
    let cfg = BuildConfig {
        emit: EmitKind::McoreIr,
        ..BuildConfig::default()
    };

    // i64::MAX + 1 and i64::MIN - 1 now lower cleanly to MCOR v2 BigIntLit (ADR 0025).
    let big_pos_src = "bigPos :: Int\nbigPos = 9223372036854775808\n";
    let big_pos_bytes = compile_source_to_mcore_ir("BigPos.emet", big_pos_src, &cfg)
        .expect("i64::MAX + 1 must lower to MCOR v2 BigIntLit");
    let big_pos_mod = FrontendCoreModule::from_binary_bytes(&big_pos_bytes).expect("decode BigPos");
    assert_eq!(big_pos_mod.schema_version, MCORE_IR_SCHEMA_VERSION_V2);

    let big_neg_src = "bigNeg :: Int\nbigNeg = -9223372036854775809\n";
    let big_neg_bytes = compile_source_to_mcore_ir("BigNeg.emet", big_neg_src, &cfg)
        .expect("i64::MIN - 1 must lower to MCOR v2 BigIntLit");
    let big_neg_mod = FrontendCoreModule::from_binary_bytes(&big_neg_bytes).expect("decode BigNeg");
    assert_eq!(big_neg_mod.schema_version, MCORE_IR_SCHEMA_VERSION_V2);

    // > 65536-word BigIntLit must fail with E09001 without truncation.
    let overflow_mod = FrontendCoreModule {
        schema_version: MCORE_IR_SCHEMA_VERSION_V2,
        source_lang: Some("emet".to_owned()),
        ctors: Vec::new(),
        builtins: Vec::new(),
        host_effects: Vec::new(),
        funcs: vec![FrontendFunc {
            name: "tooBig".to_owned(),
            is_pub: true,
            params: Vec::new(),
            param_types: Vec::new(),
            ret_type: FrontendValType::Scalar,
            constraints: Vec::new(),
            erased_params: BTreeSet::new(),
            unique_params: BTreeSet::new(),
            assumes: Vec::new(),
            inline_hint: Default::default(),
            body: FrontendExpr::BigIntLit {
                neg: false,
                words: vec![1; MAX_EXACT_INT_WORDS + 1],
            },
        }],
        origins: Vec::new(),
        cafs: Default::default(),
    };
    let err_pos = overflow_mod
        .validate()
        .expect_err("65537-word BigIntLit must be rejected");
    let code_pos = first_code(&err_pos).expect("diagnostic code");
    assert_eq!(code_pos, DiagnosticCode::from_static("E09001"));
    assert!(
        registry.get(code_pos).is_some(),
        "unregistered code {code_pos}"
    );

    // Rat literal must fail without rounding.
    let rat_src = "half :: Rat\nhalf = 0.5\n";
    let err_rat =
        compile_source_to_mcore_ir("Rat.emet", rat_src, &cfg).expect_err("Rat must be rejected");
    let code_rat = first_code(&err_rat).expect("diagnostic code");
    assert_ne!(code_rat, code_pos);
    assert!(
        registry.get(code_rat).is_some(),
        "unregistered code {code_rat}"
    );

    // Depth 4096 succeeds; depth 4097 fails cleanly.
    let mod_4096 = FrontendCoreModule {
        schema_version: MCORE_IR_SCHEMA_VERSION,
        source_lang: Some("emet".to_owned()),
        ctors: Vec::new(),
        builtins: Vec::new(),
        host_effects: Vec::new(),
        funcs: vec![FrontendFunc {
            name: "deep4096".to_owned(),
            is_pub: true,
            params: Vec::new(),
            param_types: Vec::new(),
            ret_type: FrontendValType::Scalar,
            constraints: Vec::new(),
            erased_params: BTreeSet::new(),
            unique_params: BTreeSet::new(),
            assumes: Vec::new(),
            inline_hint: Default::default(),
            body: make_chain_expr(MCORE_MAX_EXPR_DEPTH),
        }],
        origins: Vec::new(),
        cafs: Default::default(),
    };
    mod_4096.validate().expect("depth 4096 must validate");
    let bytes_4096 = mod_4096.to_binary_bytes().expect("depth 4096 must encode");
    let decoded_4096 =
        FrontendCoreModule::from_binary_bytes(&bytes_4096).expect("depth 4096 must decode");
    assert_eq!(decoded_4096, mod_4096);

    let mod_4097 = FrontendCoreModule {
        schema_version: MCORE_IR_SCHEMA_VERSION,
        source_lang: Some("emet".to_owned()),
        ctors: Vec::new(),
        builtins: Vec::new(),
        host_effects: Vec::new(),
        funcs: vec![FrontendFunc {
            name: "deep4097".to_owned(),
            is_pub: true,
            params: Vec::new(),
            param_types: Vec::new(),
            ret_type: FrontendValType::Scalar,
            constraints: Vec::new(),
            erased_params: BTreeSet::new(),
            unique_params: BTreeSet::new(),
            assumes: Vec::new(),
            inline_hint: Default::default(),
            body: make_chain_expr(MCORE_MAX_EXPR_DEPTH + 1),
        }],
        origins: Vec::new(),
        cafs: Default::default(),
    };
    let err_depth_val = mod_4097
        .validate_expr_depth(MCORE_MAX_EXPR_DEPTH)
        .expect_err("depth 4097 must fail validate_expr_depth");
    let depth_code = first_code(&err_depth_val).expect("depth code");
    assert!(registry.get(depth_code).is_some());
    let err_depth_enc = mod_4097
        .to_binary_bytes()
        .expect_err("depth 4097 must fail to_binary_bytes");
    assert_eq!(first_code(&err_depth_enc), Some(depth_code));

    // Craft a raw MCOR binary with 4097 nested Force (tag 8) nodes to verify decoder depth guard.
    let mut raw_4097 = Vec::new();
    raw_4097.extend_from_slice(MCORE_BIN_MAGIC);
    raw_4097.extend_from_slice(&1u16.to_le_bytes());
    raw_4097.extend_from_slice(&0u16.to_le_bytes());
    raw_4097.push(1); // 1 string
    raw_4097.push(1);
    raw_4097.push(b'f');
    raw_4097.push(0); // source_lang = None
    raw_4097.push(0); // ctors = 0
    raw_4097.push(0); // builtins = 0
    raw_4097.push(1); // funcs = 1
    raw_4097.push(0); // name = "f"
    raw_4097.push(1); // is_pub = true
    raw_4097.push(0); // params = 0
    raw_4097.push(0); // param_types = 0
    raw_4097.push(3); // ret_type = Unknown
    raw_4097.push(0); // constraints = 0
    raw_4097.push(0); // erased_params = 0
    raw_4097.push(0); // assumes = 0
    raw_4097.extend(std::iter::repeat_n(8u8, MCORE_MAX_EXPR_DEPTH));
    raw_4097.push(4); // UnitLit (total depth 4097)
    let err_raw_depth =
        FrontendCoreModule::from_binary_bytes(&raw_4097).expect_err("raw depth 4097 must fail");
    assert_eq!(first_code(&err_raw_depth), Some(depth_code));

    // Bad headers, legacy JSON, truncated EOF, trailing bytes, OOB str_id, unknown tag.
    let mut truncated = bytes_4096.clone();
    truncated.pop();
    let mut trailing = bytes_4096;
    trailing.push(0xAA);

    let mut oob_str = FrontendCoreModule {
        schema_version: MCORE_IR_SCHEMA_VERSION,
        source_lang: Some("emet".to_owned()),
        ctors: Vec::new(),
        builtins: Vec::new(),
        host_effects: Vec::new(),
        funcs: Vec::new(),
        origins: Vec::new(),
        cafs: Default::default(),
    }
    .to_binary_bytes()
    .expect("encode empty module for oob test");
    // Corrupt source_lang str_id from 0 to 99: empty_bytes has [MCOR,1,0, 1(str_count),4,"emet", 1(Some), 0(str_id), 0,0,0]
    let oob_idx = oob_str.len() - 4;
    oob_str[oob_idx] = 99;

    let malformed_cases: &[(&str, &[u8])] = &[
        ("legacy_json", br#"{"schema_version":1,"funcs":[]}"#),
        ("short_header", b"MCOR\x01\x00"),
        ("bad_magic", b"NOPE\x01\x00\x00\x00"),
        ("bad_version", b"MCOR\x03\x00\x00\x00"),
        ("bad_flags", b"MCOR\x01\x00\x01\x00"),
        ("bad_v2_flags", b"MCOR\x02\x00\x04\x00"),
        ("truncated_eof", &truncated),
        ("trailing_byte", &trailing),
        ("oob_str_id", &oob_str),
    ];
    for (label, payload) in malformed_cases {
        let err = FrontendCoreModule::from_binary_bytes(payload)
            .expect_err(&format!("malformed case `{label}` must be rejected"));
        let code = first_code(&err).unwrap_or_else(|| panic!("missing code for `{label}`"));
        assert!(
            registry.get(code).is_some(),
            "unregistered code {code} for `{label}`"
        );
    }
}

#[test]
fn adr0016_i3_emet_build_emit_mcore_ir_files_stdout_separation_and_exit_codes() {
    let dir = unique_temp_dir("cli");
    let src_path = dir.join("App.emet");
    let expected_mcore = dir.join("App.mcore");
    let src = "\
addOne :: Int -> Int
addOne x = x + 1

main :: Int
main = addOne 41
";
    fs::write(&src_path, src).expect("write App.emet");
    let src_str = src_path.to_str().expect("utf8");

    // 1. Omitting `-o` creates `<stem>.mcore` with empty stdout and exit 0.
    let (code, out, err) = run_cli_raw(&["build", src_str, "--emit", "mcore-ir"]);
    assert_eq!(code, 0, "stderr: {err}");
    assert!(out.is_empty());
    assert!(err.is_empty());
    let file_bytes = fs::read(&expected_mcore).expect("App.mcore must exist");
    assert_eq!(&file_bytes[0..6], b"MCOR\x02\x00");
    FrontendCoreModule::from_binary_bytes(&file_bytes).expect("written .mcore must decode");

    // 2. `-o -` writes raw MCOR binary to stdout while `--dump-mcore` and `--stats` go only to stderr.
    let (code, out, err) = run_cli_raw(&[
        "build",
        src_str,
        "--emit",
        "mcore-ir",
        "-o",
        "-",
        "--dump-mcore",
        "--stats",
    ]);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, file_bytes);
    assert!(err.contains("mCore"));
    assert!(err.contains("stats"));

    // 3. `--no-opt` succeeds cleanly.
    let (noopt_code, noopt_out, noopt_err) = run_cli_raw(&[
        "build", src_str, "--emit", "mcore-ir", "--no-opt", "-o", "-",
    ]);
    assert_eq!(noopt_code, 0, "stderr: {noopt_err}");
    assert!(noopt_out.starts_with(b"MCOR\x02\x00"));
    FrontendCoreModule::from_binary_bytes(&noopt_out).expect("no-opt output must decode");

    // 4. Out-of-representation error (Rat) exits with code 1 and empty stdout.
    let rat_path = dir.join("Rat.emet");
    fs::write(&rat_path, "r :: Rat\nr = 1.5\n").expect("write Rat.emet");
    let (rat_code, rat_out, rat_err) = run_cli_raw(&[
        "build",
        rat_path.to_str().expect("utf8"),
        "--emit",
        "mcore-ir",
    ]);
    assert_eq!(rat_code, 1);
    assert!(rat_out.is_empty());
    assert!(!rat_err.is_empty());

    // 5. Invalid `--emit` value and missing input file exit with code 2.
    let (bad_emit_code, bad_emit_out, bad_emit_err) =
        run_cli_raw(&["build", src_str, "--emit", "foo"]);
    assert_eq!(bad_emit_code, 2);
    assert!(bad_emit_out.is_empty());
    assert!(!bad_emit_err.is_empty());

    let missing_path = dir.join("DoesNotExist.emet");
    let (miss_code, miss_out, miss_err) = run_cli_raw(&[
        "build",
        missing_path.to_str().expect("utf8"),
        "--emit",
        "mcore-ir",
    ]);
    assert_eq!(miss_code, 2);
    assert!(miss_out.is_empty());
    assert!(!miss_err.is_empty());

    // 6. `emet build --help` documents `--emit` and `mcore-ir`.
    let (help_code, help_out, help_err) = run_cli_raw(&["build", "--help"]);
    assert_eq!(help_code, 0);
    assert!(help_err.is_empty());
    let help_str = String::from_utf8_lossy(&help_out);
    assert!(help_str.contains("--emit"));
    assert!(help_str.contains("mcore-ir"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0016_i4_lean4_mcore_ir_model_verifies_zigzag_leb128_and_depth_bound() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let lean_path = manifest_dir.join("formal/McoreIr.lean");
    let lean_src = fs::read_to_string(&lean_path).expect("formal/McoreIr.lean must exist");

    assert!(!lean_src.contains("sorry"), "forbidden sorry in Lean model");
    assert!(!lean_src.contains("admit"), "forbidden admit in Lean model");

    for expected in [
        "zigzagEncode",
        "zigzagDecode",
        "zigzag_roundtrip",
        "uleb128Encode",
        "uleb128Decode",
        "uleb128_roundtrip",
        "4096",
        "decodeExprFuel",
        "theorem",
    ] {
        assert!(
            lean_src.contains(expected),
            "formal/McoreIr.lean missing `{expected}`"
        );
    }
}

#[test]
fn adr0016_a1_all_23_frontend_expr_roundtrip_and_explain_one_to_one() {
    let prim_exprs: Vec<FrontendExpr> = [
        FrontendPrimOp::Add,
        FrontendPrimOp::Sub,
        FrontendPrimOp::Mul,
        FrontendPrimOp::Div,
        FrontendPrimOp::Mod,
        FrontendPrimOp::Neg,
        FrontendPrimOp::Eq,
        FrontendPrimOp::Ne,
        FrontendPrimOp::Lt,
        FrontendPrimOp::Le,
        FrontendPrimOp::Gt,
        FrontendPrimOp::Ge,
        FrontendPrimOp::Append,
        FrontendPrimOp::StrEq,
    ]
    .into_iter()
    .map(|op| FrontendExpr::Prim {
        op,
        args: vec![FrontendExpr::IntLit(1), FrontendExpr::IntLit(2)],
    })
    .collect();

    let all_23_variants = FrontendExpr::Case {
        scrutinee: Box::new(FrontendExpr::MakeCon {
            tag: 1,
            ctor_name: "Pair".to_owned(),
            fields: vec![
                FrontendExpr::Var("x".to_owned()),
                FrontendExpr::IntLit(-42),
                FrontendExpr::BoolLit(true),
                FrontendExpr::StrLit("hello".to_owned()),
                FrontendExpr::UnitLit,
                FrontendExpr::Erased,
            ],
        }),
        alts: vec![FrontendAlt {
            tag: 1,
            ctor_name: "Pair".to_owned(),
            bindings: vec!["a".to_owned(), "b".to_owned()],
            body: FrontendExpr::Let {
                name: "v".to_owned(),
                value: Box::new(FrontendExpr::LetThunk {
                    name: "th".to_owned(),
                    cycle_mode: CycleMode::Blackhole,
                    value: Box::new(FrontendExpr::Force(Box::new(FrontendExpr::Var(
                        "a".to_owned(),
                    )))),
                    body: Box::new(FrontendExpr::Join {
                        name: "j".to_owned(),
                        params: vec!["jp".to_owned()],
                        body: Box::new(FrontendExpr::If {
                            cond: Box::new(FrontendExpr::BoolLit(false)),
                            then_br: Box::new(FrontendExpr::App {
                                func: "helper".to_owned(),
                                args: vec![FrontendExpr::Var("jp".to_owned())],
                                is_tail: true,
                            }),
                            else_br: Box::new(FrontendExpr::BuiltinCall {
                                name: "__match_fail".to_owned(),
                                args: Vec::new(),
                            }),
                        }),
                        cont: Box::new(FrontendExpr::Jump {
                            name: "j".to_owned(),
                            args: vec![FrontendExpr::CallClosure {
                                closure: Box::new(FrontendExpr::Closure {
                                    func: "cls".to_owned(),
                                    captures: prim_exprs,
                                }),
                                args: vec![FrontendExpr::Var("b".to_owned())],
                                is_tail: false,
                            }],
                        }),
                    }),
                }),
                body: Box::new(FrontendExpr::Handle {
                    body: Box::new(FrontendExpr::Perform {
                        effect_key: None,
                        eff: Some("State".to_owned()),
                        op: "get".to_owned(),
                        args: vec![FrontendExpr::UnitLit],
                    }),
                    handlers: vec![
                        FrontendHandler {
                            effect_match: None,
                            op: "get".to_owned(),
                            params: vec!["k".to_owned()],
                            kind: HandlerKind::TailResumptive,
                            body: FrontendExpr::Resume(Box::new(FrontendExpr::Assume {
                                pred: ConstraintPred::GtZero("v".to_owned()),
                                body: Box::new(FrontendExpr::Var("v".to_owned())),
                            })),
                        },
                        FrontendHandler {
                            effect_match: None,
                            op: "abort".to_owned(),
                            params: Vec::new(),
                            kind: HandlerKind::Abortive,
                            body: FrontendExpr::Assume {
                                pred: ConstraintPred::GeZero("v".to_owned()),
                                body: Box::new(FrontendExpr::IntLit(0)),
                            },
                        },
                        FrontendHandler {
                            effect_match: None,
                            op: "yield".to_owned(),
                            params: vec!["y".to_owned()],
                            kind: HandlerKind::GeneralCont,
                            body: FrontendExpr::Assume {
                                pred: ConstraintPred::NeZero("y".to_owned()),
                                body: Box::new(FrontendExpr::Var("y".to_owned())),
                            },
                        },
                    ],
                    ret: Some(("r".to_owned(), Box::new(FrontendExpr::Var("r".to_owned())))),
                }),
                purity: Some(Purity::ReadOnlyEffect),
            },
        }],
        default: Some(Box::new(FrontendExpr::Perform {
            effect_key: None,
            eff: None,
            op: "fail".to_owned(),
            args: Vec::new(),
        })),
    };

    let full_mod = FrontendCoreModule {
        schema_version: MCORE_IR_SCHEMA_VERSION,
        source_lang: Some("emet".to_owned()),
        ctors: vec![FrontendCtor {
            name: "Pair".to_owned(),
            tag: 1,
            arity: 2,
            field_names: vec!["fst".to_owned(), "snd".to_owned()],
            field_types: vec![FrontendValType::Scalar, FrontendValType::HeapPtr],
        }],
        builtins: vec![FrontendBuiltin {
            name: "__match_fail".to_owned(),
            arity: 0,
            kind: BuiltinKind::Stub,
        }],
        host_effects: Vec::new(),
        funcs: vec![FrontendFunc {
            name: "all23".to_owned(),
            is_pub: true,
            params: vec!["x".to_owned()],
            param_types: vec![FrontendValType::Unknown],
            ret_type: FrontendValType::Unknown,
            constraints: vec!["Eq(1)".to_owned()],
            erased_params: BTreeSet::from([0]),
            unique_params: BTreeSet::new(),
            assumes: vec![
                ConstraintPred::GtZero("x".to_owned()),
                ConstraintPred::GeZero("x".to_owned()),
                ConstraintPred::NeZero("x".to_owned()),
            ],
            inline_hint: Default::default(),
            body: all_23_variants,
        }],
        origins: Vec::new(),
        cafs: Default::default(),
    };
    full_mod.validate().expect("full_mod validates");
    let encoded = full_mod.to_binary_bytes().expect("full_mod encodes");
    let decoded = FrontendCoreModule::from_binary_bytes(&encoded).expect("full_mod decodes");
    assert_eq!(decoded, full_mod);

    // CoreProgram lowering checks for MakeTuple, MakeList, FieldGet, MatchFail, Concat, Pow, Cons, Assume.
    let mut ctors = std::collections::BTreeMap::new();
    ctors.insert(
        "Point".to_owned(),
        CtorMeta {
            type_name: "Point".to_owned(),
            type_module: None,
            ctor_name: "Point".to_owned(),
            tag: 0,
            order: 0,
            arity: 2,
            field_names: Some(vec!["x".to_owned(), "y".to_owned()]),
            fields: emet::eval::CtorFields::default(),
        },
    );
    let core_prog = CoreProgram {
        comparisons: Default::default(),
        ctors,
        funcs: vec![CoreFunc {
            name: "lowerTest".to_owned(),
            is_pub: true,
            params: vec!["p".to_owned(), "n".to_owned()],
            return_type: None,
            purity: Purity::PartialPure,
            body: CoreExpr::Assume {
                cond: Box::new(CoreExpr::Prim {
                    op: CorePrimOp::Gt,
                    repr: OperandRepr::Exact,
                    args: vec![
                        CoreExpr::Var("n".to_owned()),
                        CoreExpr::Lit(CoreLit::Int(emet::numeric::BigInt::zero())),
                    ],
                }),
                body: Box::new(CoreExpr::Case {
                    scrutinee: Box::new(CoreExpr::MakeTuple(vec![
                        CoreExpr::FieldGet {
                            target: Box::new(CoreExpr::Var("p".to_owned())),
                            field: "x".to_owned(),
                            type_name: None,
                        },
                        CoreExpr::MakeList(vec![CoreExpr::Prim {
                            op: CorePrimOp::Pow,
                            repr: OperandRepr::Exact,
                            args: vec![
                                CoreExpr::Var("n".to_owned()),
                                CoreExpr::Lit(CoreLit::Int(emet::numeric::BigInt::from_i64(2))),
                            ],
                        }]),
                    ])),
                    alts: vec![CoreAlt {
                        pat: CoreAltTag::Tuple { arity: 2 },
                        bindings: vec!["px".to_owned(), "lst".to_owned()],
                        body: CoreExpr::Case {
                            scrutinee: Box::new(CoreExpr::Var("lst".to_owned())),
                            alts: vec![
                                CoreAlt {
                                    pat: CoreAltTag::ListNil,
                                    bindings: Vec::new(),
                                    body: CoreExpr::MatchFail,
                                },
                                CoreAlt {
                                    pat: CoreAltTag::ListCons,
                                    bindings: vec!["hd".to_owned(), "tl".to_owned()],
                                    body: CoreExpr::Prim {
                                        op: CorePrimOp::Concat,
                                        repr: OperandRepr::Other,
                                        args: vec![
                                            CoreExpr::Prim {
                                                op: CorePrimOp::Cons,
                                                repr: OperandRepr::Other,
                                                args: vec![
                                                    CoreExpr::Var("px".to_owned()),
                                                    CoreExpr::Var("tl".to_owned()),
                                                ],
                                            },
                                            CoreExpr::Var("tl".to_owned()),
                                        ],
                                    },
                                },
                            ],
                            default: None,
                        },
                    }],
                    default: None,
                }),
            },
        }],
        origins: Vec::new(),
        cafs: Default::default(),
    };
    let lowered = lower_core_to_mcore_ir(&core_prog).expect("lower core_prog");
    assert!(lowered.ctors.iter().any(|c| c.name == "__Tuple2"));
    assert!(lowered.ctors.iter().any(|c| c.name == "Nil"));
    assert!(lowered.ctors.iter().any(|c| c.name == "Cons"));
    assert!(lowered.builtins.iter().any(|b| b.name == "__match_fail"));
    let lowered_bytes = lowered.to_binary_bytes().expect("encode lowered");
    let decoded_lowered =
        FrontendCoreModule::from_binary_bytes(&lowered_bytes).expect("decode lowered");
    assert_eq!(decoded_lowered, lowered);

    // Explain 1-to-1 consistency check for new E09xxx codes.
    let registry = DiagnosticRegistry::builtin();
    for code_str in [
        "E09001", "E09002", "E09003", "E09004", "E09005", "E09006", "E09007", "E09008",
    ] {
        let code = DiagnosticCode::parse(code_str).expect("valid code");
        assert!(
            registry.get(code).is_some(),
            "missing {code_str} in explain"
        );
        let outcome = run_explain(registry, &[code_str.to_owned()]);
        assert_eq!(outcome.exit_code, 0);
        assert!(outcome.stdout.contains(code_str));
    }
}

#[test]
fn adr0025_i1_adr0016_a2_emet_source_mcore_ir_cli_integration_and_zero_deps() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let cargo_toml = fs::read_to_string(manifest_dir.join("Cargo.toml")).expect("read Cargo.toml");
    let deps_section = cargo_toml
        .split("[dependencies]")
        .nth(1)
        .and_then(|rest| rest.split('[').next())
        .expect("[dependencies] section");
    for line in deps_section.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let key = trimmed.split('=').next().unwrap_or("").trim();
        assert!(
            matches!(key, "mimoid" | "mimoid-hs"),
            "Cargo.toml [dependencies] permits only zero-dep `mimoid` / `mimoid-hs`, found:\n{deps_section}"
        );
    }

    let src = "\
data Point = Point { x :: Int, y :: Int }

sumPoint :: Point -> List Int -> Int
sumPoint p [] = p.x + p.y
sumPoint p (h : _) = assume (h > 0) in (p.x + h)

greet :: String -> Bool
greet s = (s ++ \"!\") == \"hi!\"

main :: Int
main = greet \"hi\" ? sumPoint (Point { x = 10, y = 20 }) [12] : 0
";
    let mut bag = DiagnosticBag::new();
    let module = parse_module("Main.emet", src, &mut bag).expect("parse");
    assert!(!bag.has_errors(false));
    let bytes = emit_mcore_ir_from_module(
        "Main.emet",
        src,
        &module,
        &BuildConfig {
            emit: EmitKind::McoreIr,
            ..BuildConfig::default()
        },
    )
    .expect("emit_mcore_ir_from_module");
    let decoded = FrontendCoreModule::from_binary_bytes(&bytes).expect("decode emitted module");
    assert!(decoded.funcs.iter().any(|f| f.name == "main"));
    assert!(decoded.ctors.iter().any(|c| c.name == "Point"));
}

#[test]
fn adr0016_a3_formal_models_doc_updated_and_mimoid_interop_hook() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let adr_doc = fs::read_to_string(manifest_dir.join("docs/adr/0016-emit-binary-mcore-ir.md"))
        .expect("ADR 0016 doc");
    assert!(
        adr_doc.contains("Status: accepted\n") || adr_doc.contains("Status: superseded "),
        "ADR 0016 must be accepted or superseded"
    );

    let formal_doc =
        fs::read_to_string(manifest_dir.join("docs/research/formal-verification-models.md"))
            .expect("formal-verification-models.md");
    assert!(formal_doc.contains("formal/McoreIr.lean"));
    assert!(formal_doc.contains("src/compiler/mcore_ir.rs"));

    let specs_doc =
        fs::read_to_string(manifest_dir.join("docs/specifications.md")).expect("specifications.md");
    assert!(specs_doc.contains("--emit mcore-ir"));
    assert!(specs_doc.contains("MCOR"));

    let roadmap_doc = fs::read_to_string(manifest_dir.join("docs/roadmap.md")).expect("roadmap.md");
    assert!(
        !roadmap_doc.contains("ADR 0016"),
        "completed ADR 0016 item must be removed from docs/roadmap.md"
    );

    let cfg = BuildConfig {
        emit: EmitKind::McoreIr,
        ..BuildConfig::default()
    };
    let src = "\
add :: Int -> Int -> Int
add a b = a + b

pub main :: Int
main = add 20 22
";
    let mcor_bytes = compile_source_to_mcore_ir("Interop.emet", src, &cfg).expect("compile");
    assert_eq!(&mcor_bytes[0..6], b"MCOR\x02\x00");

    if let Ok(mimoid_bin) = std::env::var("MIMOID_BIN") {
        let dir = unique_temp_dir("mimoid_interop");
        let out_obj = dir.join("out.o");
        let mut child = Command::new(&mimoid_bin)
            .args([
                "compile",
                "-",
                "--input-format",
                "mcore-ir",
                "--emit",
                "obj",
                "-o",
                out_obj.to_str().expect("utf8"),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn mimoid");
        use std::io::Write;
        child
            .stdin
            .as_mut()
            .expect("stdin")
            .write_all(&mcor_bytes)
            .expect("write mcor to mimoid");
        let output = child.wait_with_output().expect("wait mimoid");
        assert!(
            output.status.success(),
            "mimoid failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(out_obj.exists(), "mimoid must produce output object");
        let _ = fs::remove_dir_all(&dir);
    }
}
