use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::cbor::{encode_cbor, parse_cbor};
use emet::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, Span};
use emet::embed::{
    EmbedEngine, HostCallContext, HostEffectOpSpec, HostEffectSpec, HostFunctionSpec,
    HostModuleSpec, MemorySourceProvider,
};
use emet::eval::{EvalConfig, Value};
use emet::explain::{DiagnosticRegistry, run_explain};
use emet::ffi::{
    EmetBytes, emet_buffer_free, emet_call_cbor, emet_engine_free, emet_engine_new,
    emet_load_memory_project, emet_program_free,
};
use emet::json::JsonValue;
use emet::numeric::{BigInt, Unmetered};
use emet::typesys::check_project_with_provider;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

fn codes_of(bag: &DiagnosticBag) -> Vec<String> {
    bag.resolve()
        .into_iter()
        .map(|d| d.code().as_str().to_owned())
        .collect()
}

fn has_code(bag: &DiagnosticBag, code: &str) -> bool {
    bag.resolve().into_iter().any(|d| d.code().as_str() == code)
}

fn count_code(bag: &DiagnosticBag, code: &str) -> usize {
    bag.resolve()
        .into_iter()
        .filter(|d| d.code().as_str() == code)
        .count()
}

fn make_mem_project(files: Vec<(&str, &str)>) -> MemorySourceProvider {
    let map: BTreeMap<String, String> = files
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
    MemorySourceProvider::from_files(map).expect("valid virtual project files")
}

#[test]
fn adr0035_i1_imported_data_case_exhaustiveness_no_false_positive() {
    // 1. Imported ADT (`Boxed = One Int | Two Bool`) via `::*` and `::{...}`:
    //    exhaustive `case` must produce no E02103, and evaluate properly.
    let ok_files = BTreeMap::from([
        (
            "emet.toml".to_owned(),
            "[package]\nname = \"i1_ok\"\nversion = \"0.1.0\"\n".to_owned(),
        ),
        (
            "src/types.emet".to_owned(),
            "\
pub data Boxed = One Int | Two Bool

pub data Rec = MkRec { pub x :: Int, pub y :: Bool }
"
            .to_owned(),
        ),
        (
            "src/main.emet".to_owned(),
            "\
import package::types::*

pub evalBoxed :: Boxed -> Int
evalBoxed b = case b of {
  One n -> n
  Two flag -> flag ? 1 : 0
}

pub evalRec :: Rec -> Int
evalRec r = case r of {
  MkRec { x = v } -> v
}

pub main :: Int
main = evalBoxed (One 41) + evalBoxed (Two True) + evalRec (MkRec { x = 10, y = False })
"
            .to_owned(),
        ),
    ]);
    let mem_ok = MemorySourceProvider::from_files(ok_files.clone()).expect("mem ok");
    let bag_ok = check_project_with_provider(Path::new(""), &mem_ok);
    assert!(
        !bag_ok.has_errors(false),
        "exhaustive case on imported data must not emit errors: {:?}",
        bag_ok.resolve()
    );
    let prog = EmbedEngine::new()
        .load_memory_project(&ok_files)
        .expect("load exhaustive imported data project");
    let out = prog.call_function("main", vec![]).expect("eval main");
    assert_eq!(out.result.value, Value::Int(BigInt::from_i64(52)));

    // 2. Missing constructor in `case` on imported `data` MUST still emit E02103.
    let missing_mem = make_mem_project(vec![
        (
            "emet.toml",
            "[package]\nname = \"i1_missing\"\nversion = \"0.1.0\"\n",
        ),
        ("src/types.emet", "pub data Boxed = One Int | Two Bool\n"),
        (
            "src/main.emet",
            "\
import package::types::{Boxed, One, Two}

pub bad :: Boxed -> Int
bad b = case b of {
  One n -> n
}
",
        ),
    ]);
    let bag_missing = check_project_with_provider(Path::new(""), &missing_mem);
    assert!(
        has_code(&bag_missing, "E02103"),
        "non-exhaustive case on imported data must emit E02103, got: {:?}",
        codes_of(&bag_missing)
    );
}

#[test]
fn adr0035_i2_imported_function_runtime_resolves_its_own_imports() {
    let host_calls = Arc::new(AtomicUsize::new(0));
    let host_calls_ref = Arc::clone(&host_calls);

    let host_mod = HostModuleSpec {
        module_name: "golem::env".to_owned(),
        opaque_types: Vec::new(),
        functions: vec![
            HostFunctionSpec {
                name: "hostBonus".to_owned(),
                signature: "Int -> Int".to_owned(),
                arity: 1,
                required_effect: None,
                callback: Arc::new(move |_ctx: &mut HostCallContext<'_>, args: &[Value]| {
                    host_calls_ref.fetch_add(1, Ordering::Relaxed);
                    match args {
                        [Value::Int(n)] => Ok(Value::Int(
                            n.checked_add(&BigInt::from_i64(5), &mut Unmetered).unwrap(),
                        )),
                        _ => Err(Box::new(Diagnostic::error(
                            DiagnosticCode::from_static("E02101"),
                            Span::new("<host>", 1, 1, ByteRange::new(0, 0)),
                            "expected Int",
                        ))),
                    }
                }),
            },
            HostFunctionSpec {
                name: "hostZero".to_owned(),
                signature: "Int".to_owned(),
                arity: 0,
                required_effect: None,
                callback: Arc::new(|_ctx: &mut HostCallContext<'_>, _args: &[Value]| {
                    Ok(Value::Int(BigInt::from_i64(3)))
                }),
            },
        ],
        effects: Vec::new(),
    };

    let files = BTreeMap::from([
        (
            "emet.toml".to_owned(),
            "[package]\nname = \"i2_pkg\"\nversion = \"0.1.0\"\n[dependencies]\ndep = { path = \"deps/dep\" }\n".to_owned(),
        ),
        (
            "deps/dep/emet.toml".to_owned(),
            "[package]\nname = \"dep\"\nversion = \"0.1.0\"\n".to_owned(),
        ),
        (
            "deps/dep/src/main.emet".to_owned(),
            "pub depScale :: Int -> Int\ndepScale n = n * 2\n".to_owned(),
        ),
        (
            "src/rel_helper.emet".to_owned(),
            "\
pub relAdd :: Int -> Int
relAdd x = x + 10
"
            .to_owned(),
        ),
        (
            "src/named_mod.emet".to_owned(),
            "\
pub mulThree :: Int -> Int
mulThree x = x * 3

pub hiddenFromNamed :: Int -> Int
hiddenFromNamed x = x + 999
"
            .to_owned(),
        ),
        (
            "src/glob_mod.emet".to_owned(),
            "\
pub globDouble :: Int -> Int
globDouble x = x * 2
"
            .to_owned(),
        ),
        (
            "src/qual_mod.emet".to_owned(),
            "\
pub qualInc :: Int -> Int
qualInc x = x + 1
"
            .to_owned(),
        ),
        (
            "src/iface.emet".to_owned(),
            "\
import package::glob_mod::*

pub class Scorable a where {
  score :: a -> Int
  score _ = globDouble 4
}

pub data Item = Item Int | Fallback
pub data DefaultItem = DefaultItem

instance Scorable Item where {
  score (Item n) = localHelper n
  score Fallback = globDouble 4
}

instance Scorable DefaultItem where {}

localHelper :: Int -> Int
localHelper n = globDouble n + 1
"
            .to_owned(),
        ),
        (
            "src/mid.emet".to_owned(),
            "\
import \"./rel_helper.emet\"
import package::named_mod::{mulThree}
import package::glob_mod::*
import package::qual_mod
import package::iface::*
import std::String::*
import golem::env::*
import dep::*

pub compute :: Int -> (String, Int)
compute n = (trim \"  ok  \", depScale (hostBonus (qual_mod::qualInc (globDouble (mulThree (relAdd n)))) + hostZero) + score (Item 2) + score Fallback + score DefaultItem)

pub makeAdder :: Int -> Int -> Int
makeAdder k x = relAdd (k + x)
"
            .to_owned(),
        ),
        (
            "src/main.emet".to_owned(),
            "\
import package::mid::{compute, makeAdder}

pub main :: Int -> ((String, Int), Int)
main n = (compute n, f n)
  where {
    f = makeAdder 7
  }
"
            .to_owned(),
        ),
    ]);

    let engine = EmbedEngine::new().with_host_module(host_mod);
    let prog = engine
        .load_memory_project(&files)
        .expect("load multi-module project for I2");
    let res = prog
        .call_function("main", vec![Value::Int(BigInt::from_i64(1))])
        .expect("eval main calling mid");
    assert_eq!(
        res.result.value,
        Value::Tuple(vec![
            Value::Tuple(vec![
                Value::String("ok".to_owned()),
                Value::Int(BigInt::from_i64(171)),
            ]),
            Value::Int(BigInt::from_i64(18)),
        ])
    );
    assert_eq!(host_calls.load(Ordering::Relaxed), 1);
}

#[test]
fn adr0035_i3_glob_import_shadowing_and_local_definition_collisions_diagnosed() {
    // 1. E03011: two explicit imports introducing the same unqualified value name
    let glob_val_collision = make_mem_project(vec![
        (
            "emet.toml",
            "[package]\nname = \"i3_glob_val\"\nversion = \"0.1.0\"\n",
        ),
        ("src/a.emet", "pub f :: Int -> Int\nf x = x + 1\n"),
        ("src/b.emet", "pub f :: Int -> Int\nf x = x + 2\n"),
        (
            "src/main.emet",
            "\
import package::a::*
import package::b::*

pub main :: Int
main = f 1
",
        ),
    ]);
    let bag1 = check_project_with_provider(Path::new(""), &glob_val_collision);
    assert!(
        has_code(&bag1, "E03011"),
        "expected E03011 for glob value collision, got: {:?}",
        codes_of(&bag1)
    );

    // 2. E03011: named import collision (`::{x}`) and type-namespace collision (`data` vs `type`)
    let named_and_type_collision = make_mem_project(vec![
        (
            "emet.toml",
            "[package]\nname = \"i3_named_type\"\nversion = \"0.1.0\"\n",
        ),
        (
            "src/a.emet",
            "pub data Box = MkA Int\npub val :: Int\nval = 1\n",
        ),
        (
            "src/b.emet",
            "pub type Box = Int\npub val :: Int\nval = 2\n",
        ),
        (
            "src/main.emet",
            "\
import package::a::{Box, val}
import package::b::{Box, val}

pub main :: Int
main = val
",
        ),
    ]);
    let bag2 = check_project_with_provider(Path::new(""), &named_and_type_collision);
    assert!(
        count_code(&bag2, "E03011") >= 2,
        "expected E03011 for both type and value named collisions, got: {:?}",
        codes_of(&bag2)
    );

    // 3. E03011: constructor, class method, effect, and effect op collisions across explicit imports
    let member_collision = make_mem_project(vec![
        (
            "emet.toml",
            "[package]\nname = \"i3_members\"\nversion = \"0.1.0\"\n",
        ),
        (
            "src/a.emet",
            "\
pub data Color = Red | Blue
pub class Measurable a where {
  measure :: a -> Int
}
pub effect Ping {
  ping :: Unit -> Int
}
",
        ),
        (
            "src/b.emet",
            "\
pub data Traffic = Red | Green
pub measure :: Int -> Int
measure x = x
pub effect Ping {
  ping :: Unit -> Int
}
",
        ),
        (
            "src/main.emet",
            "\
import package::a::*
import package::b::*

pub main :: Int
main = 0
",
        ),
    ]);
    let bag3 = check_project_with_provider(Path::new(""), &member_collision);
    assert!(
        count_code(&bag3, "E03011") >= 4,
        "expected E03011 for Red, measure, Ping, ping, got: {:?}",
        codes_of(&bag3)
    );

    // 4. E03012: local definitions colliding with explicit `::*` / `::{x}` / relative import
    let local_collision = make_mem_project(vec![
        (
            "emet.toml",
            "[package]\nname = \"i3_local\"\nversion = \"0.1.0\"\n",
        ),
        (
            "src/a.emet",
            "\
pub x :: Int
x = 10

pub data Tag = TagA
",
        ),
        (
            "src/main.emet",
            "\
import package::a::*

x :: Int
x = 20

data Tag = LocalTag

pub main :: Int
main = x
",
        ),
    ]);
    let bag4 = check_project_with_provider(Path::new(""), &local_collision);
    assert!(
        count_code(&bag4, "E03012") >= 2,
        "expected E03012 for local value `x` and local type `Tag`, got: {:?}",
        codes_of(&bag4)
    );

    // 5. Exclusions: qualified-only `import M`, empty `import M ()`, implicit Prelude,
    //    and record field names must NOT trigger E03011 or E03012.
    let exclusions_ok = make_mem_project(vec![
        (
            "emet.toml",
            "[package]\nname = \"i3_exclusions\"\nversion = \"0.1.0\"\n",
        ),
        (
            "src/a.emet",
            "\
pub data User = MkUser { pub userId :: Int }
pub shared :: Int
shared = 1
",
        ),
        (
            "src/b.emet",
            "\
pub shared :: Int
shared = 2
",
        ),
        (
            "src/c.emet",
            "\
pub shared :: Int
shared = 3
",
        ),
        (
            "src/main.emet",
            "\
import package::a::*
import package::b
import package::c ()

userId :: Int -> Int
userId n = n + 1

fmap :: Int -> Int
fmap n = n + 2

pub main :: Int
main = shared + b.shared + userId 3 + fmap 4
",
        ),
    ]);
    let bag5 = check_project_with_provider(Path::new(""), &exclusions_ok);
    assert!(
        !has_code(&bag5, "E03011") && !has_code(&bag5, "E03012"),
        "qualified-only, empty, implicit Prelude, and record fields must not emit E03011/E03012, got: {:?}",
        bag5.resolve()
    );
}

#[test]
fn adr0035_i4_closure_only_discovery_and_load_time_allowed_effects_dead_branch() {
    // 1. `closure_only: true` ignores syntax/type errors in unreferenced `.emet` files,
    //    while still loading qualified `<dep>::...` closure targets via BFS.
    let files_closure = BTreeMap::from([
        (
            "emet.toml".to_owned(),
            "[package]\nname = \"i4_closure\"\nversion = \"0.1.0\"\n[dependencies]\ndep = { path = \"deps/dep\" }\n".to_owned(),
        ),
        (
            "deps/dep/emet.toml".to_owned(),
            "[package]\nname = \"dep\"\nversion = \"0.1.0\"\n".to_owned(),
        ),
        (
            "deps/dep/src/main.emet".to_owned(),
            "pub unusedMain :: Int\nunusedMain = 0\n".to_owned(),
        ),
        (
            "deps/dep/src/live.emet".to_owned(),
            "pub depVal :: Int\ndepVal = 77\n".to_owned(),
        ),
        (
            "deps/dep/src/broken_dep.emet".to_owned(),
            "broken = ((\n".to_owned(),
        ),
        (
            "src/unused_syntax_err.emet".to_owned(),
            "broken syntax ((((\n".to_owned(),
        ),
        (
            "src/unused_type_err.emet".to_owned(),
            "bad :: Int\nbad = \"wrong\"\n".to_owned(),
        ),
        (
            "src/main.emet".to_owned(),
            "\
import dep::live::*

pub main :: Int
main = depVal
"
            .to_owned(),
        ),
    ]);

    let default_engine = EmbedEngine::new();
    assert!(
        default_engine.load_memory_project(&files_closure).is_err(),
        "default closure_only: false must fail on broken unused files"
    );

    let closure_engine = EmbedEngine::new().with_eval_config(EvalConfig {
        closure_only: true,
        ..EvalConfig::default()
    });
    let prog = closure_engine
        .load_memory_project(&files_closure)
        .expect("closure_only: true must ignore broken unreferenced files");
    let val = prog.call_function("main", vec![]).expect("eval main");
    assert_eq!(val.result.value, Value::Int(BigInt::from_i64(77)));

    // 2. Load-time `allowed_effects` enforcement (E04010) on dead ternary branch,
    //    dead case branch, user-defined effect, BuiltinTestEffects, and host effect.
    let mut allowed = BTreeSet::new();
    allowed.insert("GolemEnv".to_owned());

    let host_mod = HostModuleSpec {
        module_name: "Golem".to_owned(),
        opaque_types: Vec::new(),
        functions: vec![
            HostFunctionSpec {
                name: "okEnv".to_owned(),
                signature: "Int -> Int".to_owned(),
                arity: 1,
                required_effect: Some("GolemEnv".to_owned()),
                callback: Arc::new(|_ctx, args| Ok(args[0].clone())),
            },
            HostFunctionSpec {
                name: "badCharEff".to_owned(),
                signature: "Char -> Char".to_owned(),
                arity: 1,
                required_effect: Some("Time".to_owned()),
                callback: Arc::new(|_ctx, args| Ok(args[0].clone())),
            },
        ],
        effects: vec![HostEffectSpec {
            name: "GolemEnv".to_owned(),
            ops: vec![HostEffectOpSpec {
                op: "getVar".to_owned(),
                args: vec!["String".to_owned()],
                ret: "String".to_owned(),
            }],
        }],
    };

    let restricted_engine = EmbedEngine::new()
        .with_host_module(host_mod)
        .with_eval_config(EvalConfig {
            closure_only: true,
            allowed_effects: Some(allowed),
            ..EvalConfig::default()
        });

    // 2a. Dead ternary branch using `Time`:
    let dead_ternary = BTreeMap::from([
        (
            "emet.toml".to_owned(),
            "[package]\nname = \"i4_dead_ternary\"\nversion = \"0.1.0\"\n".to_owned(),
        ),
        (
            "src/main.emet".to_owned(),
            "\
pub f :: Bool -> <Time> Int
f b = b ? perform Time.unixSecs () : 0

pub main :: Int
main = 1
"
            .to_owned(),
        ),
    ]);
    let err_t = restricted_engine
        .load_memory_project(&dead_ternary)
        .expect_err("dead ternary branch with Time must be rejected at load time");
    assert!(
        has_code(&err_t, "E04010"),
        "expected E04010, got: {:?}",
        codes_of(&err_t)
    );

    // 2b. Dead case branch using BuiltinTestEffects (`Fail`):
    let dead_case = BTreeMap::from([
        (
            "emet.toml".to_owned(),
            "[package]\nname = \"i4_dead_case\"\nversion = \"0.1.0\"\n".to_owned(),
        ),
        (
            "src/main.emet".to_owned(),
            "\
helper :: Maybe Int -> <Fail> Int
helper m = case m of {
  Nothing -> 0
  Just _ -> perform Fail.fail \"boom\"
}

pub main :: Int
main = 1
"
            .to_owned(),
        ),
    ]);
    let err_c = restricted_engine
        .load_memory_project(&dead_case)
        .expect_err("BuiltinTestEffect Fail must be rejected at load time");
    assert!(
        has_code(&err_c, "E04010"),
        "expected E04010 for Fail, got: {:?}",
        codes_of(&err_c)
    );

    // 2c. Higher-order effect-polymorphic call (`String.map` with host function having `required_effect: Some("Time")`):
    let ho_eff = BTreeMap::from([
        (
            "emet.toml".to_owned(),
            "[package]\nname = \"i4_ho\"\nversion = \"0.1.0\"\n".to_owned(),
        ),
        (
            "src/main.emet".to_owned(),
            "\
import Golem::*
import std::String

pub transform :: String -> <Time> String
transform s = String.map badCharEff s
"
            .to_owned(),
        ),
    ]);
    let err_ho = restricted_engine.load_memory_project(&ho_eff).expect_err(
        "higher-order String.map with Time host function must be rejected at load time",
    );
    assert!(
        has_code(&err_ho, "E04010"),
        "expected E04010 for String.map + required_effect, got: {:?}",
        codes_of(&err_ho)
    );

    // 2d. User-defined effect unhandled vs handled locally:
    let user_unhandled = BTreeMap::from([
        (
            "emet.toml".to_owned(),
            "[package]\nname = \"i4_user_unhandled\"\nversion = \"0.1.0\"\n".to_owned(),
        ),
        (
            "src/main.emet".to_owned(),
            "\
effect LocalEff {
  ping :: Unit -> Int
}

pub f :: Unit -> <LocalEff> Int
f () = perform LocalEff.ping ()
"
            .to_owned(),
        ),
    ]);
    let err_u = restricted_engine
        .load_memory_project(&user_unhandled)
        .expect_err("unhandled user effect must be rejected at load time");
    assert!(has_code(&err_u, "E04010"));

    let user_handled = BTreeMap::from([
        (
            "emet.toml".to_owned(),
            "[package]\nname = \"i4_user_handled\"\nversion = \"0.1.0\"\n".to_owned(),
        ),
        (
            "src/main.emet".to_owned(),
            "\
import Golem::*

effect LocalEff {
  ping :: Unit -> Int
}

pub f :: Int -> <GolemEnv> Int
f n = handle (perform LocalEff.ping ()) with {
  return x -> okEnv x
  ping () -> resume (n + 10)
}
"
            .to_owned(),
        ),
    ]);
    let ok_prog = restricted_engine
        .load_memory_project(&user_handled)
        .expect("locally handled effect and allowed GolemEnv must load cleanly");
    let out = ok_prog
        .call_function("f", vec![Value::Int(BigInt::from_i64(5))])
        .expect("eval f");
    assert_eq!(out.result.value, Value::Int(BigInt::from_i64(15)));
}

#[test]
fn adr0035_a1_pattern_env_and_dep_parent_bindings_end_to_end() {
    let files = BTreeMap::from([
        (
            "emet.toml".to_owned(),
            "[package]\nname = \"a1_e2e\"\nversion = \"0.1.0\"\n[dependencies]\nui = { path = \"deps/ui\" }\n".to_owned(),
        ),
        (
            "deps/ui/emet.toml".to_owned(),
            "[package]\nname = \"ui\"\nversion = \"0.1.0\"\n".to_owned(),
        ),
        (
            "deps/ui/src/main.emet".to_owned(),
            "\
pub data Inline = Text String | Strong String | Em Int

pub renderInline :: Inline -> String
renderInline i = case i of {
  Text s -> s
  Strong s -> s
  Em _ -> \"em\"
}
"
            .to_owned(),
        ),
        (
            "src/mid.emet".to_owned(),
            "\
import ui::*
import \"./leaf.emet\"

pub formatPair :: Inline -> Int -> String
formatPair x n = renderInline x ++ leafLabel n
"
            .to_owned(),
        ),
        (
            "src/leaf.emet".to_owned(),
            "\
pub leafLabel :: Int -> String
leafLabel 0 = \"0\"
leafLabel _ = \"n\"
"
            .to_owned(),
        ),
        (
            "src/main.emet".to_owned(),
            "\
import ui::*
import package::mid::{formatPair}

pub classify :: Inline -> String
classify x = case x of {
  Text s -> formatPair (Text s) 0
  Strong s -> formatPair (Strong s) 1
  Em n -> formatPair (Em n) n
}
"
            .to_owned(),
        ),
    ]);

    let prog = EmbedEngine::new()
        .load_memory_project(&files)
        .expect("end-to-end PatternEnv + dep_parent_bindings project must load");
    let out = prog
        .call_function(
            "classify",
            vec![Value::Data {
                type_name: "Inline".to_owned(),
                type_module: None,
                ctor_name: "Strong".to_owned(),
                fields: vec![Value::String("hi".to_owned())],
                field_names: None,
            }],
        )
        .expect("eval classify");
    assert_eq!(out.result.value, Value::String("hin".to_owned()));
}

#[test]
fn adr0035_a2_c_abi_closure_only_and_load_time_effect_enforcement() {
    let engine = emet_engine_new();
    assert!(!engine.is_null());

    // 1. `closure_only: true` + `allowed_effects: ["GolemEnv"]` via C ABI rejects `Time` at load time
    //    while ignoring `src/unused_bad.emet`.
    let denied_payload = JsonValue::Object(vec![
        (
            "files".into(),
            JsonValue::Object(vec![
                (
                    "emet.toml".into(),
                    JsonValue::String(
                        "[package]\nname = \"a2_cabi\"\nversion = \"0.1.0\"\n".into(),
                    ),
                ),
                (
                    "src/unused_bad.emet".into(),
                    JsonValue::String("bad = (((".into()),
                ),
                (
                    "src/main.emet".into(),
                    JsonValue::String(
                        "\
pub f :: Bool -> <Time> Int
f b = b ? perform Time.unixSecs () : 0
"
                        .into(),
                    ),
                ),
            ]),
        ),
        (
            "config".into(),
            JsonValue::Object(vec![
                ("closure_only".into(), JsonValue::Bool(true)),
                (
                    "allowed_effects".into(),
                    JsonValue::Array(vec![JsonValue::String("GolemEnv".into())]),
                ),
            ]),
        ),
    ]);
    let req_bytes = encode_cbor(&denied_payload).expect("encode CBOR");
    let mut prog = std::ptr::null_mut();
    let mut diag = EmetBytes::empty();
    let rc = unsafe {
        emet_load_memory_project(
            engine,
            req_bytes.as_ptr(),
            req_bytes.len(),
            &mut prog,
            &mut diag,
        )
    };
    assert_eq!(
        rc, 1,
        "emet_load_memory_project must fail with E04010 at load time"
    );
    assert!(prog.is_null());
    let resp = unsafe {
        let s = std::slice::from_raw_parts(diag.ptr, diag.len);
        let parsed = parse_cbor(s).expect("decode diag CBOR");
        emet_buffer_free(diag);
        parsed
    };
    let diags = resp
        .get("diagnostics")
        .and_then(JsonValue::as_array)
        .expect("diagnostics array");
    assert!(
        diags
            .iter()
            .any(|d| d.get("code").and_then(JsonValue::as_str) == Some("E04010")),
        "expected E04010 in C ABI diagnostics: {diags:?}"
    );

    // 2. Clean entry + `closure_only: true` ignores `src/unused_bad.emet` and evaluates successfully.
    let ok_payload = JsonValue::Object(vec![
        (
            "files".into(),
            JsonValue::Object(vec![
                (
                    "emet.toml".into(),
                    JsonValue::String(
                        "[package]\nname = \"a2_cabi_ok\"\nversion = \"0.1.0\"\n".into(),
                    ),
                ),
                (
                    "src/unused_bad.emet".into(),
                    JsonValue::String("broken = (((".into()),
                ),
                (
                    "src/main.emet".into(),
                    JsonValue::String("pub add1 :: Int -> Int\nadd1 x = x + 1\n".into()),
                ),
            ]),
        ),
        (
            "config".into(),
            JsonValue::Object(vec![
                ("closure_only".into(), JsonValue::Bool(true)),
                (
                    "allowed_effects".into(),
                    JsonValue::Array(vec![JsonValue::String("GolemEnv".into())]),
                ),
            ]),
        ),
    ]);
    let ok_req = encode_cbor(&ok_payload).expect("encode ok CBOR");
    let mut ok_prog = std::ptr::null_mut();
    let mut ok_diag = EmetBytes::empty();
    let ok_rc = unsafe {
        emet_load_memory_project(
            engine,
            ok_req.as_ptr(),
            ok_req.len(),
            &mut ok_prog,
            &mut ok_diag,
        )
    };
    assert_eq!(ok_rc, 0, "closure_only must succeed ignoring unused_bad");
    assert!(!ok_prog.is_null());
    unsafe { emet_buffer_free(ok_diag) };

    let call_req = encode_cbor(&JsonValue::Object(vec![
        ("fn".into(), JsonValue::String("add1".into())),
        (
            "args".into(),
            JsonValue::Array(vec![JsonValue::Number("41".into())]),
        ),
    ]))
    .expect("encode call CBOR");
    let mut call_resp_bytes = EmetBytes::empty();
    let call_rc = unsafe {
        emet_call_cbor(
            ok_prog,
            call_req.as_ptr(),
            call_req.len(),
            &mut call_resp_bytes,
        )
    };
    assert_eq!(call_rc, 0);
    let call_resp = unsafe {
        let s = std::slice::from_raw_parts(call_resp_bytes.ptr, call_resp_bytes.len);
        let parsed = parse_cbor(s).expect("decode call resp");
        emet_buffer_free(call_resp_bytes);
        emet_program_free(ok_prog);
        emet_engine_free(engine);
        parsed
    };
    assert_eq!(call_resp.get("value").and_then(JsonValue::as_u64), Some(42));
}

#[test]
fn adr0035_a3_docs_specs_readme_explain_and_musl_synced() {
    let reg = DiagnosticRegistry::builtin();
    for code in ["E03011", "E03012", "E04010"] {
        let parsed = DiagnosticCode::parse(code).expect("valid diagnostic code");
        let entry = reg
            .get(parsed)
            .unwrap_or_else(|| panic!("{code} must be registered in DiagnosticRegistry"));
        assert!(!entry.title.trim().is_empty());
        assert!(!entry.cause.trim().is_empty());
        assert!(!entry.explanation.trim().is_empty());
        assert!(!entry.example.trim().is_empty());
        let explain_out = run_explain(reg, &[code.to_owned()]);
        assert_eq!(explain_out.exit_code, 0);
        assert!(explain_out.stdout.contains(code));
    }

    let root = repo_root();
    let adr35 = fs::read_to_string(
        root.join("docs/adr/0035-module-imports-exhaustiveness-and-load-time-effects.md"),
    )
    .expect("read ADR 0035");
    let specs = fs::read_to_string(root.join("docs/specifications.md")).expect("read specs");
    let roadmap = fs::read_to_string(root.join("docs/roadmap.md")).expect("read roadmap");
    let readme = fs::read_to_string(root.join("README.md")).expect("read README.md");
    let readme_ja = fs::read_to_string(root.join("README.ja.md")).expect("read README.ja.md");
    let ci_yml = fs::read_to_string(root.join(".github/workflows/ci.yml")).expect("read ci.yml");
    let cargo_toml = fs::read_to_string(root.join("Cargo.toml")).expect("read Cargo.toml");

    assert!(adr35.contains("\nStatus: accepted\n"));
    assert!(specs.contains("0035-module-imports-exhaustiveness-and-load-time-effects.md"));
    assert!(specs.contains("E03011") && specs.contains("E03012") && specs.contains("E04010"));
    assert!(specs.contains("closure_only"));
    assert!(!roadmap.contains("0035-module-imports-exhaustiveness-and-load-time-effects.md"));
    assert!(readme.contains("closure_only") && readme.contains("E04010"));
    assert!(readme_ja.contains("closure_only") && readme_ja.contains("E04010"));
    assert!(ci_yml.contains("x86_64-unknown-linux-musl") && ci_yml.contains("+crt-static"));
    assert!(cargo_toml.contains("mimoid"));
}
