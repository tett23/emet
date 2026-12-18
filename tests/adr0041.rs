use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;
use std::thread;

use emet::diagnostic::DiagnosticBag;
use emet::eval::{
    AssumeMode, EvalConfig, FrozenVal, HostEffectHandler, ImportedEvalModule, Value,
    compile_and_eval, eval_doctest_expr, eval_function, eval_module_binding_frozen,
    eval_repl_expr_with_imports, invoke_frozen_callable,
};
use emet::numeric::BigInt;
use emet::syntax::parse_module;

static WASI_CARGO_LOCK: Mutex<()> = Mutex::new(());

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

struct TestHostHandler;

impl HostEffectHandler for TestHostHandler {
    fn handle_host_effect(
        &self,
        effect: &str,
        op: &str,
        _args: &[Value],
    ) -> Result<Value, emet::diagnostic::Diagnostic> {
        if effect == "Clock" && op == "now" {
            return Ok(Value::Int(BigInt::from_i64(42)));
        }
        Ok(Value::Unit)
    }
}

#[test]
fn adr0041_i1_eval_equivalence_continuations_thunks_repl_and_diagnostics() {
    // 1. Multi-shot delimited continuations, tail-resumptive, abortive, return clause, guards, case, assume.
    let src = "\
effect Choice {
  choose :: Unit -> Bool
}

effect Abort {
  failFast :: Int -> Int
}

effect Ask {
  ask :: Unit -> Int
}

multiShot :: Int -> Int
multiShot base = handle {
  let a = if perform Choice.choose () then 10 else 20 in
  let b = if perform Choice.choose () then 1 else 2 in
  base + a + b
} with {
  return x -> [x]
  Choice.choose () -> resume True ++ resume False
}

-- Emet does not have `let ... in`, use helper functions or case/where.
";
    let _ = src;

    let eff_src = "\
effect Choice {
  choose :: Unit -> Bool
}

effect Abort {
  failFast :: Int -> Int
}

effect Ask {
  ask :: Unit -> Int
}

chooseNum :: Bool -> Int -> Int -> Int
chooseNum True a _ = a
chooseNum False _ b = b

sumChoices :: Int -> <Choice> Int
sumChoices base =
  (chooseNum (perform Choice.choose ()) 10 20)
    + (chooseNum (perform Choice.choose ()) 1 2)
    + base

pub testMultiShot :: List Int
testMultiShot = handle (sumChoices 100) with {
  return x -> [x]
  Choice.choose () -> resume True ++ resume False
}

pub testAbortive :: Int
testAbortive = handle (1 + perform Abort.failFast 77 + 99) with {
  return x -> x * 2
  Abort.failFast n -> n + 3
}

pub testTailResumptive :: Int
testTailResumptive = handle (perform Ask.ask () + perform Ask.ask () * 2) with {
  Ask.ask () -> resume 7
}

guardChain :: Int -> Int -> Int
guardChain x y
  | x > 10 && y > 0 = x + y
  | x == 0 || y == 0 = 0
  | otherwise = -1
guardChain _ _ = 999

caseGuards :: Maybe Int -> Int
caseGuards m = case m of {
  Nothing -> 0
  Just v | v > 5 -> v * 10
  Just v | otherwise -> v + 1
}

pub testAssumeOk :: Int -> Int
testAssumeOk n = assume (n > 0) in n * 3

pub main :: Int
main = testAbortive + testTailResumptive + guardChain 11 2 + guardChain 0 5 + guardChain 3 4 + caseGuards Nothing + caseGuards (Just 6) + caseGuards (Just 3) + testAssumeOk 4
";
    let mut bag = DiagnosticBag::new();
    let module = parse_module("i1_eff.emet", eff_src, &mut bag).expect("parse i1_eff");
    assert!(!bag.has_errors(false), "parse errors: {:?}", bag.resolve());

    let ms = eval_function(&module, "testMultiShot", vec![], &EvalConfig::default())
        .expect("eval testMultiShot");
    assert_eq!(
        ms.value,
        Value::List(vec![
            Value::Int(BigInt::from_i64(111)),
            Value::Int(BigInt::from_i64(112)),
            Value::Int(BigInt::from_i64(121)),
            Value::Int(BigInt::from_i64(122)),
        ])
    );

    let main_res =
        eval_function(&module, "main", vec![], &EvalConfig::default()).expect("eval main");
    // testAbortive = 80, testTailResumptive = 21, guardChain = 13 + 0 + (-1) = 12,
    // caseGuards = 0 + 60 + 4 = 64, testAssumeOk 4 = 12 => 80 + 21 + 12 + 64 + 12 = 189
    assert_eq!(main_res.value, Value::Int(BigInt::from_i64(189)));

    // AssumeCheck fails with E04106; AssumeTrust succeeds.
    let err_assume = eval_function(
        &module,
        "testAssumeOk",
        vec![Value::Int(BigInt::from_i64(-1))],
        &EvalConfig {
            assume_mode: AssumeMode::Check,
            ..EvalConfig::default()
        },
    )
    .expect_err("assume check must fail");
    assert_eq!(err_assume.code().as_str(), "E04106");

    let trust_assume = eval_function(
        &module,
        "testAssumeOk",
        vec![Value::Int(BigInt::from_i64(-1))],
        &EvalConfig {
            assume_mode: AssumeMode::Trust,
            ..EvalConfig::default()
        },
    )
    .expect("assume trust must pass");
    assert_eq!(trust_assume.value, Value::Int(BigInt::from_i64(-3)));

    // 2. REPL & doctest equivalence.
    let doc_out =
        eval_doctest_expr(&module, "testMultiShot", &EvalConfig::default()).expect("doctest eval");
    assert_eq!(doc_out, "[111, 112, 121, 122]");

    let repl_out = eval_repl_expr_with_imports(
        &module,
        &[],
        "testTailResumptive + main",
        &EvalConfig::default(),
        None,
    )
    .expect("repl eval");
    assert_eq!(repl_out.rendered, "210");

    // 3. Diagnostic codes equivalence (E02102, E04102, E04105, E04005, E04006, E04007, E04001).
    let diag_src = "\
effect E { op :: Unit -> Int }
pub missingVar :: Int
missingVar = noSuchIdent

pub cycleThunk :: Int
cycleThunk = a
  where {
    a = b + 1
    b = a + 1
  }

pub nonExhaustive :: Int -> Int
nonExhaustive 0 = 1

pub badCase :: Int -> Int
badCase x = case x of { 1 -> 10 }

pub badReturnCount :: Int
badReturnCount = handle 1 with {
  return x -> x
  return y -> y + 1
}

pub badHostHandle :: Int
badHostHandle = handle 1 with {
  Console.print s -> resume ()
}

pub badResume :: Int
badResume = resume

pub badUnhandled :: Int
badUnhandled = perform E.op ()
";
    let mut diag_bag = DiagnosticBag::new();
    let diag_mod = parse_module("i1_diag.emet", diag_src, &mut diag_bag).expect("parse diag_mod");

    assert_eq!(
        eval_function(&diag_mod, "doesNotExist", vec![], &EvalConfig::default())
            .expect_err("E02102")
            .code()
            .as_str(),
        "E02102"
    );
    assert_eq!(
        eval_function(&diag_mod, "missingVar", vec![], &EvalConfig::default())
            .expect_err("unbound var E02102")
            .code()
            .as_str(),
        "E02102"
    );
    assert_eq!(
        eval_function(&diag_mod, "cycleThunk", vec![], &EvalConfig::default())
            .expect_err("E04102")
            .code()
            .as_str(),
        "E04102"
    );
    assert_eq!(
        eval_function(
            &diag_mod,
            "nonExhaustive",
            vec![Value::Int(BigInt::from_i64(2))],
            &EvalConfig::default()
        )
        .expect_err("E04105 eq")
        .code()
        .as_str(),
        "E04105"
    );
    assert_eq!(
        eval_function(
            &diag_mod,
            "badCase",
            vec![Value::Int(BigInt::from_i64(2))],
            &EvalConfig::default()
        )
        .expect_err("E04105 case")
        .code()
        .as_str(),
        "E04105"
    );
    assert_eq!(
        eval_function(&diag_mod, "badReturnCount", vec![], &EvalConfig::default())
            .expect_err("E04005")
            .code()
            .as_str(),
        "E04005"
    );
    assert_eq!(
        eval_function(&diag_mod, "badHostHandle", vec![], &EvalConfig::default())
            .expect_err("E04006")
            .code()
            .as_str(),
        "E04006"
    );
    assert_eq!(
        eval_function(&diag_mod, "badResume", vec![], &EvalConfig::default())
            .expect_err("E04007")
            .code()
            .as_str(),
        "E04007"
    );
    assert_eq!(
        eval_function(&diag_mod, "badUnhandled", vec![], &EvalConfig::default())
            .expect_err("E04001")
            .code()
            .as_str(),
        "E04001"
    );

    // Ensure compile_and_eval also works with host handler.
    let host_src = "\
import std::Clock
pub nowPlus :: Int -> <Clock> Int
nowPlus x = Clock.now () + x
";
    let res = emet::eval::compile_and_eval_with_host(
        "host_i1.emet",
        host_src,
        "nowPlus",
        vec![Value::Int(BigInt::from_i64(8))],
        &EvalConfig {
            allowed_effects: Some(BTreeSet::from(["Clock".to_owned()])),
            ..EvalConfig::default()
        },
        &TestHostHandler,
    )
    .expect("compile_and_eval_with_host");
    assert_eq!(res.value, Value::Int(BigInt::from_i64(50)));
}

#[test]
fn adr0041_i2_app_spine_field_chain_partial_excess_and_lazy_args() {
    // Verify compiled IR & slice cursor implementation invariants in src/eval.rs.
    let eval_rs = fs::read_to_string(repo_root().join("src/eval.rs")).expect("read src/eval.rs");
    assert!(
        eval_rs.contains("struct EvalExprRef") || eval_rs.contains("type EvalExprRef"),
        "src/eval.rs must define EvalExprRef for shared immutable compiled IR"
    );
    assert!(
        eval_rs.contains("enum EvalExpr"),
        "src/eval.rs must define internal EvalExpr"
    );
    assert!(
        !eval_rs.contains("remaining: VecDeque<(Expr, bool)>"),
        "Frame::AppArg must not use VecDeque<(Expr, bool)>"
    );
    assert!(
        !eval_rs.contains("lazy_flags: Vec<bool>"),
        "Frame::AppHead must not allocate lazy_flags: Vec<bool>"
    );

    let src = "\
data Inner = Inner { val :: Int }
data Outer = Outer { inner :: Inner, tag :: String }
data PairBox = PairBox Int Int

zeroFn :: Int
zeroFn = 7

add3 :: Int -> Int -> Int -> Int
add3 a b c = a * 100 + b * 10 + c

makeAdder :: Int -> (Int -> Int)
makeAdder x = add2 x
  where {
    add2 p q = p + q
  }

lazyChoose :: Bool -> lazy Int -> lazy Int -> Int
lazyChoose True t _ = t + t
lazyChoose False _ f = f

boom :: Int -> Int
boom n = 1 % n

lazyPatGuard :: lazy (Maybe Int) -> Int
lazyPatGuard (Just x) | x > 10 = x * 2
lazyPatGuard (Just x) = x
lazyPatGuard Nothing = -1

caseThunkGuard :: lazy (PairBox) -> Int
caseThunkGuard b = case b of {
  PairBox x y | x > y -> x - y
  PairBox x y -> x + y
}

pub main :: Int
main =
  zeroFn
    + (add3 1 2) 3
    + (makeAdder 10) 5
    + lazyChoose True 4 (boom 0)
    + lazyPatGuard (lazy (Just 12))
    + lazyPatGuard (lazy (Just 3))
    + lazyPatGuard (lazy Nothing)
    + caseThunkGuard (lazy (PairBox 9 4))
    + caseThunkGuard (lazy (PairBox 2 5))
    + Outer { inner = Inner { val = 11 }, tag = \"ok\" }.inner.val
";
    let res = compile_and_eval("i2.emet", src, "main", vec![], &EvalConfig::default())
        .expect("compile_and_eval i2");
    // 7 + 123 + 15 + 8 + 24 + 3 + (-1) + 5 + 7 + 11 = 202
    assert_eq!(res.value, Value::Int(BigInt::from_i64(202)));
}

#[test]
fn adr0041_i3_cached_top_env_and_where_template_isolation_per_call() {
    let eval_rs = fs::read_to_string(repo_root().join("src/eval.rs")).expect("read src/eval.rs");
    assert!(
        eval_rs.contains("cached_top_env"),
        "Program must cache top_env in cached_top_env"
    );
    assert!(
        eval_rs.contains("EvalWhereTemplate"),
        "src/eval.rs must pre-group where clauses into EvalWhereTemplate"
    );

    let src = "\
calcWithWhere :: Int -> Int
calcWithWhere x = shared + shared + recSum x 0
  where {
    shared :: Int
    shared = 10 + 1

    recSum :: Int -> Int -> Int
    recSum 0 acc = acc
    recSum n acc = recSum (n - 1) (acc + n)
  }

cycleWhere :: Int -> Int
cycleWhere x = a + x
  where {
    a = b + 1
    b = a + 1
  }

pub main :: Int
main = calcWithWhere 2 + calcWithWhere 5
";
    let mut bag = DiagnosticBag::new();
    let module = parse_module("i3.emet", src, &mut bag).expect("parse i3");
    let res = eval_function(&module, "main", vec![], &EvalConfig::default()).expect("eval i3");
    // calcWithWhere 2 = 11 + 11 + 3 = 25
    // calcWithWhere 5 = 11 + 11 + 15 = 37
    // total = 62
    assert_eq!(res.value, Value::Int(BigInt::from_i64(62)));

    let cyc = eval_function(
        &module,
        "cycleWhere",
        vec![Value::Int(BigInt::from_i64(1))],
        &EvalConfig::default(),
    )
    .expect_err("cycleWhere must fail with E04102");
    assert_eq!(cyc.code().as_str(), "E04102");
}

#[test]
fn adr0041_i4_is_local_shadowing_large_pattern_and_imported_scope_resolution() {
    let eval_rs = fs::read_to_string(repo_root().join("src/eval.rs")).expect("read src/eval.rs");
    assert!(
        eval_rs.contains("is_local"),
        "EvalExpr::Var must carry static is_local lexical flag"
    );

    // 1. Local shadowing of top-level functions, class methods, prelude names, >8 binding fallback,
    //    where shadowing, case shadowing, handle params & __resume, and field access vs qualified module.
    let src = "\
import std::List

data Box10 = Box10 Int Int Int Int Int Int Int Int Int Int
data Rec = Rec { helper :: Int }

effect Eff {
  ping :: Int -> Int
}

helper :: Int -> Int
helper x = x + 1000

shadowAll :: Int -> Int -> Int -> Int -> Int -> Int -> Int -> Int -> Int -> Int -> Int
shadowAll helper show eq a b c d e f g =
  helper + show + eq + a + b + c + d + e + f + g

shadowCase :: Box10 -> Int
shadowCase box = case box of {
  Box10 helper show a b c d e f g h -> helper + show + a + b + c + d + e + f + g + h
}

shadowWhere :: Int -> Int
shadowWhere x = helper x + inner
  where {
    helper :: Int -> Int
    helper n = n * 2
    inner = helper 3
  }

shadowHandle :: Int -> Int
shadowHandle x = handle (perform Eff.ping x) with {
  Eff.ping helper -> resume (helper + 10)
}

recShadow :: Rec -> Int
recShadow r = r.helper + helper 1

pub main :: Int
main =
  shadowAll 1 2 3 4 5 6 7 8 9 10
    + shadowCase (Box10 1 2 3 4 5 6 7 8 9 10)
    + shadowWhere 4
    + shadowHandle 5
    + recShadow (Rec { helper = 7 })
    + List.length [1, 2, 3]
";
    let res = compile_and_eval("i4.emet", src, "main", vec![], &EvalConfig::default())
        .expect("compile_and_eval i4");
    // shadowAll = 55, shadowCase = 55, shadowWhere = 8 + 6 = 14, shadowHandle = 15,
    // recShadow = 7 + 1001 = 1008, List.length = 3
    // total = 55 + 55 + 14 + 15 + 1008 + 3 = 1150
    assert_eq!(res.value, Value::Int(BigInt::from_i64(1150)));

    // 2. Imported module captured_env isolation (ADR 0035 I2):
    //    dep defines private `secret` and `useSecret`, entry defines its own `secret`.
    //    Calling `dep.useSecret` must resolve `dep`'s `secret`, not entry's `secret`.
    let dep_src = "\
secret :: Int -> Int
secret x = x + 100

pub useSecret :: Int -> Int
useSecret x = secret x
";
    let entry_src = "\
import dep

secret :: Int -> Int
secret x = x + 9999

pub main :: Int
main = dep.useSecret 5 + secret 1
";
    let dep_mod = parse_module("dep.emet", dep_src, &mut DiagnosticBag::new()).expect("parse dep");
    let entry_mod =
        parse_module("entry.emet", entry_src, &mut DiagnosticBag::new()).expect("parse entry");
    let imported = vec![ImportedEvalModule {
        module_key: "dep".to_owned(),
        aliases: vec!["dep".to_owned()],
        module: dep_mod,
        import_all: false,
        import_named: None,
        export_unqualified: false,
        resolved_imports: vec![],
    }];
    let repl =
        eval_repl_expr_with_imports(&entry_mod, &imported, "main", &EvalConfig::default(), None)
            .expect("eval imported scope");
    // dep.useSecret 5 = 105, secret 1 = 10000 => 10105
    assert_eq!(repl.rendered, "10105");
}

#[test]
fn adr0041_i5_frozen_val_roundtrip_eval_profiler_counts_and_wasi_contract() {
    // 1. FrozenVal roundtrip across threads (closures + where + partial application).
    let src = "\
pub mkMultiplier :: Int -> (Int -> Int)
mkMultiplier = bonus > 0 ? applyFactor : applyFactor
  where {
    bonus = 1 + 2
    applyFactor f x = x * f + bonus
  }

pub work :: Int -> Int
work n = sumDown n 0
  where {
    sumDown 0 acc = acc
    sumDown k acc = sumDown (k - 1) (acc + k)
  }

pub thunkCaller :: Int -> Int
thunkCaller n = t + t + work n
  where {
    t = 5 * 3
  }
";
    let module = parse_module("i5.emet", src, &mut DiagnosticBag::new()).expect("parse i5");
    let frozen_fn = eval_module_binding_frozen(&module, "mkMultiplier", &EvalConfig::default())
        .expect("freeze mkMultiplier");
    let (partial_frozen, _) = invoke_frozen_callable(
        &module,
        &frozen_fn,
        vec![FrozenVal::Int(BigInt::from_i64(10))],
        &EvalConfig::default(),
        None,
    )
    .expect("invoke mkMultiplier(10)");

    let module_clone = module.clone();
    let handle = thread::spawn(move || {
        invoke_frozen_callable(
            &module_clone,
            &partial_frozen,
            vec![FrozenVal::Int(BigInt::from_i64(4))],
            &EvalConfig::default(),
            None,
        )
        .expect("invoke thawed closure")
    });
    let (final_frozen, _) = handle.join().expect("thread join");
    match final_frozen {
        FrozenVal::Int(v) => assert_eq!(v, BigInt::from_i64(43)), // 4 * 10 + 3
        other => panic!("expected FrozenVal::Int(43), got {other:?}"),
    }

    // 2. EvalProfile counts (calls, tail_calls, thunks).
    let prof_res = eval_function(
        &module,
        "thunkCaller",
        vec![Value::Int(BigInt::from_i64(5))],
        &EvalConfig {
            enable_profiling: true,
            ..EvalConfig::default()
        },
    )
    .expect("profiled eval");
    assert_eq!(prof_res.value, Value::Int(BigInt::from_i64(45))); // 15 + 15 + 15
    let prof = prof_res
        .stats
        .profile
        .expect("EvalProfile must be recorded");
    assert_eq!(prof.functions.get("thunkCaller").map(|f| f.calls), Some(1));
    assert_eq!(prof.functions.get("work").map(|f| f.calls), Some(1));
    assert_eq!(prof.functions.get("sumDown").map(|f| f.calls), Some(6));
    assert_eq!(prof.functions.get("sumDown").map(|f| f.tail_calls), Some(6));
    assert_eq!(prof.thunks.created, 1);
    assert_eq!(prof.thunks.forced, 1);
    assert_eq!(prof.thunks.memo_hits, 1);

    // 3. Single-dependency Cargo.toml / Cargo.lock + wasm32-wasip1 + musl CI check.
    let root = repo_root();
    let cargo_toml = fs::read_to_string(root.join("Cargo.toml")).expect("read Cargo.toml");
    let deps_section = cargo_toml
        .split("[dependencies]")
        .nth(1)
        .and_then(|rest| rest.split("\n[").next())
        .expect("[dependencies] section");
    let dep_keys: Vec<&str> = deps_section
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| l.split('=').next().unwrap_or("").trim())
        .collect();
    assert_eq!(dep_keys, vec!["mimoid", "mimoid-hs"]);

    let cargo_lock = fs::read_to_string(root.join("Cargo.lock")).expect("read Cargo.lock");
    assert_eq!(cargo_lock.matches("[[package]]").count(), 7);

    let ci_yml = fs::read_to_string(root.join(".github/workflows/ci.yml")).expect("read ci.yml");
    assert!(ci_yml.contains("x86_64-unknown-linux-musl"));
    assert!(ci_yml.contains("wasm32-wasip1"));

    let _guard = WASI_CARGO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let build = Command::new("cargo")
        .current_dir(&root)
        .env("CARGO_INCREMENTAL", "0")
        .args(["build", "--target", "wasm32-wasip1", "--lib", "--locked"])
        .output()
        .expect("cargo build wasm32-wasip1");
    assert!(
        build.status.success(),
        "wasm32-wasip1 build failed:\n{}",
        String::from_utf8_lossy(&build.stderr)
    );
    assert!(root.join("target/wasm32-wasip1/debug/libemet.a").exists());
}

#[test]
fn adr0041_a4_docs_specs_readme_and_profiler_comparisons_synced() {
    let root = repo_root();
    let adr0041 =
        fs::read_to_string(root.join("docs/adr/0041-cek-eval-non-cloning-ir-and-env-cache.md"))
            .expect("read ADR 0041");
    assert_eq!(
        adr0041.lines().nth(2),
        Some("Status: accepted"),
        "ADR 0041 must have Status: accepted on line 3"
    );

    let specs = fs::read_to_string(root.join("docs/specifications.md")).expect("read specs");
    assert!(
        specs.contains("0041-cek-eval-non-cloning-ir-and-env-cache.md"),
        "docs/specifications.md must link to ADR 0041"
    );

    let readme_en = fs::read_to_string(root.join("README.md")).expect("read README.md");
    let readme_ja = fs::read_to_string(root.join("README.ja.md")).expect("read README.ja.md");
    assert!(
        readme_en.contains("EvalExpr") && readme_en.contains("cached_top_env"),
        "README.md must describe ADR 0041 CEK evaluator IR and env cache"
    );
    assert!(
        readme_ja.contains("EvalExpr") && readme_ja.contains("cached_top_env"),
        "README.ja.md must describe ADR 0041 CEK evaluator IR and env cache"
    );

    let baseline =
        fs::read_to_string(root.join("docs/research/builtin-profiler-baseline-measurements.md"))
            .expect("read profiler baseline");
    assert!(
        baseline.contains("ADR 0041"),
        "docs/research/builtin-profiler-baseline-measurements.md must include ADR 0041 comparison"
    );
}
