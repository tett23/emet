//! Emet ADR 0181: dynamic handler composition and effect identity.

use emet::check::check_module;
use emet::compiler::mcore_ir::{
    EffectKeyArgExpr, EffectKeyMatchExpr, FrontendCoreModule, FrontendExpr, FrontendValType,
    compile_source_to_mcore_ir,
};
use emet::compiler::{BuildConfig, EmitKind, TargetTriple, compile_package_to_artifacts};
use emet::diagnostic::{DiagnosticBag, DiagnosticCode};
use emet::eval::{EvalConfig, Value, compile_and_eval};
use emet::numeric::BigInt;
use emet::syntax::parse_module;
use std::fs;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

#[path = "support/wasmtime.rs"]
mod wasmtime;

#[path = "support/native_spawn.rs"]
mod native_spawn;

const OVERRIDDEN_HANDLER: &str = r#"
effect Count { tick :: Int -> Int }

inner :: Int -> Int
inner n = handle (perform tick n) with {
  return x -> x
  tick x -> resume (x + 100)
}

outer :: Int -> Int
outer n = handle (inner n + perform tick n) with {
  return x -> x
  tick x -> resume (x + 10)
}

pub main :: Int
main = outer 1
"#;

const DISTINCT_ARGUMENTS: &str = r#"
effect Tagged tag { ask :: Int -> Int }

intAsk :: Unit -> <Tagged Int> Int
intAsk () = perform ask 1

stringAsk :: Unit -> <Tagged String> Int
stringAsk () = perform ask 2

pub main :: Int
main = handle (handle (intAsk () * 1000 + stringAsk ()) with {
  return x -> x
  ask x -> resume (x + 100)
}) with {
  return x -> x
  ask x -> resume (x + 10)
}
"#;

const WHERE_EFFECT_HANDLER: &str = r#"
effect Tagged tag { ask :: Unit -> Int }
askLocal :: Unit -> <Tagged Int> Int
askLocal () = inner () where { inner _ = perform ask () }
pub main :: Int
main = handle askLocal () with { ask () -> resume 15 }
"#;

const WHERE_FORWARD_EFFECT: &str = r#"
effect Tagged tag { ask :: tag -> Int }
askOnce :: a -> <Tagged a> Int
askOnce tag = perform ask tag
forward :: a -> <Tagged a> Int
forward tag = inner tag where { inner value = askOnce value }
pub main :: Int
main = handle forward 1 with { ask _ -> resume 42 }
"#;

const POLYMORPHIC_ARGUMENTS: &str = r#"
effect Tagged tag { ask :: tag -> Int }

askOnce :: a -> <Tagged a> Int
askOnce tag = perform ask tag

pub main :: Int
main = handle (handle (askOnce 1 * 1000 + askOnce "text") with {
  return value -> value
  ask _ -> resume 101
}) with {
  return value -> value
  ask _ -> resume 12
}
"#;

const CALLBACK_ARGUMENTS: &str = r#"
effect Tagged tag { ask :: tag -> Int }

askOnce :: a -> <Tagged a> Int
askOnce tag = perform ask tag

apply :: (a -> <Tagged a> Int) -> a -> <Tagged a> Int
apply callback tag = callback tag

pub main :: Int
main = handle (handle (apply askOnce 1 * 1000 + apply askOnce "text") with {
  return value -> value
  ask _ -> resume 101
}) with {
  return value -> value
  ask _ -> resume 12
}
"#;

const ESCAPING_CLOSURE: &str = r#"
effect Tagged tag { ask :: tag -> Int }

make :: a -> (Unit -> <Tagged a> Int)
make tag = \() -> perform ask tag

one :: Int
one = 1

intRun :: Unit -> <Tagged Int> Int
intRun () = (make one) ()

stringRun :: Unit -> <Tagged String> Int
stringRun () = (make "text") ()

pub main :: Int
main = handle (handle (intRun () * 1000 + stringRun ()) with {
  return value -> value
  ask _ -> resume 101
}) with {
  return value -> value
  ask _ -> resume 12
}
"#;

const RECURSIVE_ARGUMENTS: &str = r#"
effect Tagged tag { ask :: tag -> Int }

repeatAsk :: a -> Int -> <Tagged a> Int
repeatAsk tag 0 = perform ask tag
repeatAsk tag count = repeatAsk tag (count - 1)

pub main :: Int
main = handle (handle (repeatAsk 1 1 * 1000 + repeatAsk "text" 1) with {
  return value -> value
  ask _ -> resume 101
}) with {
  return value -> value
  ask _ -> resume 12
}
"#;

fn frontend_any(expr: &FrontendExpr, pred: &impl Fn(&FrontendExpr) -> bool) -> bool {
    if pred(expr) {
        return true;
    }
    match expr {
        FrontendExpr::Let { value, body, .. }
        | FrontendExpr::LetThunk { value, body, .. }
        | FrontendExpr::TryCatch {
            body: value,
            handler: body,
            ..
        }
        | FrontendExpr::RecordSet {
            record: value,
            value: body,
            ..
        }
        | FrontendExpr::While { cond: value, body } => {
            frontend_any(value, pred) || frontend_any(body, pred)
        }
        FrontendExpr::LetRec { bindings, body } => {
            bindings.iter().any(|b| frontend_any(&b.value, pred)) || frontend_any(body, pred)
        }
        FrontendExpr::Join { body, cont, .. } => {
            frontend_any(body, pred) || frontend_any(cont, pred)
        }
        FrontendExpr::Force(value)
        | FrontendExpr::Resume(value)
        | FrontendExpr::Throw(value)
        | FrontendExpr::RecordGet { record: value, .. }
        | FrontendExpr::Assume { body: value, .. } => frontend_any(value, pred),
        FrontendExpr::Jump { args, .. }
        | FrontendExpr::Prim { args, .. }
        | FrontendExpr::MakeCon { fields: args, .. }
        | FrontendExpr::App { args, .. }
        | FrontendExpr::BuiltinCall { args, .. }
        | FrontendExpr::Closure { captures: args, .. }
        | FrontendExpr::HostCall { args, .. }
        | FrontendExpr::Perform { args, .. } => args.iter().any(|a| frontend_any(a, pred)),
        FrontendExpr::CallClosure { closure, args, .. } => {
            frontend_any(closure, pred) || args.iter().any(|a| frontend_any(a, pred))
        }
        FrontendExpr::Case {
            scrutinee,
            alts,
            default,
        } => {
            frontend_any(scrutinee, pred)
                || alts.iter().any(|a| frontend_any(&a.body, pred))
                || default.as_ref().is_some_and(|d| frontend_any(d, pred))
        }
        FrontendExpr::If {
            cond,
            then_br,
            else_br,
        } => frontend_any(cond, pred) || frontend_any(then_br, pred) || frontend_any(else_br, pred),
        FrontendExpr::Handle {
            body,
            handlers,
            ret,
        } => {
            frontend_any(body, pred)
                || handlers.iter().any(|h| frontend_any(&h.body, pred))
                || ret.as_ref().is_some_and(|(_, r)| frontend_any(r, pred))
        }
        FrontendExpr::RecordMake { fields } => fields.iter().any(|(_, v)| frontend_any(v, pred)),
        _ => false,
    }
}

fn output_within(command: &mut Command, limit: Duration) -> Result<Output, String> {
    let start = Instant::now();
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = native_spawn::spawn(command).map_err(|err| err.to_string())?;
    while child.try_wait().map_err(|err| err.to_string())?.is_none() {
        if start.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("artifact did not exit within {limit:?}"));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    child.wait_with_output().map_err(|err| err.to_string())
}

#[test]
fn adr0181_i5_deeper_handler_overrides_and_outer_handler_resumes() {
    let result = compile_and_eval(
        "main.emet",
        OVERRIDDEN_HANDLER,
        "main",
        vec![],
        &EvalConfig::default(),
    )
    .expect("both handler scopes type-check and evaluate");
    assert_eq!(result.value, Value::Int(BigInt::from_i64(112)));
}

#[test]
fn adr0181_a3_evaluator_native_and_wasm_select_the_same_handler() {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "emet_adr0181_{}_{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(dir.join("src")).expect("create project directory");
    fs::write(
        dir.join("emet.toml"),
        "[package]\nname = \"handlers\"\nversion = \"0.1.0\"\n",
    )
    .expect("write manifest");

    let native_target = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some(TargetTriple::Aarch64AppleDarwin)
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        Some(TargetTriple::Aarch64UnknownLinuxGnu)
    } else if cfg!(all(
        target_os = "linux",
        target_arch = "x86_64",
        target_env = "gnu"
    )) {
        Some(TargetTriple::X86_64UnknownLinuxGnu)
    } else {
        None
    };
    let mut targets = vec![(TargetTriple::Wasm32WasiP1, EmitKind::Wasm, "wasm")];
    if let Some(target) = native_target {
        targets.push((target, EmitKind::Exe, "native"));
    }
    for (fixture, source, expected) in [
        ("overridden", OVERRIDDEN_HANDLER, "112"),
        ("arguments", DISTINCT_ARGUMENTS, "101012"),
        ("polymorphic", POLYMORPHIC_ARGUMENTS, "101012"),
        ("callback", CALLBACK_ARGUMENTS, "101012"),
        ("closure", ESCAPING_CLOSURE, "101012"),
        ("recursive", RECURSIVE_ARGUMENTS, "101012"),
        ("where-effect", WHERE_EFFECT_HANDLER, "15"),
        ("where-forward", WHERE_FORWARD_EFFECT, "42"),
    ] {
        fs::write(dir.join("src/main.emet"), source).expect("write module");
        for &(target, emit, name) in &targets {
            let config = BuildConfig {
                target,
                emit,
                ..BuildConfig::default()
            };
            let artifacts = compile_package_to_artifacts(&dir, &config)
                .unwrap_or_else(|bag| panic!("{fixture} {name}: {:#?}", bag.resolve()));
            let output = dir.join(format!("{fixture}-{name}"));
            fs::write(&output, &artifacts.wasm).expect("write artifact");
            #[cfg(unix)]
            if name == "native" {
                fs::set_permissions(&output, fs::Permissions::from_mode(0o755))
                    .expect("make native artifact executable");
            }
            let mut command = if name == "wasm" {
                let mut command = Command::new(wasmtime::wasmtime());
                command.args(["run", "-W", "max-memory-size=1073741824"]);
                command
            } else {
                Command::new(&output)
            };
            if name == "wasm" {
                command.arg(&output);
            }
            let result = output_within(&mut command, Duration::from_secs(60))
                .unwrap_or_else(|error| panic!("{fixture} {name}: {error}"));
            assert!(result.status.success(), "{fixture} {name}: {result:?}");
            assert_eq!(
                String::from_utf8_lossy(&result.stdout).trim(),
                expected,
                "{fixture} {name}"
            );
        }
    }
    fs::remove_dir_all(&dir).expect("remove test project");
}

#[test]
fn adr0181_i6_distinct_effect_arguments_select_distinct_handlers() {
    let result = compile_and_eval(
        "main.emet",
        DISTINCT_ARGUMENTS,
        "main",
        vec![],
        &EvalConfig::default(),
    )
    .expect("handlers with distinct type arguments type-check and evaluate");
    assert_eq!(result.value, Value::Int(BigInt::from_i64(101012)));
}

#[test]
fn adr0181_i6_call_sites_instantiate_one_effect_polymorphic_function() {
    let result = compile_and_eval(
        "main.emet",
        POLYMORPHIC_ARGUMENTS,
        "main",
        vec![],
        &EvalConfig::default(),
    )
    .expect("the same function can perform Tagged at two distinct types");
    assert_eq!(result.value, Value::Int(BigInt::from_i64(101012)));
}

#[test]
fn adr0181_i6_mcore_ir_distinguishes_concrete_effect_arguments() {
    let bytes =
        compile_source_to_mcore_ir("main.emet", DISTINCT_ARGUMENTS, &BuildConfig::default())
            .unwrap_or_else(|bag| panic!("{:#?}", bag.resolve()));
    let module = FrontendCoreModule::from_binary_bytes(&bytes).expect("decode mcore-ir");
    for (func, type_name) in [("intAsk", "Int"), ("stringAsk", "String")] {
        let body = &module
            .funcs
            .iter()
            .find(|f| f.name == func)
            .expect(func)
            .body;
        assert!(
            frontend_any(body, &|expr| match expr {
                FrontendExpr::Perform {
                    op,
                    effect_key: Some(key),
                    ..
                } =>
                    op == "Tagged.ask"
                        && key.effect == "Tagged"
                        && matches!(key.args.as_slice(), [EffectKeyArgExpr::Type { name, .. }] if name == type_name),
                _ => false,
            }),
            "{func} must keep the structured {type_name} key"
        );
    }
    for type_name in ["Int", "String"] {
        assert!(module.funcs.iter().any(|f| frontend_any(&f.body, &|expr| match expr {
            FrontendExpr::Handle { handlers, .. } => handlers.iter().any(|h| matches!(
                &h.effect_match,
                Some(EffectKeyMatchExpr::Exact(key)) if key.effect == "Tagged"
                    && matches!(key.args.as_slice(), [EffectKeyArgExpr::Type { name, .. }] if name == type_name)
            )),
            _ => false,
        })), "the program must install the structured {type_name} handler");
    }
}

#[test]
fn adr0181_i6_where_function_forwards_polymorphic_effect() {
    compile_source_to_mcore_ir("main.emet", WHERE_FORWARD_EFFECT, &BuildConfig::default())
        .unwrap_or_else(|bag| panic!("{:#?}", bag.resolve()));
}

#[test]
fn adr0181_i6_mcore_ir_passes_polymorphic_effect_evidence() {
    let bytes =
        compile_source_to_mcore_ir("main.emet", POLYMORPHIC_ARGUMENTS, &BuildConfig::default())
            .unwrap_or_else(|bag| panic!("{:#?}", bag.resolve()));
    let module = FrontendCoreModule::from_binary_bytes(&bytes).expect("decode mcore-ir");
    let callee = module
        .funcs
        .iter()
        .find(|f| f.name == "askOnce")
        .expect("askOnce");
    assert_eq!(
        callee.param_types.first(),
        Some(&FrontendValType::EffectWitness)
    );
    assert!(!callee.is_pub, "the witness is internal to Emet");
    assert!(
        frontend_any(&callee.body, &|expr| matches!(expr,
        FrontendExpr::Perform { op, effect_key: Some(key), .. }
            if op == "Tagged.ask" && matches!(key.args.as_slice(), [EffectKeyArgExpr::EvidenceParam(0)]))),
        "{callee:#?}"
    );
    assert!(
        module
            .funcs
            .iter()
            .any(|f| frontend_any(&f.body, &|expr| matches!(
                expr,
                FrontendExpr::MakeEffectWitness { .. }
            ))),
        "the program must build concrete witnesses"
    );
}

#[test]
fn adr0181_i6_effect_without_arguments_keeps_its_operation_name() {
    let bytes =
        compile_source_to_mcore_ir("main.emet", OVERRIDDEN_HANDLER, &BuildConfig::default())
            .unwrap_or_else(|bag| panic!("{:#?}", bag.resolve()));
    let module = FrontendCoreModule::from_binary_bytes(&bytes).expect("decode mcore-ir");
    let displayed = format!("{module:#?}");
    assert!(displayed.contains("Count.tick"), "{displayed}");
}

#[test]
fn adr0181_i2_i6_handler_for_one_argument_does_not_cover_another() {
    let source = r#"
effect Tagged tag { ask :: Int -> Int }

intAsk :: Unit -> <Tagged Int> Int
intAsk () = perform ask 1

stringAsk :: Unit -> <Tagged String> Int
stringAsk () = perform ask 2

pub main :: Int
main = handle (intAsk () + stringAsk ()) with {
  return x -> x
  ask x -> resume (x + 10)
}
"#;
    let mut diagnostics = DiagnosticBag::new();
    let module = parse_module("main.emet", source, &mut diagnostics).expect("parse source");
    check_module("main.emet", source, &module, &mut diagnostics);
    assert!(
        diagnostics
            .resolve()
            .iter()
            .any(|diag| diag.code() == DiagnosticCode::from_static("E04001")),
        "a Tagged String operation must remain unhandled"
    );
}

#[test]
fn adr0181_i5_handlers_for_distinct_effects_compose_across_calls() {
    let source = r#"
effect Count { tick :: Int -> Int }
effect Log { note :: Int -> Int }

count :: Int -> <Count> Int
count n = perform tick n

both :: Int -> <Count, Log> Int
both n = count n + perform note n

pub main :: Int
main = handle (handle (both 1) with {
  return x -> x
  note x -> resume (x + 100)
}) with {
  return x -> x
  tick x -> resume (x + 10)
}
"#;
    let result = compile_and_eval("main.emet", source, "main", vec![], &EvalConfig::default())
        .expect("handlers on both sides of a call type-check and evaluate");
    assert_eq!(result.value, Value::Int(BigInt::from_i64(112)));
}

#[test]
fn adr0181_i6_polymorphic_function_as_callback() {
    let source = r#"
effect Tagged tag { ask :: tag -> Int }

askOnce :: a -> <Tagged a> Int
askOnce tag = perform ask tag

apply :: (a -> <Tagged a> Int) -> a -> <Tagged a> Int
apply callback tag = callback tag

pub main :: Int
main = handle (handle (apply askOnce 1 * 1000 + apply askOnce "text") with {
  return value -> value
  ask _ -> resume 101
}) with {
  return value -> value
  ask _ -> resume 12
}
"#;
    let result = compile_and_eval("main.emet", source, "main", vec![], &EvalConfig::default())
        .expect("callback carries the effect type chosen at its call");
    assert_eq!(result.value, Value::Int(BigInt::from_i64(101012)));
}

#[test]
fn adr0181_i6_escaping_closure_keeps_effect_witness() {
    let source = r#"
effect Tagged tag { ask :: tag -> Int }

make :: a -> (Unit -> <Tagged a> Int)
make tag = \() -> perform ask tag

one :: Int
one = 1

intRun :: Unit -> <Tagged Int> Int
intRun () = (make one) ()

stringRun :: Unit -> <Tagged String> Int
stringRun () = (make "text") ()

pub main :: Int
main = handle (handle (intRun () * 1000 + stringRun ()) with {
  return value -> value
  ask _ -> resume 101
}) with {
  return value -> value
  ask _ -> resume 12
}
"#;
    let result = compile_and_eval("main.emet", source, "main", vec![], &EvalConfig::default())
        .expect("escaped closure keeps the type of its captured argument");
    assert_eq!(result.value, Value::Int(BigInt::from_i64(101012)));
}

#[test]
fn adr0181_i6_recursive_polymorphic_effect_with_nested_handlers() {
    let source = r#"
effect Tagged tag { ask :: tag -> Int }

repeatAsk :: a -> Int -> <Tagged a> Int
repeatAsk tag 0 = perform ask tag
repeatAsk tag count = repeatAsk tag (count - 1)

pub main :: Int
main = handle (handle (repeatAsk 1 1 * 1000 + repeatAsk "text" 1) with {
  return value -> value
  ask _ -> resume 101
}) with {
  return value -> value
  ask _ -> resume 12
}
"#;
    let result = compile_and_eval("main.emet", source, "main", vec![], &EvalConfig::default())
        .expect("recursive call preserves the type witness through nested handlers");
    assert_eq!(result.value, Value::Int(BigInt::from_i64(101012)));
}
