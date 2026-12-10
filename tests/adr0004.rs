use std::cell::RefCell;
use std::collections::BTreeMap;

use emet::check::check_module;
use emet::diagnostic::{
    DiagnosticBag, DiagnosticCode, OutputFormat, SourceMap, format_diagnostics,
};
use emet::eval::{
    EvalConfig, HandlerKind, HostEffectHandler, Value, classify_handler_clause, compile_and_eval,
    compile_and_eval_with_host,
};
use emet::explain::DiagnosticRegistry;
use emet::numeric::BigInt;
use emet::peg_json::{decode_peg_json, peg_ast_to_module};
use emet::syntax::{Decl, Expr, parse_module};

fn assert_all_codes_registered(diags: &[emet::diagnostic::Diagnostic]) {
    let registry = DiagnosticRegistry::builtin();
    for d in diags {
        assert!(
            registry.get(d.code()).is_some(),
            "diagnostic code {} must be registered in DiagnosticRegistry::builtin()",
            d.code()
        );
    }
}

fn has_code(diags: &[emet::diagnostic::Diagnostic], code: &'static str) -> bool {
    let target = DiagnosticCode::from_static(code);
    diags.iter().any(|d| d.code() == target)
}

fn check_source(file: &str, src: &str) -> DiagnosticBag {
    let mut bag = DiagnosticBag::new();
    if let Some(module) = parse_module(file, src, &mut bag) {
        check_module(file, src, &module, &mut bag);
    }
    let resolved = bag.resolve();
    assert_all_codes_registered(&resolved);
    bag
}

struct MockHostSandbox {
    files: BTreeMap<String, String>,
    prints: RefCell<Vec<String>>,
    now_value: i64,
}

impl MockHostSandbox {
    fn new() -> Self {
        let mut files = BTreeMap::new();
        files.insert("hello.txt".to_owned(), "world".to_owned());
        Self {
            files,
            prints: RefCell::new(Vec::new()),
            now_value: 1_700_000_000,
        }
    }
}

impl HostEffectHandler for MockHostSandbox {
    fn handle_host_effect(
        &self,
        effect: &str,
        op: &str,
        args: &[Value],
    ) -> Result<Value, emet::diagnostic::Diagnostic> {
        match (effect, op, args) {
            ("File", "read", [Value::String(path)]) => {
                let content = self.files.get(path).cloned().unwrap_or_default();
                Ok(Value::String(content))
            }
            ("Console", "print", [Value::String(msg)]) => {
                self.prints.borrow_mut().push(msg.clone());
                Ok(Value::Unit)
            }
            ("Clock", "now", [Value::Unit]) => Ok(Value::Int(BigInt::from_i64(self.now_value))),
            _ => Err(emet::diagnostic::Diagnostic::error(
                DiagnosticCode::from_static("E04001"),
                emet::diagnostic::Span::new("<host>", 1, 1, emet::diagnostic::ByteRange::new(0, 0)),
                format!("unhandled host effect `{effect}.{op}`"),
            )),
        }
    }
}

#[test]
fn adr0004_i1_hkt_type_application_and_open_row_and_empty_effect_elision() {
    // 1. `(a -> <|e> b) -> f a -> <|e> f b` with HKT `Functor` + open row variable `<|e>`
    // must parse and typecheck without any ambiguity with `f a` or `f b`.
    let hkt_open_row = "\
effect State s {
  get :: Unit -> s
  put :: s -> Unit
}

class Functor f where {
  fmapEff :: (a -> <|e> b) -> f a -> <|e> f b
}

instance Functor Maybe where {
  fmapEff f Nothing = Nothing
  fmapEff f (Just x) = Just (f x)
}

inc :: Int -> Int
inc x = x + 1

bump :: Int -> <State Int> Int
bump x = x + perform get ()

pureCase :: Maybe Int
pureCase = fmapEff inc (Just 41)

effCase :: Unit -> <State Int> Maybe Int
effCase () = fmapEff bump (Just 10)

main :: Maybe Int
main = handle (effCase ()) with {
  return x -> x
  get () -> resume 5
}
";
    let bag = check_source("hkt_open_row.emet", hkt_open_row);
    assert!(
        !bag.has_errors(false),
        "HKT + open row `<|e>` must typecheck cleanly, got: {:?}",
        bag.resolve()
    );
    let res = compile_and_eval(
        "hkt_open_row.emet",
        hkt_open_row,
        "main",
        vec![],
        &EvalConfig::default(),
    )
    .expect("main evaluates");
    assert_eq!(
        res.value,
        Value::Data {
            type_name: "Maybe".to_owned(),
            ctor_name: "Just".to_owned(),
            type_module: None,
            fields: vec![Value::Int(BigInt::from_i64(15))],
            field_names: None,
        }
    );

    // 2. Empty effect `<>` elision vs explicit `<>` are identical and mutually assignable:
    // `a -> b` vs `a -> <> b`, and zero-arg `x :: Int` vs `x :: <> Int`.
    let empty_equiv = "\
f1 :: Int -> Int
f1 x = x + 1

f2 :: Int -> <> Int
f2 x = x + 2

apply1 :: (Int -> <> Int) -> Int -> Int
apply1 g x = g x

apply2 :: (Int -> Int) -> Int -> <> Int
apply2 g x = g x

z1 :: <> Int
z1 = 10

z2 :: Int
z2 = z1

main :: <> Int
main = apply1 f1 1 + apply2 f2 2 + z2
";
    let empty_bag = check_source("empty_equiv.emet", empty_equiv);
    assert!(
        !empty_bag.has_errors(false),
        "`a -> b` and `a -> <> b` and `x :: <> Int` vs `x :: Int` must be equivalent, got: {:?}",
        empty_bag.resolve()
    );
    let empty_res = compile_and_eval(
        "empty_equiv.emet",
        empty_equiv,
        "main",
        vec![],
        &EvalConfig::default(),
    )
    .expect("empty_equiv evaluates");
    assert_eq!(empty_res.value, Value::Int(BigInt::from_i64(16)));

    // 3. Bare identifier row var `<e>` without leading `|` must be rejected (E04009).
    let bare_angle = "\
bad :: (a -> <e> b) -> a -> <e> b
bad f x = f x
";
    let bare_angle_bag = check_source("bare_angle.emet", bare_angle);
    assert!(bare_angle_bag.has_errors(false));
    assert!(
        has_code(&bare_angle_bag.resolve(), "E04009"),
        "expected E04009 for bare `<e>` without leading `|`, got: {:?}",
        bare_angle_bag.resolve()
    );

    // 4. Bare `a -> e b` (no angle brackets) must parse strictly as type application `App(e, b)`,
    // NOT as an effect row variable, yielding a clean type/kind mismatch when used as pure arrow.
    let bare_ident_app = "\
bad :: (Int -> e Int) -> Int -> Int
bad f x = f x
";
    let bare_ident_bag = check_source("bare_ident_app.emet", bare_ident_app);
    assert!(
        bare_ident_bag.has_errors(false),
        "bare `Int -> e Int` parsed as HKT type application must fail type/kind check against `Int`"
    );

    // 5. Duplicate effect in the same row (`<File, File>`) and unknown effect (`<Unknown>`) rejected.
    let dup_and_unknown = "\
dup :: Unit -> <File, File> Unit
dup () = ()

unk :: Unit -> <NoSuchEff> Unit
unk () = ()
";
    let dup_bag = check_source("dup_unknown.emet", dup_and_unknown);
    let dup_diags = dup_bag.resolve();
    assert!(
        has_code(&dup_diags, "E04003"),
        "expected E04003, got: {dup_diags:?}"
    );
    assert!(
        has_code(&dup_diags, "E04002"),
        "expected E04002, got: {dup_diags:?}"
    );
}

#[test]
fn adr0004_i2_unhandled_effect_is_compile_time_error() {
    // 1. `main :: Unit -> <State Int> Unit` without handler -> unhandled effect compile error (E04001).
    let unhandled_main = "\
effect State s {
  get :: Unit -> s
  put :: s -> Unit
}

main :: Unit -> <State Int> Unit
main () = perform put 1
";
    let main_bag = check_source("unhandled_main.emet", unhandled_main);
    let main_diags = main_bag.resolve();
    assert!(main_bag.has_errors(false));
    assert!(
        has_code(&main_diags, "E04001"),
        "expected E04001 for `main :: Unit -> <State Int> Unit`, got: {main_diags:?}"
    );

    // 2. Pure function `a -> b` calling `perform File.read ...` -> missing effect error (E04001).
    let pure_calling_file = "\
bad :: String -> String
bad path = perform File.read path
";
    let file_bag = check_source("pure_file.emet", pure_calling_file);
    let file_diags = file_bag.resolve();
    assert!(file_bag.has_errors(false));
    assert!(
        has_code(&file_diags, "E04001"),
        "expected E04001 for pure function calling `perform File.read`, got: {file_diags:?}"
    );

    // 3. Pure function calling an effectful function -> E04001.
    let pure_calling_eff_fn = "\
effect State s {
  get :: Unit -> s
  put :: s -> Unit
}

readState :: Unit -> <State Int> Int
readState () = perform get ()

badPure :: Unit -> Int
badPure () = readState ()
";
    let call_bag = check_source("pure_call_eff.emet", pure_calling_eff_fn);
    assert!(
        has_code(&call_bag.resolve(), "E04001"),
        "expected E04001 when pure function calls `<State Int>` function, got: {:?}",
        call_bag.resolve()
    );

    // 4. `main :: Unit -> <|e> Unit` (unclosed open row at entry point) -> E04001.
    let open_main = "\
main :: Unit -> <|e> Unit
main () = ()
";
    let open_bag = check_source("open_main.emet", open_main);
    assert!(
        has_code(&open_bag.resolve(), "E04001"),
        "expected E04001 for open row `<|e>` on `main`, got: {:?}",
        open_bag.resolve()
    );
}

#[test]
fn adr0004_i3_handle_masks_caught_effect_from_outer_row() {
    // 1. `handle (perform get ()) with { return x -> x; get () -> resume 0 }` -> `State Int` masked, pure `Int`.
    let mask_src = "\
effect State s {
  get :: Unit -> s
  put :: s -> Unit
}

pureResult :: Int
pureResult = handle (perform get ()) with {
  return x -> x
  get () -> resume 0
}
";
    let mask_bag = check_source("mask.emet", mask_src);
    assert!(
        !mask_bag.has_errors(false),
        "handled `State Int` must be masked so `pureResult :: Int` is pure, got: {:?}",
        mask_bag.resolve()
    );
    let res = compile_and_eval(
        "mask.emet",
        mask_src,
        "pureResult",
        vec![],
        &EvalConfig::default(),
    )
    .expect("pureResult evaluates");
    assert_eq!(res.value, Value::Int(BigInt::from_i64(0)));

    // 2. Open row union `<State Int | e>` masks `State Int` and preserves `<|e>`.
    let open_union_mask = "\
effect State s {
  get :: Unit -> s
  put :: s -> Unit
}

effect Log {
  logMsg :: String -> Unit
}

bothEff :: Unit -> <State Int, Log> Int
bothEff () = perform get ()

onlyLog :: Unit -> <Log> Int
onlyLog () = handle (bothEff ()) with {
  return x -> x
  get () -> resume 7
}

withOpen :: (Unit -> <State Int | e> Int) -> <|e> Int
withOpen act = handle (act ()) with {
  return x -> x
  get () -> resume 9
}

runAll :: Int
runAll = handle (onlyLog () + withOpen bothEff) with {
  return x -> x
  logMsg _ -> resume ()
}
";
    let union_bag = check_source("open_union_mask.emet", open_union_mask);
    assert!(
        !union_bag.has_errors(false),
        "open row union masking must succeed, got: {:?}",
        union_bag.resolve()
    );
    let union_res = compile_and_eval(
        "open_union_mask.emet",
        open_union_mask,
        "runAll",
        vec![],
        &EvalConfig::default(),
    )
    .expect("runAll evaluates");
    assert_eq!(union_res.value, Value::Int(BigInt::from_i64(16)));

    // 3. Host built-in effects (`File`, `Net`, `Console`, `Clock`, `Process`) cannot be spoofed by user `handle`.
    for (label, code) in [
        (
            "spoof_file",
            "spoof :: String\nspoof = handle (perform File.read \"a\") with { return x -> x; File.read _ -> resume \"fake\" }\n",
        ),
        (
            "spoof_console",
            "spoof :: Unit\nspoof = handle (perform Console.print \"hi\") with { return x -> x; print _ -> resume () }\n",
        ),
        (
            "spoof_clock",
            "spoof :: Int\nspoof = handle (perform Clock.now ()) with { return x -> x; Clock.now () -> resume 0 }\n",
        ),
        (
            "spoof_net",
            "spoof :: String\nspoof = handle (perform Net.fetch \"u\") with { return x -> x; Net.fetch _ -> resume \"x\" }\n",
        ),
        (
            "spoof_process",
            "spoof :: Int\nspoof = handle (perform Process.run \"ls\" []) with { return x -> x; Process.run _ _ -> resume 0 }\n",
        ),
        (
            "redeclare_file",
            "effect File {\n  read :: String -> String\n}\n",
        ),
    ] {
        let bag = check_source(&format!("{label}.emet"), code);
        let diags = bag.resolve();
        assert!(
            has_code(&diags, "E04006"),
            "{label}: expected E04006 for host effect spoofing, got: {diags:?}"
        );
    }

    // 4. Host sandbox hook point works cleanly for `File`, `Console`, `Clock` on `main`.
    let host_prog = "\
main :: Unit -> <File, Console, Clock> Int
main () = perform Clock.now ()
";
    let host_bag = check_source("host_prog.emet", host_prog);
    assert!(
        !host_bag.has_errors(false),
        "runtime-permitted host effects on `main` must pass static check, got: {:?}",
        host_bag.resolve()
    );
    let sandbox = MockHostSandbox::new();
    let host_res = compile_and_eval_with_host(
        "host_prog.emet",
        host_prog,
        "main",
        vec![Value::Unit],
        &EvalConfig::default(),
        &sandbox,
    )
    .expect("host sandbox evaluates Clock.now");
    assert_eq!(host_res.value, Value::Int(BigInt::from_i64(1_700_000_000)));
}

#[test]
fn adr0004_i4_rejects_multiple_return_clauses_in_handle() {
    // 1. Duplicate `return` clause in `handle` block -> static error E04005.
    let dup_ret = "\
effect State s {
  get :: Unit -> s
}

bad :: Int
bad = handle (perform get ()) with {
  return x -> x
  return y -> y + 1
  get () -> resume 0
}
";
    let bag = check_source("dup_return.emet", dup_ret);
    let diags = bag.resolve();
    assert!(bag.has_errors(false));
    assert!(
        has_code(&diags, "E04005"),
        "expected E04005 for duplicate `return` clause in `handle`, got: {diags:?}"
    );

    // 2. `resume` used outside an operation handler clause (top-level or inside `return` clause) -> E04007.
    let bad_resume = "\
effect State s {
  get :: Unit -> s
}

outsideResume :: Int -> Int
outsideResume x = resume x

inReturnResume :: Int
inReturnResume = handle (perform get ()) with {
  return x -> resume x
  get () -> resume 0
}
";
    let res_bag = check_source("bad_resume.emet", bad_resume);
    let res_diags = res_bag.resolve();
    let e04007_count = res_diags
        .iter()
        .filter(|d| d.code() == DiagnosticCode::from_static("E04007"))
        .count();
    assert_eq!(
        e04007_count, 2,
        "expected 2 E04007 diagnostics for invalid `resume` usages, got: {res_diags:?}"
    );
}

#[test]
fn adr0004_a1_evaluates_tail_resumptive_abortive_and_general_cont_handlers() {
    // 1. TailResumptive (`State` / `Reader`), including TCO-safe loop under `handle`.
    let tail_resumptive_src = "\
effect Reader r {
  ask :: Unit -> r
}

sumWithAsk :: Int -> Int -> <Reader Int> Int
sumWithAsk 0 acc = acc
sumWithAsk n acc = sumWithAsk (n - 1) (acc + perform ask ())

runTail :: Int
runTail = handle (sumWithAsk 25000 0) with {
  return x -> x
  ask () -> resume 2
}
";
    let tr_mod = parse_module(
        "tail_res.emet",
        tail_resumptive_src,
        &mut DiagnosticBag::new(),
    )
    .expect("parses");
    // Verify classifier marks `ask () -> resume 2` as TailResumptive.
    let run_tail_eq = tr_mod
        .decls
        .iter()
        .find_map(|d| match &d.node {
            Decl::FunEq(eq) if eq.name == "runTail" => Some(eq),
            _ => None,
        })
        .expect("runTail eq");
    if let emet::syntax::EqBody::Simple(e) = &run_tail_eq.body
        && let Expr::Handle { op_clauses, .. } = &e.node
    {
        assert_eq!(
            classify_handler_clause(&op_clauses[0].node.body.node),
            HandlerKind::TailResumptive
        );
    } else {
        panic!("expected Handle in runTail");
    }

    let tr_res = compile_and_eval(
        "tail_res.emet",
        tail_resumptive_src,
        "runTail",
        vec![],
        &EvalConfig::default(),
    )
    .expect("tail-resumptive 25,000-step loop completes");
    assert_eq!(tr_res.value, Value::Int(BigInt::from_i64(50_000)));
    assert!(
        tr_res.stats.max_non_tail_depth <= 4,
        "tail-resumptive handler should keep non-tail depth bounded, got {}",
        tr_res.stats.max_non_tail_depth
    );

    // 2. Abortive (`Abort` without `resume`) short-circuits immediately.
    let abortive_src = "\
effect Abort {
  abort :: String -> a
}

safeCalc :: Int -> <Abort> Int
safeCalc x = x == 0 ? perform abort \"zero\" : x * 5

runAbortZero :: Int
runAbortZero = handle (1 + safeCalc 0) with {
  return x -> x
  abort _ -> -1
}

runAbortOk :: Int
runAbortOk = handle (1 + safeCalc 5) with {
  return x -> x
  abort _ -> -1
}
";
    let ab_mod =
        parse_module("abort.emet", abortive_src, &mut DiagnosticBag::new()).expect("parses");
    let ab_eq = ab_mod
        .decls
        .iter()
        .find_map(|d| match &d.node {
            Decl::FunEq(eq) if eq.name == "runAbortZero" => Some(eq),
            _ => None,
        })
        .expect("runAbortZero eq");
    if let emet::syntax::EqBody::Simple(e) = &ab_eq.body
        && let Expr::Handle { op_clauses, .. } = &e.node
    {
        assert_eq!(
            classify_handler_clause(&op_clauses[0].node.body.node),
            HandlerKind::Abortive
        );
    }
    let ab_zero = compile_and_eval(
        "abort.emet",
        abortive_src,
        "runAbortZero",
        vec![],
        &EvalConfig::default(),
    )
    .expect("abort zero");
    assert_eq!(ab_zero.value, Value::Int(BigInt::from_i64(-1)));
    let ab_ok = compile_and_eval(
        "abort.emet",
        abortive_src,
        "runAbortOk",
        vec![],
        &EvalConfig::default(),
    )
    .expect("abort ok");
    assert_eq!(ab_ok.value, Value::Int(BigInt::from_i64(26)));

    // 3. GeneralCont (multi-shot `Choice` resuming twice, plus first-class `resume` state-passing).
    let general_cont_src = "\
effect Choice {
  choose :: Unit -> Bool
}

pickSum :: Unit -> <Choice> Int
pickSum () = (perform choose () ? 1 : 2) + (perform choose () ? 10 : 20)

allChoices :: List Int
allChoices = handle (pickSum ()) with {
  return x -> [x]
  choose () -> resume True ++ resume False
}

effect State s {
  get :: Unit -> s
  put :: s -> Unit
}

counterProg :: Unit -> <State Int> Int
counterProg () = incThenRead (perform put (perform get () + 5))
  where {
    incThenRead _ = perform get ()
  }

runState :: Int -> (Unit -> <State Int> Int) -> Int
runState init act = (handle (act ()) with {
  return x -> constFn x
  get () -> getStep resume
  put v -> putStep resume v
}) init
  where {
    constFn x _ = x
    getStep k s = k s s
    putStep k v _ = k () v
  }

stateOut :: Int
stateOut = runState 10 counterProg
";
    let gc_mod = parse_module(
        "general_cont.emet",
        general_cont_src,
        &mut DiagnosticBag::new(),
    )
    .expect("parses");
    let gc_eq = gc_mod
        .decls
        .iter()
        .find_map(|d| match &d.node {
            Decl::FunEq(eq) if eq.name == "allChoices" => Some(eq),
            _ => None,
        })
        .expect("allChoices eq");
    if let emet::syntax::EqBody::Simple(e) = &gc_eq.body
        && let Expr::Handle { op_clauses, .. } = &e.node
    {
        assert_eq!(
            classify_handler_clause(&op_clauses[0].node.body.node),
            HandlerKind::GeneralCont
        );
    }

    let choices_res = compile_and_eval(
        "general_cont.emet",
        general_cont_src,
        "allChoices",
        vec![],
        &EvalConfig::default(),
    )
    .expect("allChoices evaluates");
    assert_eq!(
        choices_res.value,
        Value::List(vec![
            Value::Int(BigInt::from_i64(11)),
            Value::Int(BigInt::from_i64(21)),
            Value::Int(BigInt::from_i64(12)),
            Value::Int(BigInt::from_i64(22)),
        ])
    );

    let state_res = compile_and_eval(
        "general_cont.emet",
        general_cont_src,
        "stateOut",
        vec![],
        &EvalConfig::default(),
    )
    .expect("stateOut evaluates");
    assert_eq!(state_res.value, Value::Int(BigInt::from_i64(15)));
}

#[test]
fn adr0004_a2_effect_error_diagnostics_use_option2_format_and_expected_spans() {
    let src = "\
effect Log {
  log :: String -> Unit
}

needLog :: (Int -> <|e> Int) -> Int -> <|e> Int
needLog f x = f x

logOne :: Int -> <Log> Int
logOne x = doLog (perform Log.log \"x\") x
  where {
    doLog _ v = v
  }

pureCaller :: Int -> Int
pureCaller x = needLog logOne x
";
    let bag = check_source("diag_format.emet", src);
    let diags = bag.resolve();
    assert!(
        has_code(&diags, "E04001"),
        "expected E04001 diagnostic, got: {diags:?}"
    );
    let e = diags
        .iter()
        .find(|d| d.code() == DiagnosticCode::from_static("E04001"))
        .expect("E04001");
    let call_off = src.find("needLog logOne x").expect("call site");
    assert!(
        e.span().range.start >= call_off,
        "diagnostic span {:?} should point at call site around offset {call_off}",
        e.span()
    );
    let mut sm = SourceMap::new();
    sm.insert("diag_format.emet", src);
    let rendered = format_diagnostics(&bag, &sm, OutputFormat::Human, false);
    assert!(
        rendered.contains("<Log>") || rendered.contains("Log"),
        "rendered diagnostic must mention `<Log>`: {rendered}"
    );

    // Also verify Option-2 row formatting `<|e>` / `<E1 | e>` on row mismatch diagnostic
    let row_mismatch_src = "\
effect Log {
  log :: String -> Unit
}

effect Trace {
  trace :: String -> Unit
}

f :: (Int -> <Log | e> Int) -> Int -> <Log | e> Int
f g x = g x

h :: Int -> <|e> Int
h x = x

bad :: Int -> <Trace | e> Int
bad x = f h x
";
    let row_bag = check_source("row_mismatch.emet", row_mismatch_src);
    let row_diags = row_bag.resolve();
    assert!(
        has_code(&row_diags, "E04001"),
        "expected E04001 for `<Log | e>` vs `<Trace | e>`, got: {row_diags:?}"
    );
    let msg = &row_diags
        .iter()
        .find(|d| d.code() == DiagnosticCode::from_static("E04001"))
        .unwrap()
        .message();
    assert!(
        msg.contains("<Log") && (msg.contains("| e>") || msg.contains("|e>")),
        "effect diagnostic must format open rows with Option 2 `<...|e>` syntax, got: {msg}"
    );

    // Verify peg-hs AST JSON decoding for `EffectDecl`, `ExprPerform`, `ExprHandle`, `ExprResume`, and `TyFun` with row.
    let peg_json = r#"{
  "cst": {
    "type": "rule",
    "kind": "Module",
    "label": null,
    "range": { "start": { "offset": 0, "line": 1, "column": 1 }, "end": { "offset": 10, "line": 1, "column": 11 } },
    "children": []
  },
  "ast": {
    "type": "Module",
    "constructor": "Module",
    "fields": [[
      {
        "type": "Decl",
        "constructor": "EffectDecl",
        "fields": [
          "State",
          ["s"],
          [
            ["get", {
              "type": "Type",
              "constructor": "TyFun",
              "fields": [
                { "type": "Type", "constructor": "TyUnit", "fields": [] },
                { "type": "Type", "constructor": "TyVar", "fields": ["s"] }
              ]
            }]
          ],
          "private"
        ]
      },
      {
        "type": "Decl",
        "constructor": "TypeSigDecl",
        "fields": [
          "run",
          {
            "type": "Type",
            "constructor": "TyFun",
            "fields": [
              { "type": "Type", "constructor": "TyUnit", "fields": [] },
              { "type": "Type", "constructor": "TyCon", "fields": ["Int"] },
              { "type": "EffRow", "constructor": "EffRow", "fields": [[], null] }
            ]
          },
          "private"
        ]
      },
      {
        "type": "Decl",
        "constructor": "FunEqDecl",
        "fields": [
          "run",
          [{ "type": "Pat", "constructor": "PatUnit", "fields": [] }],
          {
            "type": "Expr",
            "constructor": "ExprHandle",
            "fields": [
              {
                "type": "Expr",
                "constructor": "ExprPerform",
                "fields": ["State", "get", [{ "type": "Expr", "constructor": "ExprUnit", "fields": [] }]]
              },
              [
                [
                  { "type": "Pat", "constructor": "PatVar", "fields": ["x"] },
                  { "type": "Expr", "constructor": "ExprVar", "fields": ["x"] }
                ]
              ],
              [
                [
                  "State",
                  "get",
                  [{ "type": "Pat", "constructor": "PatUnit", "fields": [] }],
                  {
                    "type": "Expr",
                    "constructor": "ExprApp",
                    "fields": [
                      { "type": "Expr", "constructor": "ExprResume", "fields": [] },
                      { "type": "Expr", "constructor": "ExprNat", "fields": ["42"] }
                    ]
                  }
                ]
              ]
            ]
          },
          []
        ]
      }
    ]]
  },
  "errors": []
}"#;
    let parsed = decode_peg_json(peg_json).expect("decode peg json");
    let mut peg_bag = DiagnosticBag::new();
    let peg_mod = peg_ast_to_module("peg.emet", &parsed, &mut peg_bag).expect("peg ast");
    assert!(!peg_bag.has_errors(false));
    check_module("peg.emet", "", &peg_mod, &mut peg_bag);
    assert!(
        !peg_bag.has_errors(false),
        "peg module check: {:?}",
        peg_bag.resolve()
    );
}

#[test]
fn adr0004_a3_rejects_effect_on_partial_application_arrow() {
    // 1. 2-arg function `f :: a -> <File> b -> c` (effect on 1st arrow while equation binds 2 args) -> E04004.
    let partial_arrow = "\
f :: a -> <File> b -> c
f x y = x
";
    let bag1 = check_source("partial_arrow.emet", partial_arrow);
    let diags1 = bag1.resolve();
    assert!(bag1.has_errors(false));
    assert!(
        has_code(&diags1, "E04004"),
        "expected E04004 for partial-application arrow effect, got: {diags1:?}"
    );

    // 2. 1-arg function `g :: <File> a -> b` (leading effect before 1st arrow) -> E04004.
    let leading_on_fn = "\
g :: <File> Int -> Int
g x = x
";
    let bag2 = check_source("leading_on_fn.emet", leading_on_fn);
    let diags2 = bag2.resolve();
    assert!(bag2.has_errors(false));
    assert!(
        has_code(&diags2, "E04004"),
        "expected E04004 for leading effect on 1-arg function, got: {diags2:?}"
    );

    // 3. 2-arg function with effect on 2nd arrow `h :: String -> Int -> <File> String` -> valid.
    // 4. 2-arg function with empty `<>` on 1st arrow `k :: Int -> <> Int -> Int` -> valid (equivalent to pure).
    let valid_positions = "\
h :: String -> Int -> <File> String
h p _ = perform File.read p

k :: Int -> <> Int -> Int
k x y = x + y
";
    let bag3 = check_source("valid_positions.emet", valid_positions);
    assert!(
        !bag3.has_errors(false),
        "effects on n-th arrow and empty `<>` must be accepted, got: {:?}",
        bag3.resolve()
    );
}
