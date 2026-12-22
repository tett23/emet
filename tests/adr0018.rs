use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use emet::cbor::{CborError, DEFAULT_MAX_CBOR_DEPTH, parse_cbor, parse_cbor_with_depth};
use emet::check::check_module;
use emet::diagnostic::{DiagnosticBag, DiagnosticCode};
use emet::eval::{EvalConfig, Value, eval_function};
use emet::explain::{DiagnosticRegistry, run_explain};
use emet::json::{JsonValue, parse_json};
use emet::numeric::BigInt;
use emet::peg_json::{
    AstValue, CstElementType, PegHsConfig, PegPayloadFormat, decode_peg_auto, decode_peg_cbor,
    decode_peg_json, detect_peg_payload_format, parse_peg_hs_flag, peg_ast_to_module,
    resolve_peg_hs_bin, run_peg_hs_parse_cbor,
};
use emet::testing::doc::extract_doctests_from_cst;

static NEXT_TMP_ID: AtomicU64 = AtomicU64::new(0);

fn unique_temp_dir(prefix: &str) -> PathBuf {
    let id = NEXT_TMP_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "emet_adr0018_{prefix}_{}_{}",
        std::process::id(),
        id
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn encode_head(out: &mut Vec<u8>, major: u8, n: u64) {
    let m = major << 5;
    if n < 24 {
        out.push(m | (n as u8));
    } else if n <= 0xff {
        out.push(m | 24);
        out.push(n as u8);
    } else if n <= 0xffff {
        out.push(m | 25);
        out.extend_from_slice(&(n as u16).to_be_bytes());
    } else if n <= 0xffff_ffff {
        out.push(m | 26);
        out.extend_from_slice(&(n as u32).to_be_bytes());
    } else {
        out.push(m | 27);
        out.extend_from_slice(&n.to_be_bytes());
    }
}

fn encode_cbor_str(out: &mut Vec<u8>, s: &str) {
    encode_head(out, 3, s.len() as u64);
    out.extend_from_slice(s.as_bytes());
}

fn encode_test_cbor(val: &JsonValue) -> Vec<u8> {
    let mut out = Vec::new();
    write_test_cbor(&mut out, val);
    out
}

fn write_test_cbor(out: &mut Vec<u8>, val: &JsonValue) {
    match val {
        JsonValue::Null => out.push(0xf6),
        JsonValue::Bool(false) => out.push(0xf4),
        JsonValue::Bool(true) => out.push(0xf5),
        JsonValue::Number(s) => {
            if let Ok(u) = s.parse::<u64>() {
                encode_head(out, 0, u);
            } else {
                let i = s.parse::<i64>().expect("integer JsonValue");
                let arg = (-1_i128 - i128::from(i)) as u64;
                encode_head(out, 1, arg);
            }
        }
        JsonValue::String(s) => encode_cbor_str(out, s),
        JsonValue::Array(items) => {
            encode_head(out, 4, items.len() as u64);
            for item in items {
                write_test_cbor(out, item);
            }
        }
        JsonValue::Object(members) => {
            encode_head(out, 5, members.len() as u64);
            for (k, v) in members {
                encode_cbor_str(out, k);
                write_test_cbor(out, v);
            }
        }
    }
}

fn sample_peg_json_str() -> &'static str {
    r#"{
  "cst": {
    "type": "rule",
    "kind": "Module",
    "label": null,
    "range": {
      "start": { "offset": 0, "line": 1, "column": 1 },
      "end": { "offset": 42, "line": 3, "column": 12 }
    },
    "children": [
      {
        "type": "token",
        "kind": "Comment",
        "label": null,
        "range": {
          "start": { "offset": 0, "line": 1, "column": 1 },
          "end": { "offset": 12, "line": 1, "column": 13 }
        },
        "text": "-- >>> 1 + 2"
      },
      {
        "type": "token",
        "kind": "Comment",
        "label": null,
        "range": {
          "start": { "offset": 13, "line": 2, "column": 1 },
          "end": { "offset": 17, "line": 2, "column": 5 }
        },
        "text": "-- 3"
      }
    ]
  },
  "ast": {
    "type": "Module",
    "constructor": "Module",
    "fields": [[
      {
        "type": "Decl",
        "constructor": "TypeSigDecl",
        "fields": ["main", { "type": "Type", "constructor": "TyCon", "fields": ["Int"] }]
      },
      {
        "type": "Decl",
        "constructor": "FunEqDecl",
        "fields": [
          "main",
          [],
          {
            "type": "Expr",
            "constructor": "ExprBinOp",
            "fields": [
              "+",
              { "type": "Expr", "constructor": "ExprNat", "fields": ["40"] },
              { "type": "Expr", "constructor": "ExprNat", "fields": ["2"] }
            ]
          },
          []
        ]
      }
    ]]
  },
  "errors": []
}"#
}

#[test]
fn adr0018_i1_peg_hs_cbor_and_json_decode_to_identical_peg_parse_output() {
    // Peg.Runtime.Cbor doctest vector: {"a": [1, null]}
    let doctest_cbor = b"\xa1\x61\x61\x82\x01\xf6";
    let decoded = parse_cbor(doctest_cbor).expect("parse doctest CBOR");
    let expected_json = parse_json(r#"{"a":[1,null]}"#).expect("parse doctest JSON");
    assert_eq!(decoded, expected_json);

    // Map key order preservation (`z` before `a`) and booleans / negative ints
    let ordered_json = parse_json(r#"{"z":true,"a":[false,-1000,0,null,"日本語"]}"#).unwrap();
    let ordered_cbor = encode_test_cbor(&ordered_json);
    assert_eq!(parse_cbor(&ordered_cbor).unwrap(), ordered_json);

    // Full { cst, ast, errors } PegParseOutput equivalence between JSON and CBOR
    let json_str = sample_peg_json_str();
    let json_val = parse_json(json_str).expect("sample JSON");
    let cbor_bytes = encode_test_cbor(&json_val);

    let from_json = decode_peg_json(json_str).expect("decode_peg_json");
    let from_cbor = decode_peg_cbor(&cbor_bytes).expect("decode_peg_cbor");
    assert_eq!(from_cbor, from_json);
    assert_eq!(
        detect_peg_payload_format(json_str.as_bytes()),
        PegPayloadFormat::Json
    );
    assert_eq!(
        detect_peg_payload_format(&cbor_bytes),
        PegPayloadFormat::Cbor
    );
    assert_eq!(decode_peg_auto(json_str.as_bytes()).unwrap(), from_json);
    assert_eq!(decode_peg_auto(&cbor_bytes).unwrap(), from_cbor);
    assert!(matches!(from_cbor.ast, Some(AstValue::Node { .. })));
}

#[test]
fn adr0018_i2_non_shortest_indefinite_float_trailing_and_depth_257_rejected_with_e01014() {
    let invalid_cases: Vec<(&str, Vec<u8>)> = vec![
        ("empty input", vec![]),
        ("non-shortest u8 for 0", vec![0x18, 0x00]),
        ("non-shortest u8 for 5", vec![0x18, 0x05]),
        ("non-shortest u8 for 23", vec![0x18, 0x17]),
        ("non-shortest u16 for 255", vec![0x19, 0x00, 0xff]),
        (
            "non-shortest u32 for 65535",
            vec![0x1a, 0x00, 0x00, 0xff, 0xff],
        ),
        (
            "non-shortest u64 for u32::MAX",
            vec![0x1b, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff],
        ),
        ("non-shortest negative -1", vec![0x38, 0x00]),
        ("non-shortest string length", vec![0x78, 0x01, b'a']),
        ("non-shortest array length", vec![0x98, 0x00]),
        ("non-shortest map length", vec![0xb8, 0x00]),
        (
            "negative int i64 overflow (-2^63 - 1)",
            vec![0x3b, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
        ),
        ("indefinite byte string", vec![0x5f, 0xff]),
        ("indefinite text string", vec![0x7f, 0xff]),
        ("indefinite array", vec![0x9f, 0xff]),
        ("indefinite map", vec![0xbf, 0xff]),
        ("byte string (major 2)", vec![0x41, 0x01]),
        ("tag (major 6)", vec![0xc1, 0x00]),
        ("half float 0xf9", vec![0xf9, 0x00, 0x00]),
        ("float32 0xfa", vec![0xfa, 0x00, 0x00, 0x00, 0x00]),
        (
            "float64 0xfb",
            vec![0xfb, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
        ),
        ("simple(19) 0xf3", vec![0xf3]),
        ("simple(23) undefined 0xf7", vec![0xf7]),
        ("extended simple(20) 0xf8 0x14", vec![0xf8, 0x14]),
        ("extended simple(32) 0xf8 0x20", vec![0xf8, 0x20]),
        ("reserved info 28", vec![0x1c]),
        ("reserved info 29", vec![0x1d]),
        ("reserved info 30", vec![0x1e]),
        ("reserved simple 28", vec![0xfc]),
        ("non-string map key", vec![0xa1, 0x00, 0x01]),
        ("invalid UTF-8 text", vec![0x62, 0xff, 0xfe]),
        ("invalid UTF-8 map key", vec![0xa1, 0x62, 0xff, 0xfe, 0x01]),
        ("truncated u8 arg", vec![0x18]),
        ("truncated text string", vec![0x63, b'a', b'b']),
        ("truncated array", vec![0x82, 0x01]),
        ("truncated map value", vec![0xa1, 0x61, b'a']),
        ("trailing byte after zero", vec![0x00, 0x00]),
        (
            "trailing byte after map",
            vec![0xa1, 0x61, b'a', 0x01, 0xff],
        ),
    ];

    for (label, bytes) in invalid_cases {
        let raw_err: Result<JsonValue, CborError> = parse_cbor(&bytes);
        assert!(raw_err.is_err(), "parse_cbor must reject {label}");

        let bag =
            decode_peg_cbor(&bytes).expect_err(&format!("decode_peg_cbor must reject {label}"));
        let diags = bag.resolve();
        assert_eq!(diags.len(), 1, "expected 1 diag for {label}");
        assert_eq!(
            diags[0].code(),
            DiagnosticCode::from_static("E01014"),
            "expected E01014 for {label}"
        );
    }

    // Nesting depth boundary: 256 succeeds in parse_cbor, 257 fails with E01014.
    let mut depth_256 = vec![0x81; DEFAULT_MAX_CBOR_DEPTH];
    depth_256.push(0x00);
    assert!(
        parse_cbor_with_depth(&depth_256, DEFAULT_MAX_CBOR_DEPTH).is_ok(),
        "depth 256 must be accepted"
    );

    let mut depth_257 = vec![0x81; DEFAULT_MAX_CBOR_DEPTH + 1];
    depth_257.push(0x00);
    assert!(
        parse_cbor(&depth_257).is_err(),
        "depth 257 must be rejected"
    );
    // peg-hs parse results are decoded without a depth limit (Emet ADR 0068); see
    // `adr0068_peg_hs_result_deeper_than_256_is_accepted` in tests/adr0068.rs.

    // Valid CBOR that violates peg-hs { cst, ast, errors } schema -> E01014.
    let bad_schema =
        encode_test_cbor(&parse_json(r#"{"cst":123,"ast":null,"errors":[]}"#).unwrap());
    let schema_bag = decode_peg_cbor(&bad_schema).expect_err("bad schema must fail");
    assert_eq!(
        schema_bag.resolve()[0].code(),
        DiagnosticCode::from_static("E01014")
    );
}

#[test]
fn adr0018_i3_adr0108_partial_error_cst_and_null_ast_cbor_decoded_and_doctest_extracted() {
    // tett23/peg-hs ADR 0108: start rule succeeds then trailing garbage produces
    // `ERROR` node as the last child under root `rule`, with `ast: null` and `errors` non-empty.
    let partial_json_str = r#"{
  "cst": {
    "type": "rule",
    "kind": "Module",
    "label": null,
    "range": {
      "start": { "offset": 0, "line": 1, "column": 1 },
      "end": { "offset": 21, "line": 3, "column": 4 }
    },
    "children": [
      {
        "type": "token",
        "kind": "Comment",
        "label": null,
        "range": {
          "start": { "offset": 0, "line": 1, "column": 1 },
          "end": { "offset": 12, "line": 1, "column": 13 }
        },
        "text": "-- >>> 1 + 2"
      },
      {
        "type": "token",
        "kind": "Comment",
        "label": null,
        "range": {
          "start": { "offset": 13, "line": 2, "column": 1 },
          "end": { "offset": 17, "line": 2, "column": 5 }
        },
        "text": "-- 3"
      },
      {
        "type": "error",
        "kind": "ERROR",
        "label": null,
        "range": {
          "start": { "offset": 18, "line": 3, "column": 1 },
          "end": { "offset": 21, "line": 3, "column": 4 }
        },
        "children": [
          {
            "type": "token",
            "kind": "ERROR",
            "label": null,
            "range": {
              "start": { "offset": 18, "line": 3, "column": 1 },
              "end": { "offset": 21, "line": 3, "column": 4 }
            },
            "text": "???"
          }
        ]
      }
    ]
  },
  "ast": null,
  "errors": [
    {
      "range": {
        "start": { "offset": 18, "line": 3, "column": 1 },
        "end": { "offset": 21, "line": 3, "column": 4 }
      },
      "label": null,
      "message": "unexpected trailing input",
      "expected": [{ "kind": "end", "text": null }],
      "rendered": "3:1: unexpected trailing input"
    }
  ]
}"#;
    let partial_cbor = encode_test_cbor(&parse_json(partial_json_str).unwrap());
    let decoded_cbor = decode_peg_cbor(&partial_cbor).expect("partial error CBOR decodes");
    let decoded_json = decode_peg_json(partial_json_str).expect("partial error JSON decodes");
    assert_eq!(decoded_cbor, decoded_json);
    assert_eq!(decoded_cbor.cst.node_type, CstElementType::Rule);
    assert_eq!(decoded_cbor.cst.kind, "Module");
    assert_eq!(
        decoded_cbor.cst.children.last().map(|c| c.node_type),
        Some(CstElementType::Error)
    );
    assert!(decoded_cbor.ast.is_none());
    assert_eq!(decoded_cbor.errors.len(), 1);

    let source = "-- >>> 1 + 2\n-- 3\n???";
    let doctests = extract_doctests_from_cst("Partial.emet", source, &decoded_cbor.cst);
    assert_eq!(doctests.len(), 1);
    assert_eq!(doctests[0].input_expr, "1 + 2");
    assert_eq!(doctests[0].expected_lines, vec!["3".to_owned()]);

    let mut bag = DiagnosticBag::new();
    assert!(peg_ast_to_module("Partial.emet", &decoded_cbor, &mut bag).is_none());
    let diags = bag.resolve();
    assert_eq!(diags.len(), 1);
    assert_eq!(diags[0].code(), DiagnosticCode::from_static("E01009"));
    assert_eq!(diags[0].span().line, 3);
    assert_eq!(diags[0].span().column, 1);

    // Also verify root-level ERROR (start rule fails as a whole per ADR 0108).
    let root_err_json = r#"{
  "cst": {
    "type": "error",
    "kind": "ERROR",
    "label": null,
    "range": {
      "start": { "offset": 0, "line": 1, "column": 1 },
      "end": { "offset": 3, "line": 1, "column": 4 }
    },
    "children": []
  },
  "ast": null,
  "errors": [
    {
      "range": {
        "start": { "offset": 0, "line": 1, "column": 1 },
        "end": { "offset": 3, "line": 1, "column": 4 }
      },
      "label": null,
      "message": null,
      "expected": [{ "kind": "any", "text": null }],
      "rendered": "1:1: syntax error"
    }
  ]
}"#;
    let root_err_cbor = encode_test_cbor(&parse_json(root_err_json).unwrap());
    let root_decoded = decode_peg_cbor(&root_err_cbor).expect("root error CBOR decodes");
    assert_eq!(root_decoded.cst.node_type, CstElementType::Error);
    assert_eq!(root_decoded.cst.kind, "ERROR");
}

#[test]
fn adr0018_i4_lean4_cbor_model_proves_shortest_encoding_and_depth_bound_without_sorry() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let lean_path = manifest_dir.join("formal/Cbor.lean");
    let lean_src = fs::read_to_string(&lean_path).expect("formal/Cbor.lean must exist");

    assert!(!lean_src.contains("sorry"), "forbidden sorry in Lean model");
    assert!(!lean_src.contains("admit"), "forbidden admit in Lean model");

    for expected in [
        "encodeHead",
        "decodeHead",
        "decodeHead_encodeHead_roundtrip",
        "maxCborDepth",
        "256",
        "decodeCborFuel",
        "theorem",
    ] {
        assert!(
            lean_src.contains(expected),
            "formal/Cbor.lean missing `{expected}`"
        );
    }
}

#[test]
fn adr0018_a1_rfc8949_boundary_vectors_and_e01014_explain_one_to_one() {
    // Unsigned integer boundaries from peg-hs ADR 0107
    let uint_vectors: &[(u64, &[u8])] = &[
        (0, &[0x00]),
        (23, &[0x17]),
        (24, &[0x18, 0x18]),
        (255, &[0x18, 0xff]),
        (256, &[0x19, 0x01, 0x00]),
        (65535, &[0x19, 0xff, 0xff]),
        (65536, &[0x1a, 0x00, 0x01, 0x00, 0x00]),
        (4_294_967_295, &[0x1a, 0xff, 0xff, 0xff, 0xff]),
        (
            4_294_967_296,
            &[0x1b, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00],
        ),
        (
            9_223_372_036_854_775_807,
            &[0x1b, 0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff],
        ),
        (
            u64::MAX,
            &[0x1b, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff],
        ),
    ];
    for &(n, bytes) in uint_vectors {
        let v = parse_cbor(bytes).unwrap_or_else(|e| panic!("uint {n} failed: {e}"));
        assert_eq!(v.as_u64(), Some(n), "uint {n}");
    }

    // Negative integer boundaries from peg-hs ADR 0107
    let int_vectors: &[(i64, &[u8])] = &[
        (-1, &[0x20]),
        (-24, &[0x37]),
        (-25, &[0x38, 0x18]),
        (-256, &[0x38, 0xff]),
        (-257, &[0x39, 0x01, 0x00]),
        (-65536, &[0x39, 0xff, 0xff]),
        (-65537, &[0x3a, 0x00, 0x01, 0x00, 0x00]),
        (-4_294_967_296, &[0x3a, 0xff, 0xff, 0xff, 0xff]),
        (
            -4_294_967_297,
            &[0x3b, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00],
        ),
        (
            i64::MIN,
            &[0x3b, 0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff],
        ),
    ];
    for &(n, bytes) in int_vectors {
        let v = parse_cbor(bytes).unwrap_or_else(|e| panic!("int {n} failed: {e}"));
        assert_eq!(v.as_i64(), Some(n), "int {n}");
    }

    // Text string boundaries (0, 1, 23, 24, 255, 256, 24-byte UTF-8 "あ" * 8)
    let str_23 = "a".repeat(23);
    let str_24 = "b".repeat(24);
    let str_255 = "c".repeat(255);
    let str_256 = "d".repeat(256);
    let str_utf8_24 = "あ".repeat(8);
    assert_eq!(str_utf8_24.len(), 24);
    for (s, expected_prefix) in [
        ("", &[0x60][..]),
        ("a", &[0x61][..]),
        (str_23.as_str(), &[0x77][..]),
        (str_24.as_str(), &[0x78, 0x18][..]),
        (str_255.as_str(), &[0x78, 0xff][..]),
        (str_256.as_str(), &[0x79, 0x01, 0x00][..]),
        (str_utf8_24.as_str(), &[0x78, 0x18][..]),
    ] {
        let mut bytes = expected_prefix.to_vec();
        bytes.extend_from_slice(s.as_bytes());
        assert_eq!(
            parse_cbor(&bytes).expect("str").as_str(),
            Some(s),
            "len={}",
            s.len()
        );
    }

    // Array and Map lengths 0, 23, 24 + simple values 0xf4/0xf5/0xf6
    for len in [0usize, 23, 24] {
        let arr_val = JsonValue::Array(vec![JsonValue::Null; len]);
        let arr_bytes = encode_test_cbor(&arr_val);
        assert_eq!(parse_cbor(&arr_bytes).unwrap(), arr_val);

        let map_val = JsonValue::Object(
            (0..len)
                .map(|i| (format!("k{i}"), JsonValue::Bool(i % 2 == 0)))
                .collect(),
        );
        let map_bytes = encode_test_cbor(&map_val);
        assert_eq!(parse_cbor(&map_bytes).unwrap(), map_val);
    }
    assert_eq!(parse_cbor(&[0xf4]).unwrap(), JsonValue::Bool(false));
    assert_eq!(parse_cbor(&[0xf5]).unwrap(), JsonValue::Bool(true));
    assert_eq!(parse_cbor(&[0xf6]).unwrap(), JsonValue::Null);

    // Explain 1-to-1 check for E01014
    let registry = DiagnosticRegistry::builtin();
    let e14 = registry
        .get(DiagnosticCode::from_static("E01014"))
        .expect("E01014 registered");
    assert!(e14.title.contains("CBOR"));
    let e12 = registry
        .get(DiagnosticCode::from_static("E01012"))
        .expect("E01012 registered");
    assert_ne!(e14.cause, e12.cause);
    let outcome = run_explain(registry, &["E01014".to_owned()]);
    assert_eq!(outcome.exit_code, 0);
    assert!(outcome.stdout.contains("E01014:"));
    assert!(outcome.stdout.contains("--format cbor"));
}

#[cfg(unix)]
fn write_executable_script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, body).expect("write script");
    let mut perms = fs::metadata(path).expect("metadata").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).expect("chmod");
}

#[test]
fn adr0018_a2_external_peg_hs_format_cbor_and_ast_to_module_integration() {
    let dir = unique_temp_dir("mock_cli");
    let grammar_path = dir.join("Emet.hpeg");
    let input_path = dir.join("Main.emet");
    let cbor_fixture_path = dir.join("fixture.cbor");
    fs::write(&grammar_path, "Module <- 'main'\n").expect("write grammar");
    fs::write(
        &input_path,
        "-- >>> 1 + 2\n-- 3\nmain :: Int\nmain = 40 + 2\n",
    )
    .expect("write input");

    let cbor_bytes = encode_test_cbor(&parse_json(sample_peg_json_str()).unwrap());
    fs::write(&cbor_fixture_path, &cbor_bytes).expect("write cbor fixture");

    #[cfg(unix)]
    {
        let ok_script = dir.join("mock-peg-hs.sh");
        let script_body = format!(
            "#!/bin/sh\nif [ \"$1\" = \"parse\" ] && [ \"$2\" = \"--format\" ] && [ \"$3\" = \"cbor\" ] && [ \"$4\" = \"--interpret\" ]; then\n  cat \"{}\"\n  exit 0\nfi\necho \"unexpected args: $*\" >&2\nexit 2\n",
            cbor_fixture_path.display()
        );
        write_executable_script(&ok_script, &script_body);

        let resolved = resolve_peg_hs_bin(Some(&ok_script)).expect("resolve explicit mock");
        assert_eq!(resolved, ok_script);

        let (parsed_cfg, rest_args) = parse_peg_hs_flag(&[
            "--peg-hs".to_owned(),
            ok_script.display().to_string(),
            "Main.emet".to_owned(),
        ])
        .expect("parse --peg-hs flag");
        assert_eq!(parsed_cfg.peg_hs_path.as_deref(), Some(ok_script.as_path()));
        assert_eq!(rest_args, vec!["Main.emet".to_owned()]);

        let cfg = PegHsConfig {
            peg_hs_path: Some(ok_script),
            interpret: true,
            entry: None,
            ghc_args: Vec::new(),
            ..PegHsConfig::default()
        };
        let peg_out = run_peg_hs_parse_cbor(&grammar_path, &input_path, &cfg)
            .expect("mock peg-hs parse --format cbor");

        let mut bag = DiagnosticBag::new();
        let module = peg_ast_to_module("Main.emet", &peg_out, &mut bag).expect("peg_ast_to_module");
        check_module("Main.emet", "", &module, &mut bag);
        assert!(!bag.has_errors(false), "diagnostics: {:?}", bag.resolve());

        let eval = eval_function(&module, "main", vec![], &EvalConfig::default()).expect("eval");
        assert_eq!(eval.value, Value::Int(BigInt::from_i64(42)));

        // Recovery case: exit code 1 while emitting valid CBOR to stdout still decodes PegParseOutput.
        let recover_cbor_path = dir.join("recover.cbor");
        let recover_json = r#"{
  "cst": {
    "type": "error",
    "kind": "ERROR",
    "label": null,
    "range": { "start": { "offset": 0, "line": 1, "column": 1 }, "end": { "offset": 3, "line": 1, "column": 4 } },
    "children": []
  },
  "ast": null,
  "errors": [{
    "range": { "start": { "offset": 0, "line": 1, "column": 1 }, "end": { "offset": 3, "line": 1, "column": 4 } },
    "label": null,
    "message": "parse error",
    "expected": [],
    "rendered": "1:1: parse error"
  }]
}"#;
        fs::write(
            &recover_cbor_path,
            encode_test_cbor(&parse_json(recover_json).unwrap()),
        )
        .expect("write recover cbor");
        let recover_script = dir.join("mock-peg-hs-recover.sh");
        write_executable_script(
            &recover_script,
            &format!(
                "#!/bin/sh\ncat \"{}\"\nexit 1\n",
                recover_cbor_path.display()
            ),
        );
        let recover_cfg = PegHsConfig {
            peg_hs_path: Some(recover_script),
            ..PegHsConfig::default()
        };
        let recover_out = run_peg_hs_parse_cbor(&grammar_path, &input_path, &recover_cfg)
            .expect("recovering exit 1 with CBOR stdout should decode");
        assert_eq!(recover_out.errors.len(), 1);
        assert!(recover_out.ast.is_none());

        // Failure case: non-zero exit with empty stdout propagates stderr as E01014.
        let fail_script = dir.join("mock-peg-hs-fail.sh");
        write_executable_script(
            &fail_script,
            "#!/bin/sh\necho \"peg-hs: missing grammar file\" >&2\nexit 1\n",
        );
        let fail_cfg = PegHsConfig {
            peg_hs_path: Some(fail_script),
            ..PegHsConfig::default()
        };
        let err_bag = run_peg_hs_parse_cbor(&grammar_path, &input_path, &fail_cfg)
            .expect_err("failing mock must return E01014");
        let diags = err_bag.resolve();
        assert_eq!(diags[0].code(), DiagnosticCode::from_static("E01014"));
        assert!(
            diags[0].message().contains("missing grammar file"),
            "stderr must propagate: {}",
            diags[0].message()
        );
    }

    // Missing explicit binary path -> E01014.
    let missing_cfg = PegHsConfig {
        peg_hs_path: Some(dir.join("does-not-exist-peg-hs")),
        ..PegHsConfig::default()
    };
    let missing_err = run_peg_hs_parse_cbor(&grammar_path, &input_path, &missing_cfg)
        .expect_err("missing bin returns E01014");
    assert_eq!(
        missing_err.resolve()[0].code(),
        DiagnosticCode::from_static("E01014")
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0018_a3_formal_models_doc_updated_and_peg_hs_rc8_interop_hook() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let adr_doc =
        fs::read_to_string(manifest_dir.join("docs/adr/0018-peg-hs-rc8-cbor-cst-ast-decoding.md"))
            .expect("ADR 0018 doc");
    assert!(
        adr_doc.contains("Status: accepted\n") || adr_doc.contains("Status: superseded "),
        "ADR 0018 must be accepted or superseded"
    );

    let specs_doc =
        fs::read_to_string(manifest_dir.join("docs/specifications.md")).expect("specifications.md");
    assert!(specs_doc.contains("ADR 0018"));
    assert!(specs_doc.contains("--format cbor"));
    assert!(!specs_doc.contains("0018-peg-hs-rc8-cbor-cst-ast-decoding.md)（`accepted-pending`）"));

    let roadmap_doc = fs::read_to_string(manifest_dir.join("docs/roadmap.md")).expect("roadmap.md");
    assert!(
        !roadmap_doc.contains("ADR 0018"),
        "completed ADR 0018 item must be removed from docs/roadmap.md"
    );

    let formal_doc =
        fs::read_to_string(manifest_dir.join("docs/research/formal-verification-models.md"))
            .expect("formal-verification-models.md");
    assert!(formal_doc.contains("formal/Cbor.lean"));
    assert!(formal_doc.contains("src/cbor.rs"));

    if let Ok(peg_hs_bin) = std::env::var("PEG_HS_BIN") {
        let dir = unique_temp_dir("real_peg_hs");
        let grammar = dir.join("Expr.hpeg");
        let input = dir.join("input.txt");
        fs::write(
            &grammar,
            "%module Expr\nExpr <- Int (('+' / '-') Int)*\nInt <- [0-9]+\n",
        )
        .expect("write grammar");
        fs::write(&input, "1+2-3").expect("write input");

        let json_out = Command::new(&peg_hs_bin)
            .args(["parse", "--interpret", "--format", "json"])
            .arg(&grammar)
            .arg(&input)
            .output()
            .expect("run peg-hs json");
        assert!(
            json_out.status.success(),
            "peg-hs json failed: {}",
            String::from_utf8_lossy(&json_out.stderr)
        );
        let from_json = decode_peg_json(&String::from_utf8(json_out.stdout).expect("utf8 json"))
            .expect("decode real json");

        let cfg = PegHsConfig {
            peg_hs_path: Some(PathBuf::from(&peg_hs_bin)),
            interpret: true,
            entry: None,
            ghc_args: Vec::new(),
            ..PegHsConfig::default()
        };
        let from_cbor = run_peg_hs_parse_cbor(&grammar, &input, &cfg).expect("run peg-hs cbor");
        assert_eq!(from_cbor, from_json);

        let _ = fs::remove_dir_all(&dir);
    }
}

/// `peg-hs` can fail after it parsed the source of the user, for example when the machine
/// has no free process. The first parse here is that source, and the second one is a
/// module of the standard library.
#[cfg(unix)]
#[test]
fn adr0018_parser_failure_in_standard_library_is_reported() {
    let peg_hs = resolve_peg_hs_bin(None).expect("peg-hs");
    let dir = unique_temp_dir("stdlib_failure");
    let input = dir.join("main.emet");
    fs::write(&input, "pub main :: Int\nmain = 1\n").expect("write source");
    let script = dir.join("peg-hs-fails-once.sh");
    write_executable_script(
        &script,
        &format!(
            "#!/bin/sh\nif mkdir \"{0}/first\" 2>/dev/null; then exec \"{1}\" \"$@\"; fi\n\
             if mkdir \"{0}/second\" 2>/dev/null; then echo \"no free process\" >&2; exit 2; fi\n\
             exec \"{1}\" \"$@\"\n",
            dir.display(),
            peg_hs.display()
        ),
    );
    let out = Command::new(env!("CARGO_BIN_EXE_emet"))
        .arg("check")
        .arg(&input)
        .env("PEG_HS", &script)
        .env_remove("LIBPEGHS")
        .env_remove("PEGHS_LIB_DIR")
        .output()
        .expect("run emet check");
    let stderr = String::from_utf8_lossy(&out.stderr);
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("E01014"), "{stderr}");
    assert!(stderr.contains("no free process"), "{stderr}");
}
