use std::collections::{BTreeMap, BTreeSet};
use std::ffi::c_void;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use emet::cbor::{encode_cbor, parse_cbor};
use emet::compiler::mcore_ir::{FrontendCoreModule, MCORE_BIN_MAGIC};
use emet::diagnostic::{ByteRange, Diagnostic, DiagnosticCode, Span};
use emet::embed::{
    EmbedEngine, HostCallContext, HostEffectOpSpec, HostEffectSpec, HostFunctionSpec,
    HostModuleSpec, HostOpaqueTypeSpec, MemorySourceProvider, OsSourceProvider, SourceProvider,
    code_actions_at, completions_at, definition_at, document_symbols, format_text, hover_at,
    lint_project, references_at, rename_at, semantic_tokens, type_definition_at,
};
use emet::eval::{EvalConfig, HostEffectHandler, Value};
use emet::explain::{DiagnosticRegistry, run_explain};
use emet::ffi::{
    EmetBytes, EmetEngine, EmetProgram, emet_buffer_free, emet_call_cbor, emet_engine_free,
    emet_engine_new, emet_engine_set_host_callback, emet_ide_query_cbor, emet_load_memory_project,
    emet_program_free,
};
use emet::json::JsonValue;
use emet::lint::lint_project_with_provider;
use emet::module::resolve_project_with_provider;
use emet::numeric::BigInt;

fn unique_temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!(
        "emet_adr0024_{label}_{}_{nanos}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn three_module_project_files() -> BTreeMap<String, String> {
    let mut files = BTreeMap::new();
    files.insert(
        "emet.toml".to_owned(),
        "[package]\nname = \"demo_app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n".to_owned(),
    );
    files.insert(
        "src/math.emet".to_owned(),
        "\
pub(package) step :: Int -> Int
step x = x + 1

pub doubleStep :: Int -> Int
doubleStep x = step (step x)
"
        .to_owned(),
    );
    files.insert(
        "src/util.emet".to_owned(),
        "\
import package::math

pub combine :: Int -> Int -> Int
combine a b = math.doubleStep a + math.step b
"
        .to_owned(),
    );
    files.insert(
        "src/main.emet".to_owned(),
        "\
import package::util::{combine}

pub compute :: Int -> Int -> Int
compute x y = combine x y

pub main :: Int
main = compute 10 20
"
        .to_owned(),
    );
    files
}

#[test]
fn adr0024_i1_memory_source_provider_matches_disk_resolution_and_eval() {
    let files = three_module_project_files();
    let dir = unique_temp_dir("i1_equiv");
    for (rel, content) in &files {
        let full = dir.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(&full, content).expect("write project file");
    }

    let mem = MemorySourceProvider::from_files(files.clone()).expect("memory provider");
    let disk = OsSourceProvider::new();

    // Containment checks reject traversal and absolute outside-root paths.
    assert!(mem.read_file(Path::new("../secret")).is_err());
    assert!(mem.read_file(Path::new("/etc/passwd")).is_err());
    assert!(
        mem.resolve_contained(Path::new(""), Path::new("../escape.emet"))
            .is_err()
    );
    assert!(
        mem.resolve_contained(Path::new(""), Path::new("/abs.emet"))
            .is_err()
    );

    let disk_res = resolve_project_with_provider(&dir, &disk);
    let mem_res = resolve_project_with_provider(Path::new(""), &mem);
    assert_eq!(disk_res.topological_order, mem_res.topological_order);
    assert_eq!(disk_res.module_files, mem_res.module_files);
    assert_eq!(
        disk_res
            .diagnostics
            .resolve()
            .into_iter()
            .map(|d| (d.code(), d.message().to_owned()))
            .collect::<Vec<_>>(),
        mem_res
            .diagnostics
            .resolve()
            .into_iter()
            .map(|d| (d.code(), d.message().to_owned()))
            .collect::<Vec<_>>(),
    );

    let engine = EmbedEngine::new();
    let disk_prog = engine.load_project(&dir, &disk).expect("load disk project");
    let mem_prog = engine
        .load_project(Path::new(""), &mem)
        .expect("load mem project");

    let disk_out = disk_prog
        .call_function("main", vec![])
        .expect("eval disk main");
    let mem_out = mem_prog
        .call_function("main", vec![])
        .expect("eval mem main");
    assert_eq!(disk_out.result.value, mem_out.result.value);
    assert_eq!(disk_out.result.stats, mem_out.result.stats);
    assert_eq!(disk_out.result.value, Value::Int(BigInt::from_i64(33)));

    // Error equivalence: visibility violation produces identical diagnostics on disk vs memory.
    let mut bad_files = files;
    bad_files.insert(
        "src/secret.emet".to_owned(),
        "hidden :: Int -> Int\nhidden x = x + 1\n".to_owned(),
    );
    bad_files.insert(
        "src/main.emet".to_owned(),
        "import package::secret::{hidden}\n\nmain :: Int\nmain = hidden 1\n".to_owned(),
    );
    fs::write(dir.join("src/secret.emet"), &bad_files["src/secret.emet"]).expect("write secret");
    fs::write(dir.join("src/main.emet"), &bad_files["src/main.emet"]).expect("write main");
    let bad_mem = MemorySourceProvider::from_files(bad_files).expect("bad mem");

    let disk_lint = lint_project_with_provider(&dir, &disk);
    let mem_lint = lint_project_with_provider(Path::new(""), &bad_mem);
    let disk_codes: Vec<_> = disk_lint
        .resolve()
        .into_iter()
        .map(|d| (d.code(), d.span().file.clone(), d.message().to_owned()))
        .collect();
    let mem_codes: Vec<_> = mem_lint
        .resolve()
        .into_iter()
        .map(|d| (d.code(), d.span().file.clone(), d.message().to_owned()))
        .collect();
    assert_eq!(disk_codes, mem_codes);
    assert!(!disk_codes.is_empty());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0024_i2_max_return_spread_halts_with_e04107_without_exponential_expansion() {
    let mut files = BTreeMap::new();
    files.insert(
        "emet.toml".to_owned(),
        "[package]\nname = \"spread_test\"\nversion = \"0.1.0\"\n".to_owned(),
    );
    files.insert(
        "src/main.emet".to_owned(),
        "\
import std::List

dup :: Int -> List Int -> List Int
dup 0 xs = xs
dup n xs = dup (n - 1) (xs ++ xs)

pub explode :: List Int
explode = dup 40 [1]

pub takePrefix :: List Int
takePrefix = take 5 (dup 40 [1])

pub exactThree :: List Int
exactThree = [1, 2, 3]
"
        .to_owned(),
    );

    // Spread of [1, 2, 3]: 1 (list) + 3 * (1 cons + 1 scalar) = 7.
    let exact_cfg = EvalConfig {
        max_return_spread: Some(7),
        ..EvalConfig::default()
    };
    let engine = EmbedEngine::new().with_eval_config(exact_cfg);
    let prog = engine
        .load_memory_project(&files)
        .expect("load spread_test");

    let ok_exact = prog
        .call_function("exactThree", vec![])
        .expect("exact spread 7 succeeds");
    assert_eq!(
        ok_exact.result.value,
        Value::List(vec![
            Value::Int(BigInt::from_i64(1)),
            Value::Int(BigInt::from_i64(2)),
            Value::Int(BigInt::from_i64(3)),
        ])
    );

    // One under exact spread fails with E04107.
    let tight_cfg = EvalConfig {
        max_return_spread: Some(6),
        ..EvalConfig::default()
    };
    let err_tight = prog
        .call_function_with_config("exactThree", vec![], &tight_cfg)
        .expect_err("spread 7 > 6 must fail with E04107");
    assert_eq!(
        err_tight.resolve()[0].code(),
        DiagnosticCode::from_static("E04107")
    );

    // Doubling 40 times (2^40 elements!) must terminate cleanly in O(limit) with E04107 without OOM.
    let bounded_cfg = EvalConfig {
        max_return_spread: Some(128),
        ..EvalConfig::default()
    };
    let err_explode = prog
        .call_function_with_config("explode", vec![], &bounded_cfg)
        .expect_err("2^40 list must halt with E04107");
    assert_eq!(
        err_explode.resolve()[0].code(),
        DiagnosticCode::from_static("E04107")
    );

    // Taking only 5 elements from the 2^40 shared DAG stays within spread=128 and succeeds!
    let ok_prefix = prog
        .call_function_with_config("takePrefix", vec![], &bounded_cfg)
        .expect("take 5 from 2^40 list succeeds");
    assert_eq!(
        ok_prefix.result.value,
        Value::List(vec![Value::Int(BigInt::from_i64(1)); 5])
    );
}

struct ReentrantSettingHandler {
    inner_prog: Arc<std::sync::Mutex<Option<emet::embed::LoadedProgram>>>,
}

impl HostEffectHandler for ReentrantSettingHandler {
    fn handle_host_effect(
        &self,
        effect: &str,
        op: &str,
        args: &[Value],
    ) -> Result<Value, Diagnostic> {
        match (effect, op, args) {
            ("Setting", "getSetting", [Value::String(k)]) => Ok(Value::String(format!("val:{k}"))),
            ("Setting", "reenterSpin", []) => {
                let guard = self.inner_prog.lock().expect("lock");
                if let Some(prog) = guard.as_ref() {
                    // Re-entrant call tries a huge step budget, but must inherit caller's remaining budget!
                    let huge_cfg = EvalConfig {
                        step_limit: 10_000_000,
                        ..EvalConfig::default()
                    };
                    prog.call_function_with_config(
                        "spin",
                        vec![Value::Int(BigInt::from_i64(500))],
                        &huge_cfg,
                    )
                    .map(|o| o.result.value)
                    .map_err(|bag| bag.resolve().into_iter().next().unwrap())
                } else {
                    Ok(Value::Int(BigInt::from_i64(0)))
                }
            }
            _ => Err(Diagnostic::error(
                DiagnosticCode::from_static("E04001"),
                Span::new("<host>", 1, 1, ByteRange::new(0, 0)),
                format!("unexpected effect {effect}.{op}"),
            )),
        }
    }
}

#[test]
fn adr0024_i3_host_opaque_and_custom_host_module_roundtrip_without_fs() {
    let calls = Arc::new(AtomicU64::new(0));
    let calls_ref = Arc::clone(&calls);

    let host_mod = HostModuleSpec {
        module_name: "Golem".to_owned(),
        opaque_types: vec![HostOpaqueTypeSpec {
            name: "PdfDoc".to_owned(),
            type_params: Vec::new(),
        }],
        functions: vec![
            HostFunctionSpec {
                name: "tagOf".to_owned(),
                signature: "PdfDoc -> Int".to_owned(),
                arity: 1,
                required_effect: None,
                callback: Arc::new(move |_ctx: &mut HostCallContext<'_>, args: &[Value]| {
                    calls_ref.fetch_add(1, Ordering::Relaxed);
                    match args {
                        [Value::HostOpaque { type_tag, handle }] if type_tag == "PdfDoc" => {
                            Ok(Value::Int(BigInt::from_i64(*handle as i64)))
                        }
                        _ => Err(Box::new(Diagnostic::error(
                            DiagnosticCode::from_static("E02101"),
                            Span::new("<host>", 1, 1, ByteRange::new(0, 0)),
                            "expected PdfDoc HostOpaque",
                        ))),
                    }
                }),
            },
            HostFunctionSpec {
                name: "panicBoom".to_owned(),
                signature: "Int -> Int".to_owned(),
                arity: 1,
                required_effect: None,
                callback: Arc::new(|_ctx, _args| {
                    panic!("simulated host callback panic");
                }),
            },
        ],
        effects: vec![HostEffectSpec {
            name: "Setting".to_owned(),
            ops: vec![
                HostEffectOpSpec {
                    op: "getSetting".to_owned(),
                    args: vec!["String".to_owned()],
                    ret: "String".to_owned(),
                },
                HostEffectOpSpec {
                    op: "reenterSpin".to_owned(),
                    args: Vec::new(),
                    ret: "Int".to_owned(),
                },
            ],
        }],
    };

    let shared_prog = Arc::new(std::sync::Mutex::new(None));
    let handler = Arc::new(ReentrantSettingHandler {
        inner_prog: Arc::clone(&shared_prog),
    });

    let mut allowed = BTreeSet::new();
    allowed.insert("Setting".to_owned());

    let engine = EmbedEngine::new()
        .with_host_module(host_mod)
        .with_host_handler(handler)
        .with_eval_config(EvalConfig {
            allowed_effects: Some(allowed),
            ..EvalConfig::default()
        });

    let mut files = BTreeMap::new();
    files.insert(
        "emet.toml".to_owned(),
        "[package]\nname = \"golem_host\"\nversion = \"0.1.0\"\n".to_owned(),
    );
    files.insert(
        "src/main.emet".to_owned(),
        "\
import Golem

pub passthrough :: PdfDoc -> <Setting> (PdfDoc, Int, String)
passthrough doc = (doc, Golem.tagOf doc, perform Setting.getSetting \"paper\")

pub spin :: Int -> Int
spin 0 = 0
spin n = spin (n - 1)

pub callSpinViaHost :: <Setting> Int
callSpinViaHost = perform Setting.reenterSpin

pub callPanic :: Int -> Int
callPanic x = Golem.panicBoom x
"
        .to_owned(),
    );

    let prog = engine
        .load_memory_project(&files)
        .expect("load host project");

    // HostOpaque roundtrip without touching OS fs/stdio.
    let opaque = Value::HostOpaque {
        type_tag: "PdfDoc".to_owned(),
        handle: 777,
    };
    let res = prog
        .call_function("passthrough", vec![opaque.clone()])
        .expect("passthrough succeeds");
    assert_eq!(
        res.result.value,
        Value::Tuple(vec![
            opaque,
            Value::Int(BigInt::from_i64(777)),
            Value::String("val:paper".to_owned()),
        ])
    );
    assert_eq!(calls.load(Ordering::Relaxed), 1);

    // Load-time allowed_effects rejects `<File>` when loading with restricted engine (ADR 0035).
    let mut denied_files = BTreeMap::new();
    denied_files.insert(
        "emet.toml".to_owned(),
        "[package]\nname = \"golem_host_denied\"\nversion = \"0.1.0\"\n".to_owned(),
    );
    denied_files.insert(
        "src/main.emet".to_owned(),
        "\
pub callDeniedFile :: <File> String
callDeniedFile = perform File.read \"/etc/passwd\"
"
        .to_owned(),
    );
    let load_denied = engine
        .load_memory_project(&denied_files)
        .expect_err("File must be rejected at load time by allowed_effects");
    assert_eq!(
        load_denied.resolve()[0].code(),
        DiagnosticCode::from_static("E04010")
    );

    // Allowed-effect sandbox also blocks File.read at runtime when loaded without load-time restriction.
    let denied_prog = EmbedEngine::new()
        .load_memory_project(&denied_files)
        .expect("load unrestricted project");
    let denied = denied_prog
        .call_function_with_config("callDeniedFile", vec![], engine.eval_config())
        .expect_err("File must be blocked at runtime by allowed_effects");
    assert_eq!(
        denied.resolve()[0].code(),
        DiagnosticCode::from_static("E04001")
    );

    // Panic in host callback is converted to structured diagnostic rather than unwinding.
    let panic_err = prog
        .call_function("callPanic", vec![Value::Int(BigInt::from_i64(1))])
        .expect_err("host panic converts to diagnostic");
    assert!(
        panic_err
            .resolve()
            .iter()
            .any(|d| d.message().contains("simulated host callback panic"))
    );

    // Re-entrant host call inherits parent's remaining step_limit!
    {
        let mut guard = shared_prog.lock().expect("lock");
        *guard = Some(engine.load_memory_project(&files).expect("load inner prog"));
    }
    let tight_steps = EvalConfig {
        step_limit: 50,
        ..engine.eval_config().clone()
    };
    let step_err = prog
        .call_function_with_config("callSpinViaHost", vec![], &tight_steps)
        .expect_err("re-entrant spin(500) must exceed parent step_limit=50");
    assert_eq!(
        step_err.resolve()[0].code(),
        DiagnosticCode::from_static("E04100")
    );
}

unsafe extern "C" fn test_c_host_callback(
    user_data: *mut c_void,
    effect_ptr: *const u8,
    effect_len: usize,
    op_ptr: *const u8,
    op_len: usize,
    args_cbor_ptr: *const u8,
    args_cbor_len: usize,
    out_result_cbor: *mut EmetBytes,
) -> i32 {
    unsafe {
        if !user_data.is_null() {
            let counter = &*(user_data as *const AtomicU64);
            counter.fetch_add(1, Ordering::Relaxed);
        }
        let effect =
            std::str::from_utf8(std::slice::from_raw_parts(effect_ptr, effect_len)).unwrap_or("");
        let op = std::str::from_utf8(std::slice::from_raw_parts(op_ptr, op_len)).unwrap_or("");
        let args_slice = std::slice::from_raw_parts(args_cbor_ptr, args_cbor_len);
        let _args = parse_cbor(args_slice).expect("valid args cbor");

        let resp = if effect == "Console" && op == "readLine" {
            JsonValue::String("from-c-abi".to_owned())
        } else {
            JsonValue::Null
        };
        let encoded = encode_cbor(&resp).expect("encode resp");
        let mut v = encoded;
        let ptr = v.as_mut_ptr();
        let len = v.len();
        let cap = v.capacity();
        std::mem::forget(v);
        *out_result_cbor = EmetBytes { ptr, len, cap };
        0
    }
}

#[test]
fn adr0024_i4_c_abi_lifecycle_cbor_calls_host_callback_ide_query_and_free() {
    unsafe {
        let engine: *mut EmetEngine = emet_engine_new();
        assert!(!engine.is_null());

        let cb_hits = AtomicU64::new(0);
        let cb_rc = emet_engine_set_host_callback(
            engine,
            Some(test_c_host_callback),
            (&cb_hits as *const AtomicU64).cast_mut().cast(),
        );
        assert_eq!(cb_rc, 0);

        let files_obj = JsonValue::Object(vec![
            (
                "emet.toml".into(),
                JsonValue::String("[package]\nname = \"ffi_demo\"\nversion = \"0.1.0\"\n".into()),
            ),
            (
                "src/main.emet".into(),
                JsonValue::String(
                    "\
pub addOne :: Int -> Int
addOne x = x + 1

pub greetHost :: <Console> String
greetHost = perform Console.readLine ()
"
                    .into(),
                ),
            ),
        ]);
        let files_cbor = encode_cbor(&files_obj).expect("encode files cbor");

        let mut prog: *mut EmetProgram = std::ptr::null_mut();
        let mut diag_buf = EmetBytes::empty();
        let rc = emet_load_memory_project(
            engine,
            files_cbor.as_ptr(),
            files_cbor.len(),
            &mut prog,
            &mut diag_buf,
        );
        assert_eq!(rc, 0);
        assert!(!prog.is_null());
        emet_buffer_free(diag_buf);

        // 1. Normal function call via CBOR
        let call_req = encode_cbor(&JsonValue::Object(vec![
            ("fn".into(), JsonValue::String("addOne".into())),
            (
                "args".into(),
                JsonValue::Array(vec![JsonValue::Number("41".into())]),
            ),
        ]))
        .expect("encode call req");
        let mut resp_buf = EmetBytes::empty();
        let call_rc = emet_call_cbor(prog, call_req.as_ptr(), call_req.len(), &mut resp_buf);
        assert_eq!(call_rc, 0);
        let resp_slice = std::slice::from_raw_parts(resp_buf.ptr, resp_buf.len);
        let resp_val = parse_cbor(resp_slice).expect("decode call resp");
        assert_eq!(resp_val.get("ok"), Some(&JsonValue::Bool(true)));
        assert_eq!(resp_val.get("value"), Some(&JsonValue::Number("42".into())));
        emet_buffer_free(resp_buf);

        // 2. Host callback invocation across C ABI
        let host_req = encode_cbor(&JsonValue::Object(vec![
            ("fn".into(), JsonValue::String("greetHost".into())),
            ("args".into(), JsonValue::Array(Vec::new())),
        ]))
        .expect("encode host req");
        let mut host_resp_buf = EmetBytes::empty();
        let host_rc = emet_call_cbor(prog, host_req.as_ptr(), host_req.len(), &mut host_resp_buf);
        assert_eq!(host_rc, 0);
        let host_resp = parse_cbor(std::slice::from_raw_parts(
            host_resp_buf.ptr,
            host_resp_buf.len,
        ))
        .expect("decode host resp");
        assert_eq!(
            host_resp.get("value"),
            Some(&JsonValue::String("from-c-abi".into()))
        );
        assert_eq!(cb_hits.load(Ordering::Relaxed), 1);
        emet_buffer_free(host_resp_buf);

        // 3. Structured error on unknown function
        let bad_req = encode_cbor(&JsonValue::Object(vec![
            ("fn".into(), JsonValue::String("missingFn".into())),
            ("args".into(), JsonValue::Array(Vec::new())),
        ]))
        .expect("encode bad req");
        let mut bad_resp_buf = EmetBytes::empty();
        let bad_rc = emet_call_cbor(prog, bad_req.as_ptr(), bad_req.len(), &mut bad_resp_buf);
        assert_ne!(bad_rc, 0);
        let bad_resp = parse_cbor(std::slice::from_raw_parts(
            bad_resp_buf.ptr,
            bad_resp_buf.len,
        ))
        .expect("decode bad resp");
        assert_eq!(bad_resp.get("ok"), Some(&JsonValue::Bool(false)));
        emet_buffer_free(bad_resp_buf);

        // 4. IDE query over C ABI (format + hover)
        let fmt_req = encode_cbor(&JsonValue::Object(vec![
            ("kind".into(), JsonValue::String("format".into())),
            ("file".into(), JsonValue::String("src/main.emet".into())),
            (
                "source".into(),
                JsonValue::String("f::Int->Int\nf x=x+1\n".into()),
            ),
        ]))
        .expect("encode fmt req");
        let mut fmt_buf = EmetBytes::empty();
        let fmt_rc = emet_ide_query_cbor(engine, fmt_req.as_ptr(), fmt_req.len(), &mut fmt_buf);
        assert_eq!(fmt_rc, 0);
        let fmt_resp =
            parse_cbor(std::slice::from_raw_parts(fmt_buf.ptr, fmt_buf.len)).expect("fmt cbor");
        assert_eq!(fmt_resp.get("ok"), Some(&JsonValue::Bool(true)));
        assert_eq!(
            fmt_resp.get("result"),
            Some(&JsonValue::String("f :: Int -> Int\nf x = x + 1\n".into()))
        );
        emet_buffer_free(fmt_buf);

        // Null & empty safety checks
        emet_buffer_free(EmetBytes::empty());
        emet_program_free(prog);
        emet_program_free(std::ptr::null_mut());
        emet_engine_free(engine);
        emet_engine_free(std::ptr::null_mut());
    }
}

#[test]
fn adr0024_a1_embed_engine_loaded_program_multi_call_and_emit_mcore_ir() {
    let files = three_module_project_files();
    let engine = EmbedEngine::new();
    let prog = engine
        .load_memory_project(&files)
        .expect("load 3-module project");

    let export_names: Vec<&str> = prog.exports().iter().map(|e| e.name.as_str()).collect();
    assert!(export_names.contains(&"compute"));
    assert!(export_names.contains(&"main"));

    let r1 = prog
        .call_function(
            "compute",
            vec![
                Value::Int(BigInt::from_i64(1)),
                Value::Int(BigInt::from_i64(2)),
            ],
        )
        .expect("first call");
    let r2 = prog
        .call_function(
            "compute",
            vec![
                Value::Int(BigInt::from_i64(5)),
                Value::Int(BigInt::from_i64(7)),
            ],
        )
        .expect("second call");
    assert_eq!(r1.result.value, Value::Int(BigInt::from_i64(6)));
    assert_eq!(r2.result.value, Value::Int(BigInt::from_i64(15)));

    let mcor_bytes = prog.emit_mcore_ir(true).expect("emit mcore-ir bytes");
    assert!(mcor_bytes.starts_with(MCORE_BIN_MAGIC));
    let decoded = FrontendCoreModule::from_binary_bytes(&mcor_bytes).expect("decode MCOR");
    assert!(!decoded.funcs.is_empty());

    let mem = MemorySourceProvider::from_files(files).expect("mem provider");
    let engine_mcor = engine
        .emit_mcore_ir(Path::new(""), &mem, true)
        .expect("engine emit mcore-ir");
    assert_eq!(mcor_bytes, engine_mcor);
}

#[test]
fn adr0024_a2_e04107_explain_and_all_pure_ide_facade_methods() {
    let registry = DiagnosticRegistry::builtin();
    let code = DiagnosticCode::from_static("E04107");
    assert!(registry.get(code).is_some(), "E04107 must be registered");
    let explain = run_explain(registry, &["E04107".to_owned()]);
    assert_eq!(explain.exit_code, 0);
    assert!(explain.stdout.contains("E04107"));

    // format_text
    let formatted = format_text("Main.emet", "inc::Int->Int\ninc x=x+1\n").expect("format");
    assert_eq!(formatted, "inc :: Int -> Int\ninc x = x + 1\n");

    let mut files = BTreeMap::new();
    files.insert(
        "emet.toml".to_owned(),
        "[package]\nname = \"ide_demo\"\nversion = \"0.1.0\"\n".to_owned(),
    );
    files.insert(
        "src/helper.emet".to_owned(),
        "pub helper :: Int -> Int\nhelper n = n + 10\n".to_owned(),
    );
    files.insert(
        "src/main.emet".to_owned(),
        "\
import package::helper
import std::List

data Box = Box Int

applyBox :: Box -> Int -> Int
applyBox (Box v) unusedArg = helper v + v
  where {
    dead = 1
  }

pub main :: Int
main = applyBox (Box 5) 0
"
        .to_owned(),
    );

    // lint_project
    let lint_bag = lint_project(&files);
    let lint_codes: BTreeSet<DiagnosticCode> =
        lint_bag.resolve().into_iter().map(|d| d.code()).collect();
    assert!(lint_codes.contains(&DiagnosticCode::from_static("E07101"))); // unused std::List
    assert!(lint_codes.contains(&DiagnosticCode::from_static("E07102"))); // unusedArg
    assert!(lint_codes.contains(&DiagnosticCode::from_static("E02109"))); // dead where

    // semantic_tokens & document_symbols
    let sem = semantic_tokens(&files, "src/main.emet");
    assert!(!sem.is_empty());
    let syms = document_symbols(&files, "src/main.emet");
    assert!(syms.iter().any(|s| s.name == "Box"));
    assert!(syms.iter().any(|s| s.name == "applyBox"));
    assert!(syms.iter().any(|s| s.name == "main"));

    // hover_at on `helper` call (line 6, col 30: `applyBox (Box v) unusedArg = helper v + v`)
    let hover = hover_at(&files, "src/main.emet", 6, 30).expect("hover on helper");
    assert!(hover.contents.contains("Int"));

    // definition_at on `helper` -> points into `src/helper.emet`
    let def = definition_at(&files, "src/main.emet", 6, 30).expect("def of helper");
    assert_eq!(def.file, "src/helper.emet");

    // type_definition_at on `Box` constructor in `applyBox (Box v)`
    let tdef = type_definition_at(&files, "src/main.emet", 6, 11);
    assert!(!tdef.is_empty());

    // references_at on `v` (line 6, col 14)
    let refs = references_at(&files, "src/main.emet", 6, 14, true);
    assert!(refs.len() >= 2);

    // completions_at
    let comps = completions_at(&files, "src/main.emet", 6, 30);
    assert!(!comps.is_empty());

    // rename_at on `helper` -> edits both `src/helper.emet` and `src/main.emet`
    let rename_edits = rename_at(&files, "src/main.emet", 6, 30, "assist").expect("rename helper");
    assert!(rename_edits.contains_key("src/helper.emet"));
    assert!(rename_edits.contains_key("src/main.emet"));

    // code_actions_at on unusedArg (line 6) -> suggests `_unusedArg`
    let actions = code_actions_at(&files, "src/main.emet", 6, 0, 6, 40);
    assert!(!actions.is_empty());
}

#[test]
fn adr0025_i1_adr0024_a3_cargo_lib_crate_types_include_header_and_zero_deps() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cargo_toml = fs::read_to_string(root.join("Cargo.toml")).expect("read Cargo.toml");
    assert!(cargo_toml.contains("[lib]"));
    assert!(cargo_toml.contains("crate-type = [\"rlib\", \"staticlib\", \"cdylib\"]"));
    let deps_section = cargo_toml
        .split("[dependencies]")
        .nth(1)
        .expect("[dependencies]")
        .split('[')
        .next()
        .unwrap_or("");
    for line in deps_section.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let key = trimmed.split('=').next().unwrap_or("").trim();
        assert!(
            matches!(key, "mimoid" | "mimoid-hs"),
            "only zero-dep `mimoid` / `mimoid-hs` are permitted in `[dependencies]`: {deps_section}"
        );
    }

    let header = fs::read_to_string(root.join("include/emet.h")).expect("read include/emet.h");
    for sym in [
        "emet_engine_new",
        "emet_engine_free",
        "emet_load_memory_project",
        "emet_program_free",
        "emet_call_cbor",
        "emet_compile_cbor",
        "emet_ide_query_cbor",
        "emet_buffer_free",
    ] {
        assert!(header.contains(sym), "include/emet.h must declare `{sym}`");
    }
}
