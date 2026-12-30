use std::collections::BTreeSet;

use emet::compiler::BuildConfig;
use emet::compiler::mcore_ir::{
    FrontendCoreModule, FrontendExpr, FrontendFunc, FrontendInlineHint, FrontendPrimOp,
    FrontendValType, MCORE_BIN_FLAG_BIGINT_LITS, MCORE_BIN_FLAG_CAFS_V2,
    MCORE_BIN_FLAG_EFFECT_KEYS_V2, MCORE_BIN_FLAG_EXT_V2, MCORE_BIN_FLAG_HOST_CALL_V2,
    MCORE_BIN_FLAG_HOST_EFFECTS, MCORE_BIN_FLAG_INLINE_HINT_V2, MCORE_BIN_FLAG_LETREC,
    MCORE_BIN_FLAG_MUT_EXC_V2, MCORE_BIN_FLAG_ORIGINS_V2, MCORE_BIN_FLAG_UNIQUE_V2,
    MCORE_BIN_KNOWN_FLAGS_V2, MCORE_BIN_MAGIC, MCORE_IR_SCHEMA_VERSION, MCORE_IR_SCHEMA_VERSION_V2,
    compile_source_to_mcore_ir,
};
use emet::diagnostic::DiagnosticCode;

fn make_v2_module(
    params: Vec<&str>,
    unique_params: BTreeSet<usize>,
    inline_hint: FrontendInlineHint,
    body: FrontendExpr,
) -> FrontendCoreModule {
    let param_types = vec![FrontendValType::Unknown; params.len()];
    FrontendCoreModule {
        schema_version: MCORE_IR_SCHEMA_VERSION_V2,
        source_lang: Some("emet".to_owned()),
        ctors: Vec::new(),
        builtins: Vec::new(),
        host_effects: Vec::new(),
        funcs: vec![FrontendFunc {
            name: "f".to_owned(),
            is_pub: true,
            params: params.into_iter().map(str::to_owned).collect(),
            param_types,
            ret_type: FrontendValType::Unknown,
            constraints: Vec::new(),
            erased_params: BTreeSet::new(),
            unique_params,
            assumes: Vec::new(),
            inline_hint,
            body,
        }],
        origins: Vec::new(),
        cafs: Default::default(),
    }
}

fn has_diag_code(err: &emet::diagnostic::DiagnosticBag, code: &'static str) -> bool {
    let expected = DiagnosticCode::from_static(code);
    err.resolve().iter().any(|d| d.code() == expected)
}

#[test]
fn adr0109_i1_v2_flags_0x007f_unique_params_and_inline_hint_roundtrip_and_rejects() {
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
    // Emet ADR 0135 adds the origins (0x0100) and CAF (0x0200) tables.
    assert_eq!(MCORE_BIN_KNOWN_FLAGS_V2, 0x07FF);

    // 1. unique_params = {0} and inline_hint = Always encode with flags = 0x0060 and roundtrip.
    let mut unique = BTreeSet::new();
    unique.insert(0);
    let m = make_v2_module(
        vec!["x", "y"],
        unique,
        FrontendInlineHint::Always,
        FrontendExpr::Var("x".to_owned()),
    );
    let bytes = m.to_binary_bytes().expect("encode unique+inline_hint");
    assert_eq!(&bytes[0..4], MCORE_BIN_MAGIC);
    let ver = u16::from_le_bytes([bytes[4], bytes[5]]);
    let flags = u16::from_le_bytes([bytes[6], bytes[7]]);
    assert_eq!(u32::from(ver), MCORE_IR_SCHEMA_VERSION_V2);
    assert_eq!(
        flags,
        MCORE_BIN_FLAG_UNIQUE_V2 | MCORE_BIN_FLAG_INLINE_HINT_V2
    );
    assert_eq!(flags, 0x0060);

    let decoded = FrontendCoreModule::from_binary_bytes(&bytes).expect("decode unique+inline_hint");
    assert_eq!(decoded, m);
    assert_eq!(decoded.to_binary_bytes().expect("re-encode"), bytes);

    // Also verify all FrontendInlineHint variants roundtrip cleanly.
    for hint in [
        FrontendInlineHint::None,
        FrontendInlineHint::Inlinable,
        FrontendInlineHint::Always,
        FrontendInlineHint::Never,
    ] {
        let mut mh = make_v2_module(
            vec!["x"],
            BTreeSet::new(),
            hint,
            FrontendExpr::Var("x".to_owned()),
        );
        if hint == FrontendInlineHint::None {
            mh.schema_version = MCORE_IR_SCHEMA_VERSION;
        }
        let b = mh.to_binary_bytes().expect("encode inline hint variant");
        let dec = FrontendCoreModule::from_binary_bytes(&b).expect("decode inline hint variant");
        assert_eq!(dec, mh);
    }

    // 2. Unknown v2 flag 0x0800 rejected with E09004.
    let mut bad_flag = bytes.clone();
    bad_flag[6] = 0x00;
    bad_flag[7] = 0x08;
    let err_flag = FrontendCoreModule::from_binary_bytes(&bad_flag).expect_err("reject 0x0800");
    assert!(has_diag_code(&err_flag, "E09004"));

    // 3. Invalid inline_hint tag 4 rejected with E09006.
    // Build a module with only MCORE_BIN_FLAG_INLINE_HINT_V2 (0x0040) so the last byte before
    // assumes_len (0) and body (Var("x")) is the 1-byte inline_hint tag; instead, construct a minimal
    // 0-param function with IntLit(0) body: after erased_params(0), comes inline_hint(u8), assumes_len(0), IntLit(tag=0, 0).
    let hint_only = make_v2_module(
        vec![],
        BTreeSet::new(),
        FrontendInlineHint::Always,
        FrontendExpr::IntLit(0),
    );
    let mut bad_hint = hint_only.to_binary_bytes().expect("encode hint_only");
    // Layout tail for IntLit(0): [inline_hint=2, assumes_len=0, expr_tag=0(IntLit), zigzag(0)=0]
    let hint_pos = bad_hint.len() - 4;
    assert_eq!(bad_hint[hint_pos], 2);
    bad_hint[hint_pos] = 4;
    let err_hint = FrontendCoreModule::from_binary_bytes(&bad_hint).expect_err("reject tag 4");
    assert!(has_diag_code(&err_hint, "E09006"));

    // 4. Out-of-bounds unique_params index rejected with E09008.
    let mut oob_unique = BTreeSet::new();
    oob_unique.insert(1);
    let bad_unique = make_v2_module(
        vec!["x"],
        oob_unique,
        FrontendInlineHint::None,
        FrontendExpr::Var("x".to_owned()),
    );
    let err_unique = bad_unique.validate().expect_err("reject oob unique_params");
    assert!(has_diag_code(&err_unique, "E09008"));
}

#[test]
fn adr0109_i2_primop_59_to_65_v2_roundtrip_and_v1_rejection() {
    let ext_ops = [
        FrontendPrimOp::ExactIsSmall,
        FrontendPrimOp::ExactSmallVal,
        FrontendPrimOp::ExactFromSmall,
    ];
    for op in ext_ops {
        let m = make_v2_module(
            vec!["x"],
            BTreeSet::new(),
            FrontendInlineHint::None,
            FrontendExpr::Prim {
                op,
                args: vec![FrontendExpr::Var("x".to_owned())],
            },
        );
        let bytes = m.to_binary_bytes().expect("encode ext primop");
        let flags = u16::from_le_bytes([bytes[6], bytes[7]]);
        assert_eq!(flags & MCORE_BIN_FLAG_EXT_V2, MCORE_BIN_FLAG_EXT_V2);
        assert_eq!(flags & MCORE_BIN_FLAG_MUT_EXC_V2, 0);
        let dec = FrontendCoreModule::from_binary_bytes(&bytes).expect("decode ext primop");
        assert_eq!(dec, m);
    }

    let mut_ops = [
        FrontendPrimOp::BytesCopy,
        FrontendPrimOp::BytesGetU32,
        FrontendPrimOp::BytesSetU32,
        FrontendPrimOp::BytesFill,
    ];
    for op in mut_ops {
        let m = make_v2_module(
            vec!["x"],
            BTreeSet::new(),
            FrontendInlineHint::None,
            FrontendExpr::Prim {
                op,
                args: vec![FrontendExpr::Var("x".to_owned())],
            },
        );
        let bytes = m.to_binary_bytes().expect("encode mut_exc primop");
        let flags = u16::from_le_bytes([bytes[6], bytes[7]]);
        assert_eq!(flags & MCORE_BIN_FLAG_MUT_EXC_V2, MCORE_BIN_FLAG_MUT_EXC_V2);
        assert_eq!(flags & MCORE_BIN_FLAG_EXT_V2, 0);
        let dec = FrontendCoreModule::from_binary_bytes(&bytes).expect("decode mut_exc primop");
        assert_eq!(dec, m);
    }

    // Mutate header to schema_version = 1, flags = 0 on a PrimOp(59) payload -> E09006.
    let m59 = make_v2_module(
        vec!["x"],
        BTreeSet::new(),
        FrontendInlineHint::None,
        FrontendExpr::Prim {
            op: FrontendPrimOp::ExactIsSmall,
            args: vec![FrontendExpr::Var("x".to_owned())],
        },
    );
    let mut v1_bytes = m59.to_binary_bytes().expect("encode ExactIsSmall");
    v1_bytes[4] = MCORE_IR_SCHEMA_VERSION as u8;
    v1_bytes[5] = 0;
    v1_bytes[6] = 0;
    v1_bytes[7] = 0;
    let err_v1 =
        FrontendCoreModule::from_binary_bytes(&v1_bytes).expect_err("reject PrimOp 59 in v1");
    assert!(has_diag_code(&err_v1, "E09006"));
}

#[test]
fn adr0109_i3_emet_lowering_defaults_and_mcore_ir_preserves_v2_hints_and_primops() {
    // Emet lowering sets unique_params = empty and inline_hint = None, keeping v1 for simple modules.
    let bytes = compile_source_to_mcore_ir(
        "Simple.emet",
        "pub main :: Bool\nmain = True\n",
        &BuildConfig::default(),
    )
    .expect("compile Simple.emet");
    let parsed = FrontendCoreModule::from_binary_bytes(&bytes).expect("parse Simple.emet");
    assert_eq!(parsed.schema_version, MCORE_IR_SCHEMA_VERSION);
    for f in &parsed.funcs {
        assert!(f.unique_params.is_empty());
        assert_eq!(f.inline_hint, FrontendInlineHint::None);
    }

    // A module carrying unique_params, inline_hint (Inlinable), and PrimOp 59..=65 survives
    // from_binary_bytes -> to_binary_bytes -> from_binary_bytes without loss.
    let mut unique = BTreeSet::new();
    unique.insert(0);
    let rich = make_v2_module(
        vec!["x"],
        unique.clone(),
        FrontendInlineHint::Inlinable,
        FrontendExpr::Prim {
            op: FrontendPrimOp::BytesGetU32,
            args: vec![FrontendExpr::Prim {
                op: FrontendPrimOp::ExactSmallVal,
                args: vec![FrontendExpr::Var("x".to_owned())],
            }],
        },
    );
    let rich_bytes = rich.to_binary_bytes().expect("encode rich v2");
    let flags = u16::from_le_bytes([rich_bytes[6], rich_bytes[7]]);
    assert_eq!(
        flags,
        MCORE_BIN_FLAG_EXT_V2
            | MCORE_BIN_FLAG_MUT_EXC_V2
            | MCORE_BIN_FLAG_UNIQUE_V2
            | MCORE_BIN_FLAG_INLINE_HINT_V2
    );
    let rt = FrontendCoreModule::from_binary_bytes(&rich_bytes).expect("decode rich v2");
    assert_eq!(rt.funcs[0].unique_params, unique);
    assert_eq!(rt.funcs[0].inline_hint, FrontendInlineHint::Inlinable);
    assert_eq!(rt, rich);
}
