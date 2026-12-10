use std::collections::BTreeMap;
use std::ffi::c_void;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use emet::cbor::{encode_cbor, parse_cbor};
use emet::compiler::mcore::{PackageModuleInput, lower_modules_to_mcore};
use emet::compiler::mssa::{exec_ssa_program, lower_mcore_to_mssa};
use emet::diagnostic::Diagnostic;
use emet::embed::{
    EmbedEngine, HostEffectOpSpec, HostEffectSpec, HostFunctionSpec, HostModuleSpec,
    HostOpaqueTypeSpec, MemorySourceProvider,
};
use emet::eval::{EvalConfig, HostEffectHandler, Value};
use emet::explain::DiagnosticRegistry;
use emet::ffi::{
    EmetBytes, EmetEngine, EmetProgram, emet_buffer_free, emet_bytes_new, emet_call_cbor,
    emet_engine_clear_host_modules, emet_engine_free, emet_engine_new,
    emet_engine_register_host_module_cbor, emet_engine_set_host_callback,
    emet_engine_unregister_host_module, emet_explain_cbor, emet_ide_query_cbor,
    emet_load_memory_project, emet_program_free,
};
use emet::json::JsonValue;
use emet::module::{PackageOrigin, resolve_project_with_provider};
use emet::syntax::parse_module;

unsafe fn bytes_to_cbor(buf: EmetBytes) -> JsonValue {
    assert!(!buf.ptr.is_null(), "expected non-null CBOR buffer");
    let slice = unsafe { std::slice::from_raw_parts(buf.ptr, buf.len) };
    let val = parse_cbor(slice).expect("parse CBOR response");
    unsafe { emet_buffer_free(buf) };
    val
}

unsafe extern "C" fn test_host_effect_cb(
    user_data: *mut c_void,
    effect_ptr: *const u8,
    effect_len: usize,
    op_ptr: *const u8,
    op_len: usize,
    _args_ptr: *const u8,
    _args_len: usize,
    out_result_cbor: *mut EmetBytes,
) -> i32 {
    unsafe {
        if !user_data.is_null() {
            let counter = &*(user_data as *const AtomicU64);
            counter.fetch_add(1, Ordering::Relaxed);
        }
        let eff = std::str::from_utf8(std::slice::from_raw_parts(effect_ptr, effect_len))
            .expect("utf8 effect");
        let op = std::str::from_utf8(std::slice::from_raw_parts(op_ptr, op_len)).expect("utf8 op");
        let reply = format!("effect:{eff}.{op}");
        let encoded = encode_cbor(&JsonValue::String(reply)).expect("encode effect reply");
        *out_result_cbor = emet_bytes_new(encoded.as_ptr(), encoded.len());
        0
    }
}

unsafe extern "C" fn test_host_fn_cb_v1(
    user_data: *mut c_void,
    module_ptr: *const u8,
    module_len: usize,
    fn_ptr: *const u8,
    fn_len: usize,
    args_cbor_ptr: *const u8,
    args_cbor_len: usize,
    out_result_cbor: *mut EmetBytes,
) -> i32 {
    unsafe {
        if !user_data.is_null() {
            let counter = &*(user_data as *const AtomicU64);
            counter.fetch_add(1, Ordering::Relaxed);
        }
        let module = std::str::from_utf8(std::slice::from_raw_parts(module_ptr, module_len))
            .expect("utf8 module");
        let fn_name =
            std::str::from_utf8(std::slice::from_raw_parts(fn_ptr, fn_len)).expect("utf8 fn");
        let args = parse_cbor(std::slice::from_raw_parts(args_cbor_ptr, args_cbor_len))
            .expect("args cbor");
        let args_arr = args.as_array().expect("args array");

        let resp_json = match fn_name {
            "makeDoc" => JsonValue::Object(vec![(
                "$host_opaque".into(),
                JsonValue::Object(vec![
                    ("type_tag".into(), JsonValue::String("PdfDoc".into())),
                    ("handle".into(), JsonValue::Number("77".into())),
                ]),
            )]),
            "renderDoc" => {
                let title = args_arr[1].as_str().unwrap_or("");
                JsonValue::String(format!("v1:{module}:{title}"))
            }
            "failHost" => {
                let err = encode_cbor(&JsonValue::String("boom-from-c-fn".into())).unwrap();
                *out_result_cbor = emet_bytes_new(err.as_ptr(), err.len());
                return 1;
            }
            _ => JsonValue::Null,
        };
        let encoded = encode_cbor(&resp_json).expect("encode fn reply");
        *out_result_cbor = emet_bytes_new(encoded.as_ptr(), encoded.len());
        0
    }
}

unsafe extern "C" fn test_host_fn_cb_v2(
    _user_data: *mut c_void,
    _module_ptr: *const u8,
    _module_len: usize,
    fn_ptr: *const u8,
    fn_len: usize,
    args_cbor_ptr: *const u8,
    args_cbor_len: usize,
    out_result_cbor: *mut EmetBytes,
) -> i32 {
    unsafe {
        let fn_name =
            std::str::from_utf8(std::slice::from_raw_parts(fn_ptr, fn_len)).expect("utf8 fn");
        let args = parse_cbor(std::slice::from_raw_parts(args_cbor_ptr, args_cbor_len))
            .expect("args cbor");
        let args_arr = args.as_array().expect("args array");
        let resp_json = match fn_name {
            "makeDoc" => JsonValue::Object(vec![(
                "$host_opaque".into(),
                JsonValue::Object(vec![
                    ("type_tag".into(), JsonValue::String("PdfDoc".into())),
                    ("handle".into(), JsonValue::Number("88".into())),
                ]),
            )]),
            "renderDoc" => {
                let title = args_arr[1].as_str().unwrap_or("");
                JsonValue::String(format!("v2:{title}"))
            }
            _ => JsonValue::Null,
        };
        let encoded = encode_cbor(&resp_json).expect("encode fn v2");
        *out_result_cbor = emet_bytes_new(encoded.as_ptr(), encoded.len());
        0
    }
}

fn host_module_spec_cbor(module_name: &str, eff_name: &str, include_fns: bool) -> Vec<u8> {
    let functions = if include_fns {
        vec![
            JsonValue::Object(vec![
                ("name".into(), JsonValue::String("makeDoc".into())),
                (
                    "signature".into(),
                    JsonValue::String("Unit -> PdfDoc".into()),
                ),
                ("arity".into(), JsonValue::Number("1".into())),
                ("required_effect".into(), JsonValue::Null),
            ]),
            JsonValue::Object(vec![
                ("name".into(), JsonValue::String("renderDoc".into())),
                (
                    "signature".into(),
                    JsonValue::String("PdfDoc -> String -> String".into()),
                ),
                ("arity".into(), JsonValue::Number("2".into())),
                ("required_effect".into(), JsonValue::String(eff_name.into())),
            ]),
            JsonValue::Object(vec![
                ("name".into(), JsonValue::String("failHost".into())),
                (
                    "signature".into(),
                    JsonValue::String("Unit -> String".into()),
                ),
                ("arity".into(), JsonValue::Number("1".into())),
                ("required_effect".into(), JsonValue::Null),
            ]),
        ]
    } else {
        Vec::new()
    };
    let spec = JsonValue::Object(vec![
        ("module_name".into(), JsonValue::String(module_name.into())),
        (
            "opaque_types".into(),
            JsonValue::Array(vec![JsonValue::Object(vec![
                ("name".into(), JsonValue::String("PdfDoc".into())),
                ("type_params".into(), JsonValue::Array(Vec::new())),
            ])]),
        ),
        ("functions".into(), JsonValue::Array(functions)),
        (
            "effects".into(),
            JsonValue::Array(vec![JsonValue::Object(vec![
                ("name".into(), JsonValue::String(eff_name.into())),
                (
                    "ops".into(),
                    JsonValue::Array(vec![JsonValue::Object(vec![
                        ("op".into(), JsonValue::String("getVar".into())),
                        (
                            "args".into(),
                            JsonValue::Array(vec![JsonValue::String("String".into())]),
                        ),
                        ("ret".into(), JsonValue::String("String".into())),
                    ])]),
                ),
            ])]),
        ),
    ]);
    encode_cbor(&spec).expect("encode host module spec")
}

fn c_load_project(
    engine: *const EmetEngine,
    files: &BTreeMap<String, String>,
) -> (i32, *mut EmetProgram, JsonValue) {
    let obj = JsonValue::Object(
        files
            .iter()
            .map(|(k, v)| (k.clone(), JsonValue::String(v.clone())))
            .collect(),
    );
    let cbor = encode_cbor(&obj).expect("encode files");
    let mut prog: *mut EmetProgram = std::ptr::null_mut();
    let mut diag = EmetBytes::empty();
    let rc = unsafe {
        emet_load_memory_project(engine, cbor.as_ptr(), cbor.len(), &mut prog, &mut diag)
    };
    let diag_val = if !diag.ptr.is_null() && diag.len > 0 {
        unsafe { bytes_to_cbor(diag) }
    } else {
        unsafe { emet_buffer_free(diag) };
        JsonValue::Null
    };
    (rc, prog, diag_val)
}

fn c_call(prog: *const EmetProgram, fn_name: &str, args: Vec<JsonValue>) -> (i32, JsonValue) {
    let req = encode_cbor(&JsonValue::Object(vec![
        ("fn".into(), JsonValue::String(fn_name.into())),
        ("args".into(), JsonValue::Array(args)),
    ]))
    .expect("encode call req");
    let mut resp = EmetBytes::empty();
    let rc = unsafe { emet_call_cbor(prog, req.as_ptr(), req.len(), &mut resp) };
    let val = unsafe { bytes_to_cbor(resp) };
    (rc, val)
}

#[test]
fn adr0034_i1_c_abi_register_host_module_callback_replace_and_protected_reject() {
    unsafe {
        // Verify emet_bytes_new empty/null and non-empty contracts.
        let empty1 = emet_bytes_new(std::ptr::null(), 0);
        assert_eq!(empty1.cap, 0);
        assert!(empty1.ptr.is_null());
        emet_buffer_free(empty1);

        let empty2 = emet_bytes_new(std::ptr::null(), 5);
        assert_eq!(empty2.cap, 0);
        assert!(empty2.ptr.is_null());
        emet_buffer_free(empty2);

        let sample = b"hello";
        let owned = emet_bytes_new(sample.as_ptr(), sample.len());
        assert_eq!(owned.len, 5);
        assert!(owned.cap >= 5);
        assert_eq!(std::slice::from_raw_parts(owned.ptr, owned.len), b"hello");
        emet_buffer_free(owned);

        let engine = emet_engine_new();
        assert!(!engine.is_null());

        let eff_hits = AtomicU64::new(0);
        let fn_hits = AtomicU64::new(0);
        assert_eq!(
            emet_engine_set_host_callback(
                engine,
                Some(test_host_effect_cb),
                (&eff_hits as *const AtomicU64).cast_mut().cast(),
            ),
            0
        );

        // 1. Protected and built-in test effects must be rejected with code 1 + diagnostic CBOR.
        for forbidden in ["File", "Console", "Rand", "Fail", "Trace"] {
            let bad_spec = host_module_spec_cbor("golem::bad", forbidden, false);
            let mut diag = EmetBytes::empty();
            let rc = emet_engine_register_host_module_cbor(
                engine,
                bad_spec.as_ptr(),
                bad_spec.len(),
                None,
                std::ptr::null_mut(),
                &mut diag,
            );
            assert_eq!(
                rc, 1,
                "protected/test effect `{forbidden}` must fail with 1"
            );
            let diag_json = bytes_to_cbor(diag);
            assert_eq!(diag_json.get("ok"), Some(&JsonValue::Bool(false)));
            let diags = diag_json
                .get("diagnostics")
                .and_then(JsonValue::as_array)
                .expect("diagnostics array");
            assert!(!diags.is_empty());
        }

        // 2. Register valid host module `golem::pdf` with opaque type, functions, and custom effect `GolemEnv`.
        let spec_cbor = host_module_spec_cbor("golem::pdf", "GolemEnv", true);
        let mut diag = EmetBytes::empty();
        let rc = emet_engine_register_host_module_cbor(
            engine,
            spec_cbor.as_ptr(),
            spec_cbor.len(),
            Some(test_host_fn_cb_v1),
            (&fn_hits as *const AtomicU64).cast_mut().cast(),
            &mut diag,
        );
        assert_eq!(rc, 0);
        emet_buffer_free(diag);

        let mut files = BTreeMap::new();
        files.insert(
            "emet.toml".to_owned(),
            "[package]\nname = \"host_demo\"\nversion = \"0.1.0\"\n".to_owned(),
        );
        files.insert(
            "src/main.emet".to_owned(),
            "\
import golem::pdf::{makeDoc, renderDoc, failHost}

pub runDoc :: <GolemEnv> String
runDoc = renderDoc (makeDoc ()) \"Hello\"

pub readEnv :: <GolemEnv> String
readEnv = perform GolemEnv.getVar \"KEY\"

pub triggerFail :: String
triggerFail = failHost ()
"
            .to_owned(),
        );

        let (load_rc, prog1, _) = c_load_project(engine, &files);
        assert_eq!(load_rc, 0);
        assert!(!prog1.is_null());

        let (call_rc, resp) = c_call(prog1, "runDoc", Vec::new());
        assert_eq!(call_rc, 0);
        assert_eq!(
            resp.get("value"),
            Some(&JsonValue::String("v1:golem::pdf:Hello".into()))
        );
        assert_eq!(fn_hits.load(Ordering::Relaxed), 2);

        let (eff_rc, eff_resp) = c_call(prog1, "readEnv", Vec::new());
        assert_eq!(eff_rc, 0);
        assert_eq!(
            eff_resp.get("value"),
            Some(&JsonValue::String("effect:GolemEnv.getVar".into()))
        );
        assert_eq!(eff_hits.load(Ordering::Relaxed), 1);

        let (fail_rc, fail_resp) = c_call(prog1, "triggerFail", Vec::new());
        assert_ne!(fail_rc, 0);
        assert_eq!(fail_resp.get("ok"), Some(&JsonValue::Bool(false)));
        let err_msg = fail_resp
            .get("error")
            .and_then(JsonValue::as_str)
            .unwrap_or("");
        assert!(
            err_msg.contains("boom-from-c-fn")
                || format!("{fail_resp:?}").contains("boom-from-c-fn"),
            "unexpected failure payload: {fail_resp:?}"
        );
        emet_program_free(prog1);

        // 3. Re-register same module_name replaces callback.
        let mut diag2 = EmetBytes::empty();
        assert_eq!(
            emet_engine_register_host_module_cbor(
                engine,
                spec_cbor.as_ptr(),
                spec_cbor.len(),
                Some(test_host_fn_cb_v2),
                std::ptr::null_mut(),
                &mut diag2,
            ),
            0
        );
        emet_buffer_free(diag2);

        let (load_rc2, prog2, _) = c_load_project(engine, &files);
        assert_eq!(load_rc2, 0);
        let (call_rc2, resp2) = c_call(prog2, "runDoc", Vec::new());
        assert_eq!(call_rc2, 0);
        assert_eq!(
            resp2.get("value"),
            Some(&JsonValue::String("v2:Hello".into()))
        );

        // 4. Clearing host effect callback via NULL clears host_handler.
        assert_eq!(
            emet_engine_set_host_callback(engine, None, std::ptr::null_mut()),
            0
        );
        let (load_rc3, prog3, _) = c_load_project(engine, &files);
        assert_eq!(load_rc3, 0);
        let (eff_after_null_rc, eff_after_null_resp) = c_call(prog3, "readEnv", Vec::new());
        assert_ne!(eff_after_null_rc, 0);
        assert_eq!(eff_after_null_resp.get("ok"), Some(&JsonValue::Bool(false)));
        emet_program_free(prog2);
        emet_program_free(prog3);

        // 5. Registering functions with NULL fn_callback produces explicit diagnostic error on call.
        let mut diag_null_cb = EmetBytes::empty();
        assert_eq!(
            emet_engine_register_host_module_cbor(
                engine,
                spec_cbor.as_ptr(),
                spec_cbor.len(),
                None,
                std::ptr::null_mut(),
                &mut diag_null_cb,
            ),
            0
        );
        emet_buffer_free(diag_null_cb);
        let (load_rc4, prog4, _) = c_load_project(engine, &files);
        assert_eq!(load_rc4, 0);
        let (null_fn_rc, null_fn_resp) = c_call(prog4, "runDoc", Vec::new());
        assert_ne!(null_fn_rc, 0);
        assert_eq!(null_fn_resp.get("ok"), Some(&JsonValue::Bool(false)));
        emet_program_free(prog4);

        // 6. Unregister removes module; subsequent project load fails.
        let mod_name = b"golem::pdf";
        assert_eq!(
            emet_engine_unregister_host_module(engine, mod_name.as_ptr(), mod_name.len()),
            0
        );
        let (load_after_unreg, prog_unreg, _) = c_load_project(engine, &files);
        assert_eq!(load_after_unreg, 1);
        assert!(prog_unreg.is_null());

        // 7. Clear removes all modules.
        let mut diag5 = EmetBytes::empty();
        assert_eq!(
            emet_engine_register_host_module_cbor(
                engine,
                spec_cbor.as_ptr(),
                spec_cbor.len(),
                Some(test_host_fn_cb_v1),
                std::ptr::null_mut(),
                &mut diag5,
            ),
            0
        );
        emet_buffer_free(diag5);
        assert_eq!(emet_engine_clear_host_modules(engine), 0);
        let (load_after_clear, prog_clear, _) = c_load_project(engine, &files);
        assert_eq!(load_after_clear, 1);
        assert!(prog_clear.is_null());

        emet_engine_free(engine);
    }
}

fn golem_and_entry_project_files() -> BTreeMap<String, String> {
    let mut files = BTreeMap::new();
    files.insert(
        "emet.toml".to_owned(),
        "\
[package]
name = \"user_book\"
version = \"0.1.0\"

[dependencies]
golem = { path = \"deps/golem\" }
"
        .to_owned(),
    );
    files.insert(
        "deps/golem/emet.toml".to_owned(),
        "[package]\nname = \"golem\"\nversion = \"0.1.0\"\n".to_owned(),
    );
    files.insert(
        "deps/golem/src/lib.emet".to_owned(),
        "pub golemVersion :: Int\ngolemVersion = 1\n".to_owned(),
    );
    files.insert(
        "deps/golem/src/types.emet".to_owned(),
        "\
pub data Inline = Text String | Strong (List Inline)

pub mkGolemText :: String -> Inline
mkGolemText s = Text s

pub mkGolemStrong :: List Inline -> Inline
mkGolemStrong xs = Strong xs
"
        .to_owned(),
    );
    files.insert(
        "src/helper.emet".to_owned(),
        "\
import golem::types::{Inline, mkGolemText, mkGolemStrong}

pub buildGolemInline :: String -> Inline
buildGolemInline s = mkGolemStrong [mkGolemText s]
"
        .to_owned(),
    );
    files.insert(
        "src/sub.emet".to_owned(),
        "\
pub data Boxed = Box Int

pub mkBox :: Int -> Boxed
mkBox n = Box n
"
        .to_owned(),
    );
    files.insert(
        "src/main.emet".to_owned(),
        "\
import package::helper::{buildGolemInline}
import package::sub::{mkBox, Boxed}

pub data Inline = Text String

pub mkEntryInline :: String -> Inline
mkEntryInline s = Text s

pub mkSubBox :: Int -> Boxed
mkSubBox n = mkBox n

pub mkPartialAndWrap :: String -> Inline
mkPartialAndWrap s = applyF Text s
  where {
    applyF f x = f x
  }

pub mkBuiltinMaybe :: Int -> Maybe Int
mkBuiltinMaybe n = Just n

pub echoEntryInline :: Inline -> Inline
echoEntryInline x = x

pub main :: Int
main = 0
"
        .to_owned(),
    );
    files
}

#[test]
fn adr0034_i2_data_cbor_includes_defining_module_across_eval_and_compiler() {
    let files = golem_and_entry_project_files();
    let engine = emet_engine_new();
    assert!(!engine.is_null());

    let (rc, prog, diag) = c_load_project(engine, &files);
    assert_eq!(rc, 0, "load project failed: {diag:?}");
    assert!(!prog.is_null());

    // 1. Dependency module `golem::types` via helper function (even with same type/ctor name in entry!)
    let (rc1, resp1) = c_call(
        prog,
        "helper.buildGolemInline",
        vec![JsonValue::String("hi".into())],
    );
    assert_eq!(rc1, 0, "call helper.buildGolemInline failed: {resp1:?}");
    let v1 = resp1.get("value").expect("value");
    let d1 = v1.get("$data").expect("$data");
    assert_eq!(d1.get("type"), Some(&JsonValue::String("Inline".into())));
    assert_eq!(d1.get("ctor"), Some(&JsonValue::String("Strong".into())));
    assert_eq!(
        d1.get("module"),
        Some(&JsonValue::String("golem::types".into()))
    );
    let inner_list = d1
        .get("fields")
        .and_then(JsonValue::as_array)
        .and_then(|fs| fs.first())
        .and_then(JsonValue::as_array)
        .expect("Strong fields[0] list");
    let inner = inner_list[0].get("$data").expect("inner $data");
    assert_eq!(inner.get("ctor"), Some(&JsonValue::String("Text".into())));
    assert_eq!(
        inner.get("module"),
        Some(&JsonValue::String("golem::types".into()))
    );

    // 2. Entry module `package` (including PartialCtor path)
    let (rc2, resp2) = c_call(
        prog,
        "mkEntryInline",
        vec![JsonValue::String("local".into())],
    );
    assert_eq!(rc2, 0);
    let d2 = resp2.get("value").unwrap().get("$data").unwrap();
    assert_eq!(d2.get("type"), Some(&JsonValue::String("Inline".into())));
    assert_eq!(d2.get("ctor"), Some(&JsonValue::String("Text".into())));
    assert_eq!(d2.get("module"), Some(&JsonValue::String("package".into())));

    let (rc2b, resp2b) = c_call(
        prog,
        "mkPartialAndWrap",
        vec![JsonValue::String("p".into())],
    );
    assert_eq!(rc2b, 0);
    let d2b = resp2b.get("value").unwrap().get("$data").unwrap();
    assert_eq!(
        d2b.get("module"),
        Some(&JsonValue::String("package".into()))
    );

    // 3. Submodule `package::sub` imported into entry keeps defining module `"package::sub"`
    let (rc3, resp3) = c_call(prog, "mkSubBox", vec![JsonValue::Number("9".into())]);
    assert_eq!(rc3, 0);
    let d3 = resp3.get("value").unwrap().get("$data").unwrap();
    assert_eq!(d3.get("type"), Some(&JsonValue::String("Boxed".into())));
    assert_eq!(
        d3.get("module"),
        Some(&JsonValue::String("package::sub".into()))
    );

    // 4. Built-in `Maybe` (`Just`) always outputs `"module": null`
    let (rc4, resp4) = c_call(prog, "mkBuiltinMaybe", vec![JsonValue::Number("5".into())]);
    assert_eq!(rc4, 0);
    let d4 = resp4.get("value").unwrap().get("$data").unwrap();
    assert_eq!(d4.get("type"), Some(&JsonValue::String("Maybe".into())));
    assert_eq!(d4.get("module"), Some(&JsonValue::Null));

    // 5. Roundtrip `$data` with `"module"` back into `emet_call_cbor`
    let (rc5, resp5) = c_call(
        prog,
        "echoEntryInline",
        vec![resp2.get("value").unwrap().clone()],
    );
    assert_eq!(rc5, 0);
    let d5 = resp5.get("value").unwrap().get("$data").unwrap();
    assert_eq!(d5.get("module"), Some(&JsonValue::String("package".into())));

    unsafe {
        emet_program_free(prog);
        emet_engine_free(engine);
    }

    // 6. Compiler pipeline (`mcore` -> `mssa` VM) also preserves `type_module`
    let provider = MemorySourceProvider::from_files(files).expect("mem provider");
    let res = resolve_project_with_provider(std::path::Path::new(""), &provider);
    assert!(!res.diagnostics.has_errors(false));
    let mut parsed = BTreeMap::new();
    let order = res.topological_order.as_deref().unwrap_or(&[]);
    for mod_id in order {
        if matches!(mod_id.package, PackageOrigin::Std | PackageOrigin::Host) {
            continue;
        }
        let file = res.module_files.get(mod_id).unwrap();
        let src = res.sources.get(file).unwrap();
        let mut bag = emet::diagnostic::DiagnosticBag::new();
        let m = parse_module(file, src, &mut bag).unwrap();
        parsed.insert(mod_id.clone(), m);
    }
    let inputs: Vec<PackageModuleInput<'_>> = order
        .iter()
        .filter_map(|mod_id| {
            parsed.get(mod_id).map(|module| PackageModuleInput {
                module_id: mod_id.to_string(),
                is_entry: *mod_id == res.entry_module,
                module,
                imported_symbols: BTreeMap::new(),
                qualified_aliases: BTreeMap::new(),
            })
        })
        .collect();
    let lowered = lower_modules_to_mcore(&inputs).expect("lower mcore");
    let ssa = lower_mcore_to_mssa(&lowered.program).expect("lower mssa");

    let entry_res = exec_ssa_program(
        &ssa,
        "mkEntryInline",
        vec![Value::String("vm".into())],
        &EvalConfig::default(),
    )
    .expect("exec mkEntryInline");
    assert_eq!(
        entry_res.value,
        Value::Data {
            type_name: "Inline".into(),
            ctor_name: "Text".into(),
            type_module: Some("package".into()),
            fields: vec![Value::String("vm".into())],
            field_names: None,
        }
    );

    let sub_fn_name = ssa
        .funcs
        .iter()
        .find(|f| f.name.ends_with("mkBox"))
        .map(|f| f.name.clone())
        .expect("mangled mkBox in ssa");
    let sub_res = exec_ssa_program(
        &ssa,
        &sub_fn_name,
        vec![Value::Int(emet::numeric::BigInt::from_i64(42))],
        &EvalConfig::default(),
    )
    .expect("exec mkBox");
    assert_eq!(
        sub_res.value,
        Value::Data {
            type_name: "Boxed".into(),
            ctor_name: "Box".into(),
            type_module: Some("package::sub".into()),
            fields: vec![Value::Int(emet::numeric::BigInt::from_i64(42))],
            field_names: None,
        }
    );

    let golem_fn_name = ssa
        .funcs
        .iter()
        .find(|f| f.name.ends_with("mkGolemText"))
        .map(|f| f.name.clone())
        .expect("mangled mkGolemText in ssa");
    let golem_exec = exec_ssa_program(
        &ssa,
        &golem_fn_name,
        vec![Value::String("vm-golem".into())],
        &EvalConfig::default(),
    )
    .expect("exec mkGolemText");
    assert_eq!(
        golem_exec.value,
        Value::Data {
            type_name: "Inline".into(),
            ctor_name: "Text".into(),
            type_module: Some("golem::types".into()),
            fields: vec![Value::String("vm-golem".into())],
            field_names: None,
        }
    );
}

#[test]
fn adr0034_i3_c_abi_explain_cbor_lookup_normalization_and_errors() {
    unsafe {
        let engine = emet_engine_new();
        assert!(!engine.is_null());

        // 1. All built-in diagnostic codes succeed with non-empty fields via both APIs.
        let registry = DiagnosticRegistry::builtin();
        assert!(!registry.entries().is_empty());
        for entry in registry.entries() {
            let code_str = entry.code.as_str();
            let mut resp = EmetBytes::empty();
            let rc = emet_explain_cbor(code_str.as_ptr(), code_str.len(), &mut resp);
            assert_eq!(rc, 0, "emet_explain_cbor failed for {code_str}");
            let json = bytes_to_cbor(resp);
            assert_eq!(json.get("ok"), Some(&JsonValue::Bool(true)));
            assert_eq!(json.get("code"), Some(&JsonValue::String(code_str.into())));
            assert!(
                !json
                    .get("title")
                    .and_then(JsonValue::as_str)
                    .unwrap()
                    .is_empty()
            );
            assert!(
                !json
                    .get("cause")
                    .and_then(JsonValue::as_str)
                    .unwrap()
                    .is_empty()
            );
            assert!(
                !json
                    .get("explanation")
                    .and_then(JsonValue::as_str)
                    .unwrap()
                    .is_empty()
            );
            assert!(json.get("example").and_then(JsonValue::as_str).is_some());
            assert!(
                !json
                    .get("text")
                    .and_then(JsonValue::as_str)
                    .unwrap()
                    .is_empty()
            );

            // Also via emet_ide_query_cbor(kind="explain")
            let req = encode_cbor(&JsonValue::Object(vec![
                ("kind".into(), JsonValue::String("explain".into())),
                ("code".into(), JsonValue::String(code_str.into())),
            ]))
            .unwrap();
            let mut ide_resp = EmetBytes::empty();
            let ide_rc = emet_ide_query_cbor(engine, req.as_ptr(), req.len(), &mut ide_resp);
            assert_eq!(ide_rc, 0, "ide explain failed for {code_str}");
            let ide_json = bytes_to_cbor(ide_resp);
            assert_eq!(ide_json.get("ok"), Some(&JsonValue::Bool(true)));
            let result = ide_json.get("result").expect("result object");
            assert_eq!(
                result.get("code"),
                Some(&JsonValue::String(code_str.into()))
            );
            assert_eq!(result.get("text"), json.get("text"));
        }

        // 2. Lowercase normalization ("e02102" -> "E02102")
        let lower = b"e02102";
        let mut resp_lower = EmetBytes::empty();
        assert_eq!(
            emet_explain_cbor(lower.as_ptr(), lower.len(), &mut resp_lower),
            0
        );
        let lower_json = bytes_to_cbor(resp_lower);
        assert_eq!(lower_json.get("ok"), Some(&JsonValue::Bool(true)));
        assert_eq!(
            lower_json.get("code"),
            Some(&JsonValue::String("E02102".into()))
        );

        // 3. Unknown valid-syntax code -> exit 1
        let unknown = b"E99999";
        let mut resp_unk = EmetBytes::empty();
        assert_eq!(
            emet_explain_cbor(unknown.as_ptr(), unknown.len(), &mut resp_unk),
            1
        );
        let unk_json = bytes_to_cbor(resp_unk);
        assert_eq!(unk_json.get("ok"), Some(&JsonValue::Bool(false)));

        let ide_unk_req = encode_cbor(&JsonValue::Object(vec![
            ("kind".into(), JsonValue::String("explain".into())),
            ("code".into(), JsonValue::String("E99999".into())),
        ]))
        .unwrap();
        let mut ide_unk_resp = EmetBytes::empty();
        assert_eq!(
            emet_ide_query_cbor(
                engine,
                ide_unk_req.as_ptr(),
                ide_unk_req.len(),
                &mut ide_unk_resp
            ),
            1
        );
        emet_buffer_free(ide_unk_resp);

        // 4. Empty, malformed, and NULL code inputs -> exit 2
        let mut resp_empty = EmetBytes::empty();
        assert_eq!(emet_explain_cbor(b"".as_ptr(), 0, &mut resp_empty), 2);
        let empty_json = bytes_to_cbor(resp_empty);
        assert_eq!(empty_json.get("ok"), Some(&JsonValue::Bool(false)));

        let mut resp_null = EmetBytes::empty();
        assert_eq!(emet_explain_cbor(std::ptr::null(), 5, &mut resp_null), 2);
        emet_buffer_free(resp_null);

        let bad = b"NOTACODE";
        let mut resp_bad = EmetBytes::empty();
        assert_eq!(emet_explain_cbor(bad.as_ptr(), bad.len(), &mut resp_bad), 2);
        emet_buffer_free(resp_bad);

        let ide_bad_req = encode_cbor(&JsonValue::Object(vec![
            ("kind".into(), JsonValue::String("explain".into())),
            ("code".into(), JsonValue::String("BAD".into())),
        ]))
        .unwrap();
        let mut ide_bad_resp = EmetBytes::empty();
        assert_eq!(
            emet_ide_query_cbor(
                engine,
                ide_bad_req.as_ptr(),
                ide_bad_req.len(),
                &mut ide_bad_resp
            ),
            2
        );
        emet_buffer_free(ide_bad_resp);

        emet_engine_free(engine);
    }
}

#[test]
fn adr0034_a1_c_abi_parity_with_rust_register_host_module() {
    struct ParityHostEffect;
    impl HostEffectHandler for ParityHostEffect {
        fn handle_host_effect(
            &self,
            effect: &str,
            op: &str,
            _args: &[Value],
        ) -> Result<Value, Diagnostic> {
            Ok(Value::String(format!("effect:{effect}.{op}")))
        }
    }

    let mut rust_eng = EmbedEngine::new().with_host_handler(Arc::new(ParityHostEffect));
    // Protected effect rejection parity
    let bad_rust = HostModuleSpec {
        module_name: "golem::bad".into(),
        opaque_types: Vec::new(),
        functions: Vec::new(),
        effects: vec![HostEffectSpec {
            name: "File".into(),
            ops: Vec::new(),
        }],
    };
    assert!(rust_eng.try_register_host_module(bad_rust).is_err());

    let rust_spec = HostModuleSpec {
        module_name: "golem::pdf".into(),
        opaque_types: vec![HostOpaqueTypeSpec {
            name: "PdfDoc".into(),
            type_params: Vec::new(),
        }],
        functions: vec![
            HostFunctionSpec {
                name: "makeDoc".into(),
                signature: "Unit -> PdfDoc".into(),
                arity: 1,
                required_effect: None,
                callback: Arc::new(|_ctx, _args| {
                    Ok(Value::HostOpaque {
                        type_tag: "PdfDoc".into(),
                        handle: 77,
                    })
                }),
            },
            HostFunctionSpec {
                name: "renderDoc".into(),
                signature: "PdfDoc -> String -> String".into(),
                arity: 2,
                required_effect: Some("GolemEnv".into()),
                callback: Arc::new(|_ctx, args| {
                    let s = match &args[1] {
                        Value::String(v) => v.as_str(),
                        _ => "",
                    };
                    Ok(Value::String(format!("v1:golem::pdf:{s}")))
                }),
            },
        ],
        effects: vec![HostEffectSpec {
            name: "GolemEnv".into(),
            ops: vec![HostEffectOpSpec {
                op: "getVar".into(),
                args: vec!["String".into()],
                ret: "String".into(),
            }],
        }],
    };
    rust_eng
        .try_register_host_module(rust_spec)
        .expect("rust try_register_host_module");

    let mut files = BTreeMap::new();
    files.insert(
        "emet.toml".to_owned(),
        "[package]\nname = \"parity\"\nversion = \"0.1.0\"\n".to_owned(),
    );
    files.insert(
        "src/main.emet".to_owned(),
        "\
import golem::pdf::{makeDoc, renderDoc}

pub runDoc :: <GolemEnv> String
runDoc = renderDoc (makeDoc ()) \"Same\"

pub readEnv :: <GolemEnv> String
readEnv = perform GolemEnv.getVar \"K\"
"
        .to_owned(),
    );
    let rust_prog = rust_eng.load_memory_project(&files).expect("rust load");
    let rust_doc = rust_prog
        .call_function("runDoc", Vec::new())
        .expect("rust runDoc")
        .result
        .value;
    let rust_env = rust_prog
        .call_function("readEnv", Vec::new())
        .expect("rust readEnv")
        .result
        .value;

    unsafe {
        let c_eng = emet_engine_new();
        assert_eq!(
            emet_engine_set_host_callback(c_eng, Some(test_host_effect_cb), std::ptr::null_mut()),
            0
        );
        let spec_cbor = host_module_spec_cbor("golem::pdf", "GolemEnv", true);
        let mut diag = EmetBytes::empty();
        assert_eq!(
            emet_engine_register_host_module_cbor(
                c_eng,
                spec_cbor.as_ptr(),
                spec_cbor.len(),
                Some(test_host_fn_cb_v1),
                std::ptr::null_mut(),
                &mut diag,
            ),
            0
        );
        emet_buffer_free(diag);
        let (rc, c_prog, _) = c_load_project(c_eng, &files);
        assert_eq!(rc, 0);
        let (rc_doc, c_doc_resp) = c_call(c_prog, "runDoc", Vec::new());
        assert_eq!(rc_doc, 0);
        let (rc_env, c_env_resp) = c_call(c_prog, "readEnv", Vec::new());
        assert_eq!(rc_env, 0);
        assert_eq!(
            c_doc_resp.get("value"),
            Some(&JsonValue::String(match rust_doc {
                Value::String(s) => s,
                other => panic!("unexpected {other:?}"),
            }))
        );
        assert_eq!(
            c_env_resp.get("value"),
            Some(&JsonValue::String(match rust_env {
                Value::String(s) => s,
                other => panic!("unexpected {other:?}"),
            }))
        );
        emet_program_free(c_prog);
        emet_engine_free(c_eng);
    }
}

#[test]
fn adr0034_a2_p1_p3_p6_golem_style_roundtrip() {
    unsafe {
        let engine = emet_engine_new();
        assert_eq!(
            emet_engine_set_host_callback(engine, Some(test_host_effect_cb), std::ptr::null_mut()),
            0
        );
        let spec_cbor = host_module_spec_cbor("host::pdf", "GolemDoc", true);
        let mut diag = EmetBytes::empty();
        assert_eq!(
            emet_engine_register_host_module_cbor(
                engine,
                spec_cbor.as_ptr(),
                spec_cbor.len(),
                Some(test_host_fn_cb_v1),
                std::ptr::null_mut(),
                &mut diag,
            ),
            0
        );
        emet_buffer_free(diag);

        let mut files = golem_and_entry_project_files();
        files.insert(
            "src/main.emet".to_owned(),
            "\
import golem::types::{Inline}
import package::helper::{buildGolemInline}
import host::pdf::{makeDoc, renderDoc}

pub renderGolem :: <GolemDoc> (Inline, String)
renderGolem = (buildGolemInline \"hello\", renderDoc (makeDoc ()) \"ok\")
"
            .to_owned(),
        );

        let (rc, prog, diag_val) = c_load_project(engine, &files);
        assert_eq!(rc, 0, "load failed: {diag_val:?}");
        let (call_rc, resp) = c_call(prog, "renderGolem", Vec::new());
        assert_eq!(call_rc, 0, "call failed: {resp:?}");

        let tuple_items = resp
            .get("value")
            .and_then(|v| v.get("$tuple"))
            .and_then(JsonValue::as_array)
            .expect("tuple result");
        assert_eq!(
            tuple_items[0].get("$data").and_then(|d| d.get("module")),
            Some(&JsonValue::String("golem::types".into()))
        );
        assert_eq!(tuple_items[1], JsonValue::String("v1:host::pdf:ok".into()));

        // Verify explain C ABI alongside P1 + P3
        let mut exp_buf = EmetBytes::empty();
        assert_eq!(emet_explain_cbor(b"E02102".as_ptr(), 6, &mut exp_buf), 0);
        let exp_json = bytes_to_cbor(exp_buf);
        assert_eq!(exp_json.get("ok"), Some(&JsonValue::Bool(true)));

        emet_program_free(prog);
        emet_engine_free(engine);
    }
}

#[test]
fn adr0034_a3_docs_specs_readme_and_musl_synced() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let adr0034 =
        fs::read_to_string(root.join("docs/adr/0034-c-abi-host-module-data-origin-and-explain.md"))
            .expect("read ADR 0034");
    let specs = fs::read_to_string(root.join("docs/specifications.md")).expect("read specs");
    let roadmap = fs::read_to_string(root.join("docs/roadmap.md")).expect("read roadmap");
    let readme = fs::read_to_string(root.join("README.md")).expect("read README.md");
    let readme_ja = fs::read_to_string(root.join("README.ja.md")).expect("read README.ja.md");
    let header = fs::read_to_string(root.join("include/emet.h")).expect("read include/emet.h");
    let ci_yml = fs::read_to_string(root.join(".github/workflows/ci.yml")).expect("read ci.yml");

    assert!(
        adr0034.contains("\nStatus: accepted\n"),
        "ADR 0034 must have Status: accepted"
    );
    assert!(
        specs.contains("0034-c-abi-host-module-data-origin-and-explain.md"),
        "docs/specifications.md must link to ADR 0034"
    );
    for sym in [
        "emet_bytes_new",
        "EmetHostFnCallback",
        "emet_engine_register_host_module_cbor",
        "emet_engine_unregister_host_module",
        "emet_engine_clear_host_modules",
        "emet_explain_cbor",
    ] {
        assert!(header.contains(sym), "include/emet.h must declare `{sym}`");
        assert!(
            specs.contains(sym),
            "docs/specifications.md must document `{sym}`"
        );
    }
    assert!(
        !roadmap.contains(
            "C ABI ホストモジュール登録、`$data` 定義元付与、および `explain` 公開（未実装）"
        ),
        "docs/roadmap.md must remove implemented ADR 0034 item"
    );
    assert!(
        readme.contains("emet_engine_register_host_module_cbor")
            && readme.contains("emet_explain_cbor"),
        "README.md must mention new C ABI functions"
    );
    assert!(
        readme_ja.contains("emet_engine_register_host_module_cbor")
            && readme_ja.contains("emet_explain_cbor"),
        "README.ja.md must mention new C ABI functions"
    );
    assert!(
        ci_yml.contains("x86_64-unknown-linux-musl") && ci_yml.contains("+crt-static"),
        "ci.yml must preserve static musl contract"
    );
}
