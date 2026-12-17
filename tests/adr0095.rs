use std::collections::{BTreeMap, BTreeSet};
use std::ptr;

use emet::cbor::{encode_cbor, parse_cbor};
use emet::ffi::{
    EmetBytes, EmetEngine, EmetProgram, emet_buffer_free, emet_compile_cbor, emet_engine_free,
    emet_engine_new, emet_engine_register_host_module_cbor, emet_load_memory_project,
    emet_program_free,
};
use emet::json::JsonValue;

fn encode_files_cbor(main_src: &str) -> Vec<u8> {
    let mut files = BTreeMap::new();
    files.insert(
        "emet.toml".to_owned(),
        "[package]\nname = \"adr0095_plugin\"\nversion = \"0.1.0\"\n".to_owned(),
    );
    files.insert("src/main.emet".to_owned(), main_src.to_owned());
    encode_cbor(&JsonValue::Object(
        files
            .into_iter()
            .map(|(k, v)| (k, JsonValue::String(v)))
            .collect(),
    ))
    .expect("encode files cbor")
}

#[derive(Clone, Copy)]
struct ConstraintsReq {
    effects: bool,
    host_imports: bool,
    recursion: bool,
    lazy: bool,
}

impl ConstraintsReq {
    const ALL_TRUE: Self = Self {
        effects: true,
        host_imports: true,
        recursion: true,
        lazy: true,
    };
}

fn encode_compile_req_cbor(entry_exports: &[&str], constraints: ConstraintsReq) -> Vec<u8> {
    let req = JsonValue::Object(vec![
        (
            "target".into(),
            JsonValue::String("wasm32-unknown-unknown".into()),
        ),
        ("emit".into(), JsonValue::String("wasm".into())),
        ("optimize".into(), JsonValue::Bool(true)),
        (
            "entry_exports".into(),
            JsonValue::Array(
                entry_exports
                    .iter()
                    .map(|s| JsonValue::String((*s).to_owned()))
                    .collect(),
            ),
        ),
        (
            "constraints".into(),
            JsonValue::Object(vec![
                (
                    "forbid_effects".into(),
                    JsonValue::Bool(constraints.effects),
                ),
                (
                    "forbid_host_imports".into(),
                    JsonValue::Bool(constraints.host_imports),
                ),
                (
                    "forbid_recursion".into(),
                    JsonValue::Bool(constraints.recursion),
                ),
                ("forbid_lazy".into(), JsonValue::Bool(constraints.lazy)),
            ]),
        ),
    ]);
    encode_cbor(&req).expect("encode compile request cbor")
}

struct CompileCborResult {
    rc: i32,
    artifact: Vec<u8>,
    resp: JsonValue,
}

unsafe fn compile_source_via_cabi(
    engine: *mut EmetEngine,
    main_src: &str,
    entry_exports: &[&str],
    constraints: ConstraintsReq,
) -> CompileCborResult {
    let files_cbor = encode_files_cbor(main_src);
    let mut prog: *mut EmetProgram = ptr::null_mut();
    let mut diag = EmetBytes::empty();
    let rc_load = unsafe {
        emet_load_memory_project(
            engine,
            files_cbor.as_ptr(),
            files_cbor.len(),
            &mut prog,
            &mut diag,
        )
    };
    let diag_str = if !diag.ptr.is_null() && diag.len > 0 {
        let slice = unsafe { std::slice::from_raw_parts(diag.ptr, diag.len) };
        format!("{:?}", parse_cbor(slice))
    } else {
        String::new()
    };
    unsafe { emet_buffer_free(diag) };
    assert_eq!(rc_load, 0, "load_memory_project failed: {diag_str}");

    let req_cbor = encode_compile_req_cbor(entry_exports, constraints);
    let mut out_art = EmetBytes::empty();
    let mut out_resp = EmetBytes::empty();
    let rc = unsafe {
        emet_compile_cbor(
            prog,
            req_cbor.as_ptr(),
            req_cbor.len(),
            &mut out_art,
            &mut out_resp,
        )
    };

    let artifact = if !out_art.ptr.is_null() && out_art.len > 0 {
        unsafe { std::slice::from_raw_parts(out_art.ptr, out_art.len) }.to_vec()
    } else {
        Vec::new()
    };
    assert!(!out_resp.ptr.is_null() && out_resp.len > 0);
    let resp_slice = unsafe { std::slice::from_raw_parts(out_resp.ptr, out_resp.len) };
    let resp = parse_cbor(resp_slice).expect("parse compile resp cbor");

    unsafe {
        emet_buffer_free(out_art);
        emet_buffer_free(out_resp);
        emet_program_free(prog);
    }

    CompileCborResult { rc, artifact, resp }
}

fn read_uleb128(bytes: &[u8], pos: &mut usize) -> u32 {
    let mut result = 0u32;
    let mut shift = 0u32;
    loop {
        let byte = bytes[*pos];
        *pos += 1;
        result |= u32::from(byte & 0x7f) << shift;
        if (byte & 0x80) == 0 {
            return result;
        }
        shift += 7;
    }
}

fn read_wasm_name(bytes: &[u8], pos: &mut usize) -> String {
    let len = read_uleb128(bytes, pos) as usize;
    let s = std::str::from_utf8(&bytes[*pos..*pos + len])
        .expect("utf8 wasm name")
        .to_owned();
    *pos += len;
    s
}

struct ParsedWasmImportsExports {
    import_count: u32,
    exports: BTreeSet<String>,
}

fn parse_wasm_imports_and_exports(wasm: &[u8]) -> ParsedWasmImportsExports {
    assert!(
        wasm.starts_with(b"\0asm\x01\x00\x00\x00"),
        "expected valid Wasm header"
    );
    let mut pos = 8usize;
    let mut import_count = 0u32;
    let mut exports = BTreeSet::new();

    while pos < wasm.len() {
        let section_id = wasm[pos];
        pos += 1;
        let section_len = read_uleb128(wasm, &mut pos) as usize;
        let section_end = pos + section_len;
        assert!(section_end <= wasm.len(), "truncated wasm section");

        if section_id == 2 {
            let mut p = pos;
            import_count += read_uleb128(wasm, &mut p);
        } else if section_id == 7 {
            let mut p = pos;
            let count = read_uleb128(wasm, &mut p);
            for _ in 0..count {
                let name = read_wasm_name(wasm, &mut p);
                let _kind = wasm[p];
                p += 1;
                let _idx = read_uleb128(wasm, &mut p);
                exports.insert(name);
            }
            assert_eq!(p, section_end, "export section trailing bytes");
        }

        pos = section_end;
    }

    ParsedWasmImportsExports {
        import_count,
        exports,
    }
}

fn assert_diagnostic_code_and_line(resp: &JsonValue, expected_code: &str, expected_line: u64) {
    assert_eq!(resp.get("ok").and_then(JsonValue::as_bool), Some(false));
    let diags = resp
        .get("diagnostics")
        .and_then(JsonValue::as_array)
        .expect("diagnostics array");
    let has_exact = diags.iter().any(|d| {
        d.get("code").and_then(JsonValue::as_str) == Some(expected_code)
            && d.get("file").and_then(JsonValue::as_str) == Some("src/main.emet")
            && d.get("line").and_then(JsonValue::as_u64) == Some(expected_line)
    });
    assert!(
        has_exact,
        "expected diagnostic `{expected_code}` at src/main.emet:{expected_line}, got: {diags:?}"
    );
}

#[test]
fn adr0095_i1_pure_entry_produces_deterministic_zero_import_wasm() {
    let src = "\
helper :: String -> String
helper s = \"Hello, \" ++ s

pub greet :: String -> String
greet name = helper name
";
    unsafe {
        let engine = emet_engine_new();
        assert!(!engine.is_null());

        let r1 = compile_source_via_cabi(engine, src, &["greet"], ConstraintsReq::ALL_TRUE);
        let r2 = compile_source_via_cabi(engine, src, &["greet"], ConstraintsReq::ALL_TRUE);

        assert_eq!(r1.rc, 0, "first compile failed: {:?}", r1.resp);
        assert_eq!(r2.rc, 0, "second compile failed: {:?}", r2.resp);
        assert_eq!(
            r1.artifact, r2.artifact,
            "pure Wasm plugin output must be byte-for-byte deterministic"
        );

        let parsed = parse_wasm_imports_and_exports(&r1.artifact);
        assert_eq!(parsed.import_count, 0, "Wasm module must have 0 imports");
        for required_export in ["memory", "__mimoid_alloc", "__mimoid_drop", "greet"] {
            assert!(
                parsed.exports.contains(required_export),
                "missing Wasm export `{required_export}` in {:?}",
                parsed.exports
            );
        }

        let abi_exports = r1
            .resp
            .get("abi")
            .and_then(|a| a.get("exports"))
            .and_then(JsonValue::as_array)
            .expect("abi.exports array");
        let abi_names: Vec<&str> = abi_exports
            .iter()
            .filter_map(|e| e.get("name").and_then(JsonValue::as_str))
            .collect();
        assert_eq!(abi_names, vec!["greet"]);

        emet_engine_free(engine);
    }
}

#[test]
fn adr0095_i2_constraints_reject_effects_host_recursion_and_lazy() {
    unsafe {
        let engine = emet_engine_new();
        assert!(!engine.is_null());

        // 0. Empty or unknown/private entry_exports -> E09010
        let pure_src = "\
secret :: String -> String
secret s = s

pub greet :: String -> String
greet s = secret s
";
        let empty_res = compile_source_via_cabi(engine, pure_src, &[], ConstraintsReq::ALL_TRUE);
        assert_eq!(empty_res.rc, 1);
        assert!(empty_res.artifact.is_empty());
        assert_diagnostic_code_and_line(&empty_res.resp, "E09010", 1);

        let missing_res =
            compile_source_via_cabi(engine, pure_src, &["missing"], ConstraintsReq::ALL_TRUE);
        assert_eq!(missing_res.rc, 1);
        assert!(missing_res.artifact.is_empty());
        assert_diagnostic_code_and_line(&missing_res.resp, "E09010", 1);

        let private_res =
            compile_source_via_cabi(engine, pure_src, &["secret"], ConstraintsReq::ALL_TRUE);
        assert_eq!(private_res.rc, 1);
        assert!(private_res.artifact.is_empty());
        assert_diagnostic_code_and_line(&private_res.resp, "E09010", 1);

        // 1. Host effect (File) with forbid_host_imports -> E09011
        let file_src = "\
pub readDoc :: String -> <File> String
readDoc p = perform File.read p
";
        let host_eff_res = compile_source_via_cabi(
            engine,
            file_src,
            &["readDoc"],
            ConstraintsReq {
                effects: false,
                host_imports: true,
                recursion: false,
                lazy: false,
            },
        );
        assert_eq!(host_eff_res.rc, 1);
        assert!(host_eff_res.artifact.is_empty());
        assert_diagnostic_code_and_line(&host_eff_res.resp, "E09011", 2);

        // 1b. File effect with forbid_effects -> E09012
        let file_eff_res = compile_source_via_cabi(
            engine,
            file_src,
            &["readDoc"],
            ConstraintsReq {
                effects: true,
                host_imports: false,
                recursion: false,
                lazy: false,
            },
        );
        assert_eq!(file_eff_res.rc, 1);
        assert!(file_eff_res.artifact.is_empty());
        assert_diagnostic_code_and_line(&file_eff_res.resp, "E09012", 2);

        // 1c. Registered HostModuleSpec function call -> E09011
        let host_mod_cbor = encode_cbor(&JsonValue::Object(vec![
            ("module_name".into(), JsonValue::String("Golem".into())),
            (
                "functions".into(),
                JsonValue::Array(vec![JsonValue::Object(vec![
                    ("name".into(), JsonValue::String("noop".into())),
                    (
                        "signature".into(),
                        JsonValue::String("String -> String".into()),
                    ),
                    ("arity".into(), JsonValue::Number("1".into())),
                ])]),
            ),
        ]))
        .expect("encode host module cbor");
        let mut reg_diag = EmetBytes::empty();
        let rc_reg = emet_engine_register_host_module_cbor(
            engine,
            host_mod_cbor.as_ptr(),
            host_mod_cbor.len(),
            None,
            ptr::null_mut(),
            &mut reg_diag,
        );
        emet_buffer_free(reg_diag);
        assert_eq!(rc_reg, 0);

        let host_fn_src = "\
import Golem

pub callHost :: String -> String
callHost s = Golem.noop s
";
        let host_fn_res =
            compile_source_via_cabi(engine, host_fn_src, &["callHost"], ConstraintsReq::ALL_TRUE);
        assert_eq!(host_fn_res.rc, 1);
        assert!(host_fn_res.artifact.is_empty());
        assert_diagnostic_code_and_line(&host_fn_res.resp, "E09011", 4);

        // 2. Algebraic effect (perform / handle) -> E09012
        let alg_eff_src = "\
effect Emit {
  emitVal :: Int -> Int
}

pub runHandled :: Int -> Int
runHandled x = handle (perform emitVal x + 2) with {
  return v -> v
  emitVal v -> resume (v * 3)
}
";
        let alg_eff_res = compile_source_via_cabi(
            engine,
            alg_eff_src,
            &["runHandled"],
            ConstraintsReq::ALL_TRUE,
        );
        assert_eq!(alg_eff_res.rc, 1);
        assert!(alg_eff_res.artifact.is_empty());
        assert_diagnostic_code_and_line(&alg_eff_res.resp, "E09012", 6);

        // 3a. Direct recursion -> E09013
        let direct_rec_src = "\
pub fact :: Int -> Int
fact n
  | n <= 1 = 1
  | otherwise = n * fact (n - 1)
";
        let direct_rec_res =
            compile_source_via_cabi(engine, direct_rec_src, &["fact"], ConstraintsReq::ALL_TRUE);
        assert_eq!(direct_rec_res.rc, 1);
        assert!(direct_rec_res.artifact.is_empty());
        assert_diagnostic_code_and_line(&direct_rec_res.resp, "E09013", 2);

        // 3b. Mutual recursion -> E09013
        let mutual_rec_src = "\
isOdd :: Int -> Bool
isOdd n
  | n == 0 = False
  | otherwise = isEven (n - 1)

pub isEven :: Int -> Bool
isEven n
  | n == 0 = True
  | otherwise = isOdd (n - 1)
";
        let mutual_rec_res = compile_source_via_cabi(
            engine,
            mutual_rec_src,
            &["isEven"],
            ConstraintsReq::ALL_TRUE,
        );
        assert_eq!(mutual_rec_res.rc, 1);
        assert!(mutual_rec_res.artifact.is_empty());
        assert_diagnostic_code_and_line(&mutual_rec_res.resp, "E09013", 2);

        // 4. Lazy evaluation -> E09014
        let lazy_src = "\
useLazy :: lazy String -> String
useLazy s = s ++ \"!\"

pub runLazy :: String -> String
runLazy s = useLazy (lazy s)
";
        let lazy_res =
            compile_source_via_cabi(engine, lazy_src, &["runLazy"], ConstraintsReq::ALL_TRUE);
        assert_eq!(lazy_res.rc, 1);
        assert!(lazy_res.artifact.is_empty());
        assert_diagnostic_code_and_line(&lazy_res.resp, "E09014", 5);

        emet_engine_free(engine);
    }
}

#[test]
fn adr0095_i3_unreachable_declarations_are_pruned_before_check() {
    let src = "\
pureHelper :: String -> String
pureHelper s = \"[\" ++ s ++ \"]\"

pub greet :: String -> String
greet s = pureHelper s

pub badRec :: Int -> Int
badRec n
  | n <= 0 = 0
  | otherwise = 1 + badRec (n - 1)

pub badEff :: String -> <File> String
badEff p = perform File.read p

pub badLazy :: String -> String
badLazy s = lazy (s ++ \"!\")
";
    unsafe {
        let engine = emet_engine_new();
        assert!(!engine.is_null());

        let res = compile_source_via_cabi(engine, src, &["greet"], ConstraintsReq::ALL_TRUE);
        assert_eq!(
            res.rc, 0,
            "unreachable impure/recursive/lazy decls must not fail compile: {:?}",
            res.resp
        );
        let parsed = parse_wasm_imports_and_exports(&res.artifact);
        assert_eq!(parsed.import_count, 0);
        assert!(parsed.exports.contains("greet"));
        for pruned in ["badRec", "badEff", "badLazy"] {
            assert!(
                !parsed.exports.contains(pruned),
                "unreachable export `{pruned}` must be pruned from Wasm"
            );
        }

        emet_engine_free(engine);
    }
}
