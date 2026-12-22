use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use emet::compiler::mcore_ir::{
    FrontendCoreModule, FrontendCtor, FrontendExpr, FrontendFunc, FrontendInlineHint,
    FrontendValType, MCORE_BIN_KNOWN_FLAGS_V2, MCORE_BIN_MAGIC, MCORE_IR_SCHEMA_VERSION,
    MCORE_IR_SCHEMA_VERSION_V2,
};
use emet::diagnostic::DiagnosticCode;

const EXPECTED_MIMOID_REV: &str = "d1692b9f1cffdc0eca5dbcdf45ac9b4e77c73604";

fn has_diag_code(err: &emet::diagnostic::DiagnosticBag, code: &'static str) -> bool {
    let expected = DiagnosticCode::from_static(code);
    err.resolve().iter().any(|d| d.code() == expected)
}

fn minimal_func_with_ret_type(ret_type: FrontendValType) -> FrontendCoreModule {
    FrontendCoreModule {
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
            ret_type,
            constraints: Vec::new(),
            erased_params: BTreeSet::new(),
            unique_params: BTreeSet::new(),
            assumes: Vec::new(),
            inline_hint: FrontendInlineHint::None,
            body: FrontendExpr::IntLit(0),
        }],
        origins: Vec::new(),
        cafs: Default::default(),
    }
}

#[test]
fn adr0113_i1_mimoid_6400689_revision_sync() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));

    let cargo_toml = fs::read_to_string(root.join("Cargo.toml")).expect("read Cargo.toml");
    for dep in ["mimoid =", "mimoid-hs ="] {
        let line = cargo_toml
            .lines()
            .find(|l| l.trim_start().starts_with(dep))
            .unwrap_or_else(|| panic!("Cargo.toml missing `{dep}`"));
        assert!(
            line.contains(EXPECTED_MIMOID_REV),
            "Cargo.toml `{dep}` must pin {EXPECTED_MIMOID_REV}: {line}"
        );
    }

    for lock_rel in ["Cargo.lock", "fuzz/Cargo.lock"] {
        let lock_src = fs::read_to_string(root.join(lock_rel)).expect("read lockfile");
        let mimoid_sources: Vec<&str> = lock_src
            .lines()
            .filter(|l| l.contains("mimoid.git"))
            .collect();
        assert!(
            !mimoid_sources.is_empty(),
            "{lock_rel} must reference mimoid.git"
        );
        for line in mimoid_sources {
            assert!(
                line.contains(EXPECTED_MIMOID_REV),
                "{lock_rel} must pin {EXPECTED_MIMOID_REV}: {line}"
            );
        }
    }

    for doc_rel in ["README.md", "README.ja.md", "docs/specifications.md"] {
        let doc_src = fs::read_to_string(root.join(doc_rel)).expect("read doc");
        assert!(
            doc_src.contains(EXPECTED_MIMOID_REV),
            "{doc_rel} must mention mimoid rev {EXPECTED_MIMOID_REV}"
        );
    }
}

#[test]
fn adr0113_i2_valtype_bytes_and_simd_v2_roundtrip() {
    for vt in [
        FrontendValType::Bytes,
        FrontendValType::Simd128,
        FrontendValType::Simd256,
    ] {
        let module = FrontendCoreModule {
            schema_version: MCORE_IR_SCHEMA_VERSION_V2,
            source_lang: Some("emet".to_owned()),
            ctors: vec![FrontendCtor {
                name: "BoxVal".to_owned(),
                tag: 0,
                arity: 1,
                field_names: vec!["value".to_owned()],
                field_types: vec![vt],
            }],
            builtins: Vec::new(),
            host_effects: Vec::new(),
            funcs: vec![FrontendFunc {
                name: "id_vt".to_owned(),
                is_pub: true,
                params: vec!["x".to_owned()],
                param_types: vec![vt],
                ret_type: vt,
                constraints: Vec::new(),
                erased_params: BTreeSet::new(),
                unique_params: BTreeSet::new(),
                assumes: Vec::new(),
                inline_hint: FrontendInlineHint::None,
                body: FrontendExpr::Var("x".to_owned()),
            }],
            origins: Vec::new(),
            cafs: Default::default(),
        };

        let bytes = module.to_binary_bytes().expect("encode v2 module");
        assert_eq!(&bytes[0..4], MCORE_BIN_MAGIC);
        let ver = u16::from_le_bytes([bytes[4], bytes[5]]);
        let flags = u16::from_le_bytes([bytes[6], bytes[7]]);
        assert_eq!(u32::from(ver), MCORE_IR_SCHEMA_VERSION_V2);
        assert_eq!(flags & !MCORE_BIN_KNOWN_FLAGS_V2, 0);

        let decoded = FrontendCoreModule::from_binary_bytes(&bytes).expect("decode v2 module");
        assert_eq!(decoded, module);
        assert_eq!(decoded.to_binary_bytes().expect("re-encode"), bytes);

        let mut v1_module = module.clone();
        v1_module.schema_version = MCORE_IR_SCHEMA_VERSION;
        let err = v1_module
            .validate()
            .expect_err("v1 module with v2 ValType must fail validation");
        assert!(has_diag_code(&err, "E09008"));
    }
}

#[test]
fn adr0113_i3_valtype_6_to_8_rejected_in_v1_and_tag_9_rejected() {
    for vt in [
        FrontendValType::Bytes,
        FrontendValType::Simd128,
        FrontendValType::Simd256,
    ] {
        let m = minimal_func_with_ret_type(vt);
        let mut v1_bytes = m.to_binary_bytes().expect("encode v2 module");
        v1_bytes[4] = MCORE_IR_SCHEMA_VERSION as u8;
        v1_bytes[5] = 0;
        v1_bytes[6] = 0;
        v1_bytes[7] = 0;
        let err = FrontendCoreModule::from_binary_bytes(&v1_bytes)
            .expect_err("reject ValType tag 6..=8 in schema_version = 1");
        assert!(has_diag_code(&err, "E09006"));
    }

    // Compare Scalar (tag 0) and Simd256 (tag 8) encodings to locate the ret_type tag byte,
    // then mutate it to out-of-range tag 9 in schema_version = 2.
    let bytes_scalar = minimal_func_with_ret_type(FrontendValType::Scalar)
        .to_binary_bytes()
        .expect("encode Scalar");
    let bytes_simd256 = minimal_func_with_ret_type(FrontendValType::Simd256)
        .to_binary_bytes()
        .expect("encode Simd256");
    assert_eq!(bytes_scalar.len(), bytes_simd256.len());

    let diff_positions: Vec<usize> = (8..bytes_simd256.len())
        .filter(|&i| bytes_scalar[i] != bytes_simd256[i])
        .collect();
    assert_eq!(
        diff_positions.len(),
        1,
        "expected exactly one differing byte for ret_type tag"
    );
    let tag_pos = diff_positions[0];
    assert_eq!(bytes_simd256[tag_pos], 8);

    let mut bad_tag_bytes = bytes_simd256;
    bad_tag_bytes[tag_pos] = 9;
    let err = FrontendCoreModule::from_binary_bytes(&bad_tag_bytes)
        .expect_err("reject out-of-range ValType tag 9 in schema_version = 2");
    assert!(has_diag_code(&err, "E09006"));
}

#[test]
fn adr0113_a2_lean_formal_valtype_tag_bounds() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let lean_src = fs::read_to_string(root.join("formal/McoreIr.lean")).expect("read McoreIr.lean");
    assert!(!lean_src.contains("sorry"));
    assert!(!lean_src.contains("admit"));

    assert!(
        lean_src.contains("(ver == 1 && tag ≤ 3) || (ver == 2 && tag ≤ 8)"),
        "validValTypeTag must allow tag ≤ 8 for ver == 2"
    );
    assert!(
        lean_src.contains(
            "theorem v2_valTypeTag_bounded (tag : Nat) (h : validValTypeTag 2 tag = true) : tag ≤ 8"
        ),
        "v2_valTypeTag_bounded must bound tag ≤ 8"
    );
    assert!(
        lean_src.contains("theorem invalid_v2_valTypeTag_rejected (tag : Nat) (h : 8 < tag)"),
        "invalid_v2_valTypeTag_rejected must reject 8 < tag"
    );
}
