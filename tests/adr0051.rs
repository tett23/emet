use std::collections::BTreeSet;
use std::fs;
use std::ptr;

use emet::cbor::{encode_cbor, parse_cbor};
use emet::eval::{EvalConfig, Value, compile_and_eval_with_host};
use emet::ffi::{
    EmetBytes, emet_buffer_free, emet_call_cbor, emet_engine_free, emet_engine_new,
    emet_load_memory_project, emet_program_free,
};
use emet::json::{JsonValue, parse_json};
use emet::numeric::BigNat;
use emet::runtime::RuntimeHostHandler;

#[test]
fn adr0051_i3_a2_public_round_trip_c_abi() {
    let source = r#"
import std::Bytes
pub middle :: Bytes -> Bytes
middle bytes = Bytes.slice 1 3 bytes
"#;
    let files = JsonValue::Object(vec![
        (
            "emet.toml".into(),
            JsonValue::String("[package]\nname = \"packed\"\nversion = \"0.1.0\"\n".into()),
        ),
        ("src/main.emet".into(), JsonValue::String(source.into())),
    ]);
    let files = encode_cbor(&files).unwrap();
    let request = parse_json(r#"{"fn":"middle","args":[{"$data":{"type":"Bytes","ctor":"Bytes","module":null,"fields":[[7,128,255,42]]}}]}"#).unwrap();
    let request = encode_cbor(&request).unwrap();
    let engine = emet_engine_new();
    assert!(!engine.is_null());
    let mut program = ptr::null_mut();
    let mut diagnostic = EmetBytes::empty();
    let status = unsafe {
        emet_load_memory_project(
            engine,
            files.as_ptr(),
            files.len(),
            &mut program,
            &mut diagnostic,
        )
    };
    let load_diagnostic = if diagnostic.ptr.is_null() {
        None
    } else {
        Some(unsafe { parse_cbor(std::slice::from_raw_parts(diagnostic.ptr, diagnostic.len)) })
    };
    unsafe {
        emet_buffer_free(diagnostic);
        emet_engine_free(engine);
    }
    assert_eq!(status, 0, "{load_diagnostic:?}");
    let mut result = EmetBytes::empty();
    let status = unsafe { emet_call_cbor(program, request.as_ptr(), request.len(), &mut result) };
    unsafe { emet_program_free(program) };
    assert!(!result.ptr.is_null());
    let result_cbor = unsafe { parse_cbor(std::slice::from_raw_parts(result.ptr, result.len)) };
    unsafe { emet_buffer_free(result) };
    let result_cbor = result_cbor.unwrap();
    assert_eq!(status, 0, "{result_cbor:?}");
    let value = result_cbor.get("value").unwrap().get("$data").unwrap();
    assert_eq!(value.get("type").and_then(JsonValue::as_str), Some("Bytes"));
    assert_eq!(value.get("ctor").and_then(JsonValue::as_str), Some("Bytes"));
    assert_eq!(value.get("module"), Some(&JsonValue::Null));
    assert_eq!(
        value.get("fields"),
        Some(&parse_json("[[128,255]]").unwrap())
    );
}

#[test]
fn adr0051_a2_file_read_bytes_preserves_public_shape() {
    let root = std::env::temp_dir().join(format!("emet-adr0051-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    fs::write(root.join("input.bin"), [7, 128, 255, 42]).unwrap();
    let host = RuntimeHostHandler::with_sandbox_root(root.clone());
    let result = compile_and_eval_with_host(
        "packed.emet",
        r#"
import std::Bytes
import std::File
pub main :: <File> Bytes
main = Bytes.slice 1 3 (File.readBytes "input.bin")
"#,
        "main",
        vec![],
        &EvalConfig {
            allowed_effects: Some(BTreeSet::from(["File".to_owned()])),
            ..EvalConfig::default()
        },
        &host,
    );
    fs::remove_file(root.join("input.bin")).unwrap();
    fs::remove_dir(root).unwrap();
    assert_eq!(
        result.unwrap().value,
        Value::Data {
            type_name: "Bytes".to_owned(),
            ctor_name: "Bytes".to_owned(),
            type_module: None,
            fields: vec![Value::List(vec![
                Value::Nat(BigNat::from_u64(128)),
                Value::Nat(BigNat::from_u64(255)),
            ])],
            field_names: None,
        },
    );
}
