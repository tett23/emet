use super::*;
use std::rc::Weak;

thread_local! {
    static LOCAL_FRAMES: RefCell<Option<Vec<Weak<EnvNode>>>> = const { RefCell::new(None) };
}

pub(super) fn record_local_frame(env: &Env) {
    LOCAL_FRAMES.with(|frames| {
        if let Some(frames) = frames.borrow_mut().as_mut() {
            frames.push(Rc::downgrade(&env.0));
        }
    });
}

fn start_recording_frames() {
    LOCAL_FRAMES.with(|frames| assert!(frames.borrow_mut().replace(Vec::new()).is_none()));
}

fn recorded_frames() -> Vec<Weak<EnvNode>> {
    LOCAL_FRAMES.with(|frames| frames.borrow_mut().take().unwrap())
}

#[test]
fn adr0049_a1_release_local_frames() {
    let mut observations = Vec::new();
    for (label, body) in [
        ("forced", "a\n  where {\n    a = 11\n  }"),
        ("unused", "11\n  where {\n    a = 12\n  }"),
        ("local", "f 10\n  where {\n    f x = x + 1\n  }"),
        (
            "recursive",
            "f 10\n  where {\n    f :: Int -> Int\n    f n = case n of { 0 -> 1; _ -> 1 + f (n - 1)\n  }\n  }",
        ),
    ] {
        let source = format!("pub main :: Int\nmain = {body}\n");
        start_recording_frames();
        for _ in 0..32 {
            let result = compile_and_eval(
                "where-lifetime.emet",
                &source,
                "main",
                vec![],
                &EvalConfig::default(),
            )
            .unwrap();
            assert_eq!(result.value, Value::Int(BigInt::from_i64(11)));
        }
        let frames = recorded_frames();
        let alive = frames
            .iter()
            .filter(|weak| weak.upgrade().is_some())
            .count();
        observations.push((label, frames.len(), alive));
    }
    assert_eq!(
        observations,
        [
            ("forced", 32, 0),
            ("unused", 32, 0),
            ("local", 32, 0),
            ("recursive", 32, 0)
        ]
    );
}

fn test_module(src: &str) -> Module {
    let mut diagnostics = DiagnosticBag::new();
    parse_module("where-lifetime.emet", src, &mut diagnostics)
        .unwrap_or_else(|| panic!("{:?}", diagnostics.resolve()))
}

const PARTIAL_SOURCE: &str = "
pub make :: Int -> Int
make = add 2
  where {
    base :: Int
    base = 8
    add :: Int -> Int -> Int
    add a b = a + b + base
  }
pub main :: Int
main = apply make
  where {
    base = 100
    apply f = f 1 + (base - 100)
  }
";

#[test]
fn adr0049_i1_definition_edges() {
    let module = test_module(PARTIAL_SOURCE);
    let program = Program::from_module(&module);
    let config = EvalConfig::default();
    let mut machine = Machine::new(&program, &config, None);
    let env = machine.build_where_env(&program.functions["make"], program.top_env());
    let weak = Rc::downgrade(&env.0);
    let EnvNode::LocalFrame { bindings, .. } = &*env.0 else {
        panic!("expected local frame");
    };
    let LocalBinding::Function(template) = &bindings["add"] else {
        panic!("expected function binding");
    };
    let LocalBinding::Delayed(cell) = &bindings["base"] else {
        panic!("expected delayed binding");
    };
    let (template, cell) = (Rc::clone(template), Arc::clone(cell));
    drop(env);
    assert!(weak.upgrade().is_none());
    assert!(template.captured_env.is_none());
    assert!(matches!(*cell.lock(), ThunkState::Pending(_)));

    start_recording_frames();
    let closed = test_module("pub main :: Int\nmain = 11\n");
    assert_eq!(
        eval_function(&closed, "main", vec![], &config)
            .unwrap()
            .value,
        int(11)
    );
    assert!(recorded_frames().is_empty());
}

#[test]
fn adr0049_i2_memo_cells() {
    let module = test_module(PARTIAL_SOURCE);
    let program = Program::from_module(&module);
    let config = EvalConfig {
        enable_profiling: true,
        ..EvalConfig::default()
    };
    let mut machine = Machine::new(&program, &config, None);
    let def = &program.functions["make"];
    let first = machine.build_where_env(def, program.top_env());
    let second = machine.build_where_env(def, program.top_env());
    let (Some(RuntimeVal::Thunk(a)), Some(RuntimeVal::Thunk(b)), Some(RuntimeVal::Thunk(c))) = (
        first.lookup("base"),
        first.lookup("base"),
        second.lookup("base"),
    ) else {
        panic!("expected delayed binding on both calls");
    };
    let (
        ResolvedThunk::Local { cell: a_cell, .. },
        ResolvedThunk::Local { cell: b_cell, .. },
        ResolvedThunk::Local { cell: c_cell, .. },
    ) = (&a, &b, &c)
    else {
        panic!("expected local cells");
    };
    assert!(Arc::ptr_eq(a_cell, b_cell));
    assert!(!Arc::ptr_eq(a_cell, c_cell));
    for cell in [a, b, c] {
        let result = machine.force_single_thunk(RuntimeVal::Thunk(cell)).unwrap();
        assert_eq!(public_value(&result), Value::Nat(BigNat::from_u64(8)));
    }
    machine.finalize_profiler();
    let thunks = machine.stats.profile.unwrap().thunks;
    assert_eq!((thunks.created, thunks.forced, thunks.memo_hits), (2, 2, 1));

    let mutual = test_module(
        "
pub main :: Int
main = x
  where {
    x :: Int
    y :: Int
    x = y
    y = x
  }
",
    );
    let diag = eval_function(&mutual, "main", vec![], &config).unwrap_err();
    assert_eq!(diag.code().as_str(), "E04102");
}

fn int(n: i64) -> Value {
    Value::Int(BigInt::from_i64(n))
}

#[test]
fn adr0049_i3_a2_escaping_closure() {
    start_recording_frames();
    let result = compile_and_eval(
        "where-lifetime.emet",
        PARTIAL_SOURCE,
        "main",
        vec![],
        &EvalConfig::default(),
    )
    .unwrap();
    assert_eq!(result.value, int(11));
    assert!(recorded_frames().len() >= 2);

    let module = test_module(PARTIAL_SOURCE);
    let program = Program::from_module(&module);
    let config = EvalConfig::default();
    let mut machine = Machine::new(&program, &config, None);
    start_recording_frames();
    let closure = machine
        .run_function_raw(Rc::clone(&program.functions["make"]), vec![])
        .unwrap();
    drop(machine);
    let frames = recorded_frames();
    assert_eq!(frames.len(), 1);
    assert!(frames[0].upgrade().is_some());
    let mut machine = Machine::new(&program, &config, None);
    let value = machine
        .eval_pure_subcall(closure.clone(), vec![value_to_runtime(int(1))])
        .unwrap();
    assert_eq!(public_value(&value), int(11));
    assert!(frames[0].upgrade().is_some());
    drop(closure);
    drop(machine);
    assert!(frames[0].upgrade().is_none());
}

struct ReenterHost(RefCell<Vec<String>>);

impl HostEffectHandler for ReenterHost {
    fn handle_host_effect(
        &self,
        effect: &str,
        op: &str,
        args: &[Value],
    ) -> Result<Value, Diagnostic> {
        if let ("Console", "print", [Value::String(message)]) = (effect, op, args) {
            self.0.borrow_mut().push(format!("{effect}.{op}:{message}"));
            return Ok(Value::Unit);
        }
        let ("Clock", "now", [Value::Unit]) = (effect, op, args) else {
            panic!("unexpected effect {effect}.{op}");
        };
        self.0.borrow_mut().push(format!("{effect}.{op}"));
        let inner = test_module(
            "
pub value :: Int
value = n + n
  where {
    n = 3
  }
",
        );
        eval_function(&inner, "value", vec![], &EvalConfig::default()).map(|r| r.value)
    }
}

fn assert_stats(stats: &EvalStats, steps: u64, tail_calls: u64, depth: usize, trace: &[&str]) {
    assert_eq!(
        (stats.steps, stats.tail_calls, stats.max_non_tail_depth),
        (steps, tail_calls, depth)
    );
    assert_eq!(stats.trace, trace);
}

/// Emet ADR 0049 I4 and ADR 0082 I1: frozen local `where` layers keep their
/// functions and unevaluated bindings.
#[test]
fn adr0049_i4_adr0082_i1_observations() {
    check_where_observations();
}

/// Emet ADR 0081 I5: handlers that keep their continuations see the same
/// values, steps, traces and frozen results as before the guards were added.
#[test]
fn adr0081_i5_observations() {
    check_where_observations();
}

#[test]
fn adr0081_i6_owner_recorded() {
    let module = test_module(PARTIAL_SOURCE);
    let program = Program::from_module(&module);
    let config = EvalConfig::default();
    let mut machine = Machine::new(&program, &config, None);
    let env = machine.build_where_env(&program.functions["make"], program.top_env());
    let Some(RuntimeVal::Thunk(thunk)) = env.lookup("base") else {
        panic!("expected delayed binding");
    };
    let ResolvedThunk::Local { cell, .. } = &thunk else {
        panic!("expected local cell");
    };
    let me = std::thread::current().id();
    let busy_owner = |cell: &MemoCell<EvalWhereThunkSpec>| match &*cell.lock() {
        ThunkState::Busy { owner, guard, .. } => Some((*owner, guard_alive(guard))),
        ThunkState::Pending(_) | ThunkState::Done(_) => None,
    };

    let ThunkStart::Eval(first) = thunk.start(0, None) else {
        panic!("expected the evaluation to start");
    };
    assert_eq!(busy_owner(cell), Some((me, true)));
    assert!(matches!(
        thunk.start(0, None),
        ThunkStart::Busy(super::BusyCell { site: Some(_), .. })
    ));

    drop(first);
    assert_eq!(busy_owner(cell), Some((me, false)));
    let ThunkStart::Eval(second) = thunk.start(0, None) else {
        panic!("expected a released cell to start again");
    };
    assert_eq!(busy_owner(cell), Some((me, true)));

    second.update.complete(RuntimeVal::Nat(BigNat::from_u64(8)));
    drop(second);
    assert!(matches!(
        thunk.start(0, None),
        ThunkStart::Done(RuntimeVal::Nat(_))
    ));
}

fn check_where_observations() {
    let config = EvalConfig {
        record_trace: true,
        ..EvalConfig::default()
    };
    let mutual = test_module(
        "
pub main :: Int
main = f 3
  where {
    f :: Int -> Int
    f 0 = 11
    f n = g (n - 1)
    g :: Int -> Int
    g n = f n
  }
",
    );
    let result = eval_function(&mutual, "main", vec![], &config).unwrap();
    assert_eq!(result.value, int(11));
    assert_stats(
        &result.stats,
        68,
        7,
        1,
        &[
            "call:main",
            "call:f",
            "call:g",
            "call:f",
            "call:g",
            "call:f",
            "call:g",
            "call:f",
        ],
    );
    let mut exact = config.clone();
    exact.step_limit = result.stats.steps;
    assert_eq!(
        eval_function(&mutual, "main", vec![], &exact).unwrap(),
        result
    );
    exact.step_limit -= 1;
    let diag = eval_function(&mutual, "main", vec![], &exact).unwrap_err();
    assert_eq!(diag.code().as_str(), "E04100");

    let continuation = test_module(
        "
effect Choice {
  choose :: Unit -> Bool
}
pub main :: List Int
main = handle chooseWithLocal 3 with {
  return xs -> xs
  Choice.choose () -> resume True ++ resume False
}
chooseWithLocal n = addChoice n (perform Choice.choose ())
  where {
    bonus = 8
    addChoice n b = [b ? n + bonus : n]
  }
",
    );
    let result = eval_function(&continuation, "main", vec![], &config).unwrap();
    assert_eq!(result.value, Value::List(vec![int(11), int(3)]));
    assert_stats(
        &result.stats,
        65,
        3,
        2,
        &[
            "call:main",
            "call:chooseWithLocal",
            "call:addChoice",
            "thunk:bonus",
            "call:addChoice",
        ],
    );

    let host = ReenterHost(RefCell::new(Vec::new()));
    let host_module = test_module(
        "
import std::Clock
import std::Console
pub main :: <Clock, Console> Int
main = now () + after (Console.print \"between\") + now ()
  where {
    bonus = 1 + 2
    now u = Clock.now u + bonus
    after () = 0
  }
",
    );
    let host_config = EvalConfig {
        allowed_effects: Some(BTreeSet::from(["Clock".to_owned(), "Console".to_owned()])),
        ..config.clone()
    };
    let result =
        eval_function_with_host(&host_module, "main", vec![], &host_config, &host).unwrap();
    assert_eq!(result.value, int(18));
    assert_eq!(
        *host.0.borrow(),
        ["Clock.now", "Console.print:between", "Clock.now"]
    );
    assert_stats(
        &result.stats,
        88,
        0,
        2,
        &[
            "call:main",
            "call:now",
            "thunk:bonus",
            "call:after",
            "call:now",
        ],
    );

    let frozen_src = test_module(
        "
pub make :: Int -> Int
make = force ? add 2 : add 2
  where {
    force = value > 0
    value :: Int
    value = 8
    unused = 100
    add a b = a + b + value
  }
",
    );
    let frozen = eval_module_binding_frozen(&frozen_src, "make", &config).unwrap();
    let FrozenVal::PartialFn { env: Some(env), .. } = &frozen else {
        panic!("expected frozen function");
    };
    let layers = env.layers();
    let [FrozenLayer::Local(layer)] = layers.as_slice() else {
        panic!("expected one local layer, got {layers:?}");
    };
    let layer: BTreeMap<&str, &FrozenLocal> = layer
        .iter()
        .map(|(name, local)| (name.as_str(), local))
        .collect();
    assert!(matches!(
        layer["add"],
        FrozenLocal::Function { arity: 2, equations, .. } if equations.len() == 1
    ));
    assert!(matches!(
        layer["force"],
        FrozenLocal::Value(FrozenVal::Bool(true))
    ));
    assert!(matches!(
        layer["value"],
        FrozenLocal::Value(FrozenVal::Nat(n)) if *n == BigNat::from_u64(8)
    ));
    assert!(matches!(
        layer["unused"],
        FrozenLocal::Deferred { expr, type_hint: None }
            if matches!(&expr.node, Expr::Nat(n) if *n == BigNat::from_u64(100))
    ));
    for _ in 0..2 {
        let (result, restored_stats) = invoke_frozen_callable(
            &frozen_src,
            &frozen,
            vec![FrozenVal::Int(BigInt::from_i64(1))],
            &config,
            None,
        )
        .unwrap();
        assert_eq!(show_frozen_val(&result).as_bytes(), b"11");
        // `value` is restored as an evaluated cell of the local frame, so
        // reading it takes one step more than reading a plain scope binding
        // did before Emet ADR 0082, the same as without freezing.
        assert_stats(&restored_stats, 13, 0, 0, &["call:add"]);
    }
}

/// Collects the `SingleTest` bodies of a frozen `TestTree`, as `emet test`
/// lowers them (Emet ADR 0008).
fn frozen_single_tests(tree: &FrozenVal, out: &mut Vec<(String, FrozenVal)>) {
    let FrozenVal::Data {
        ctor_name, fields, ..
    } = tree
    else {
        panic!("expected a TestTree, got {tree:?}");
    };
    match (ctor_name.as_str(), fields.as_slice()) {
        ("Group", [FrozenVal::String(_), FrozenVal::List(children)]) => {
            for child in children {
                frozen_single_tests(child, out);
            }
        }
        ("SingleTest", [FrozenVal::String(name), _, body]) => {
            out.push((name.clone(), body.clone()));
        }
        (other, _) => panic!("unexpected TestTree node `{other}`"),
    }
}

type FrozenRun = (String, Result<Vec<String>, String>);

/// Freezes `tests` of `src` and runs each test body from the frozen value on
/// another thread, the way `emet test` runs it. Returns the trace of the
/// freezing evaluation and, for each test, the trace of its run or the
/// message of its failure.
fn run_frozen_tests(src: &str) -> (Vec<String>, Vec<FrozenRun>) {
    let module = test_module(src);
    let config = EvalConfig::default();
    let (tree, freeze_stats) =
        eval_module_binding(&module, "tests", &config, freeze_runtime_val).unwrap();
    let mut bodies = Vec::new();
    frozen_single_tests(&tree, &mut bodies);
    let (module, config) = (&module, &config);
    let runs = std::thread::scope(|scope| {
        bodies
            .into_iter()
            .map(|(name, body)| {
                let run = scope.spawn(move || {
                    invoke_frozen_callable(module, &body, vec![FrozenVal::Unit], config, None)
                        .map(|(_, stats)| stats.trace)
                        .map_err(|diagnostic| diagnostic.message().to_owned())
                });
                (name, run.join().unwrap())
            })
            .collect()
    });
    (freeze_stats.trace, runs)
}

#[test]
fn adr0082_a1_frozen_where_thunk() {
    let (_, runs) = run_frozen_tests(
        "
import std::Test

tests :: TestTree
tests = describe \"frozen\" [it \"where-thunk\" check]
  where {
    expected :: Nat
    expected = 4
    check :: Unit -> <Fail> Unit
    check () = assertEqual \"four\" 4 expected
  }
",
    );
    assert_eq!(runs, [("where-thunk".to_owned(), Ok(Vec::new()))]);
}

#[test]
fn adr0082_a1_frozen_where_fn() {
    let (_, runs) = run_frozen_tests(
        "
import std::Test

tests :: TestTree
tests = describe \"frozen\" [it \"where-fn\" check]
  where {
    double :: Nat -> Nat
    double n = n + n
    check :: Unit -> <Fail> Unit
    check () = assertEqual \"four\" 4 (double 2)
  }
",
    );
    assert_eq!(runs, [("where-fn".to_owned(), Ok(Vec::new()))]);
}

/// Emet ADR 0082 I2 and I3: freezing does not evaluate the thunk, and the
/// restored thunk is evaluated once even when the test requests it twice.
#[test]
fn adr0082_i2_i3_deferred_once() {
    let (freeze_trace, runs) = run_frozen_tests(
        "
import std::Test

tests :: TestTree
tests = describe \"frozen\" [it \"deferred-once\" check]
  where {
    counted :: Nat
    counted = case perform Trace.trace \"forced\" of { () -> 2 }
    check :: Unit -> <Fail, Trace> Unit
    check () = assertEqual \"four\" 4 (counted + counted)
  }
",
    );
    assert!(freeze_trace.is_empty(), "{freeze_trace:?}");
    assert_eq!(
        runs,
        [("deferred-once".to_owned(), Ok(vec!["forced".to_owned()]))]
    );
}

/// Emet ADR 0082 I4: a restored local function wins over a binding of the
/// same name in an outer layer. A local `where` cannot nest, so the only
/// layer outside it is the module scope.
#[test]
fn adr0082_i4_shadowed_sibling() {
    let (_, runs) = run_frozen_tests(
        "
import std::Test

double :: Nat -> Nat
double n = n * 10

tests :: TestTree
tests = describe \"frozen\" [it \"shadowed\" check]
  where {
    double :: Nat -> Nat
    double n = n + n
    check :: Unit -> <Fail> Unit
    check () = assertEqual \"four\" 4 (double 2)
  }
",
    );
    assert_eq!(runs, [("shadowed".to_owned(), Ok(Vec::new()))]);
}

/// Emet ADR 0082 I1: two tests whose functions capture the same `where`
/// frame both keep its bindings after one `TestTree` is frozen.
#[test]
fn adr0082_i1_shared_frame() {
    let (_, runs) = run_frozen_tests(
        "
import std::Test

tests :: TestTree
tests = describe \"frozen\" [it \"first\" first, it \"second\" second]
  where {
    expected :: Nat
    expected = 4
    double :: Nat -> Nat
    double n = n + n
    first :: Unit -> <Fail> Unit
    first () = assertEqual \"four\" expected (double 2)
    second :: Unit -> <Fail> Unit
    second () = assertEqual \"four\" (double 2) expected
  }
",
    );
    assert_eq!(
        runs,
        [
            ("first".to_owned(), Ok(Vec::new())),
            ("second".to_owned(), Ok(Vec::new()))
        ]
    );
}

const SHARED_TUPLE: &str = "
import std::Test

callFirst :: ((Unit -> Nat), Nat) -> Unit -> <Fail> Unit
callFirst p () = assertEqual \"outer\" 4 (first p ())

first :: ((Unit -> Nat), Nat) -> Unit -> Nat
first (g, _) () = g ()

size :: ((Unit -> Nat), Nat) -> Nat
size (_, n) = n

pick :: Nat -> TestTree -> TestTree
pick 1 t = t

tests :: TestTree
tests = pick (size pair) (describe \"shared\" [it \"inner\" check, it \"outer\" (callFirst pair)])
  where {
    k :: Nat
    k = 4
    f :: Unit -> Nat
    f () = k
    pair :: ((Unit -> Nat), Nat)
    pair = (f, 1)
    check :: Unit -> <Fail> Unit
    check () = assertEqual \"inner\" 4 (first pair ())
  }
";

#[test]
fn adr0165_i2_tuple_shared_inside_and_outside_its_scope() {
    let src = SHARED_TUPLE.replace("\"inner\" 4 (first pair ())", "\"inner\" 1 (size pair)");
    let (_, runs) = run_frozen_tests(&src);
    assert_eq!(
        runs,
        [
            ("inner".to_owned(), Ok(Vec::new())),
            ("outer".to_owned(), Ok(Vec::new()))
        ]
    );
}

#[test]
fn adr0165_i1_deep_shared_tuple_in_a_test_body() {
    let (_, runs) = run_frozen_tests(
        "
import std::Test

data T = L | N T T

grow :: Nat -> T -> T
grow 0 x = x
grow n x = grow (n - 1) (N x x)

leaf :: T -> Nat
leaf L = 1
leaf (N a _) = leaf a

use :: T -> Unit -> <Fail> Unit
use t () = assertEqual \"leaf\" 1 (leaf t)

pick :: Nat -> TestTree -> TestTree
pick 1 t = t

tests :: TestTree
tests = pick (leaf t) (describe \"deep\" [it \"a\" (use t), it \"b\" check])
  where {
    t :: T
    t = grow 60 L
    check :: Unit -> <Fail> Unit
    check () = use t ()
  }
",
    );
    assert_eq!(runs.len(), 2);
    assert!(runs.iter().all(|(_, r)| r.is_ok()), "{runs:?}");
}

/// The function of the tuple is called inside its own scope.
#[test]
fn adr0166_i1_function_called_inside_its_scope() {
    let (_, runs) = run_frozen_tests(SHARED_TUPLE);
    assert_eq!(
        runs,
        [
            ("inner".to_owned(), Ok(Vec::new())),
            ("outer".to_owned(), Ok(Vec::new()))
        ]
    );
}

/// A top-level function with the name of the local one must not be called instead.
#[test]
fn adr0166_i1_top_level_function_of_the_same_name() {
    let src = SHARED_TUPLE.replace(
        "tests :: TestTree",
        "f :: Unit -> Nat\nf () = 9\n\ntests :: TestTree",
    );
    let (_, runs) = run_frozen_tests(&src);
    assert_eq!(
        runs,
        [
            ("inner".to_owned(), Ok(Vec::new())),
            ("outer".to_owned(), Ok(Vec::new()))
        ]
    );
}

#[test]
fn adr0166_i2_two_functions_share_a_restored_frame() {
    let (freeze, runs) = run_frozen_tests(
        "
import std::Test

both :: (Unit -> <Trace> Nat) -> (Unit -> <Trace> Nat) -> Unit -> <Fail, Trace> Unit
both a b () = assertEqual \"sum\" 8 (a () + b ())

tests :: TestTree
tests = describe \"g\" [it \"both\" (both a b), it \"again\" (both b a)]
  where {
    k :: Nat
    k = case perform Trace.trace \"k\" of { () -> 4 }
    a :: Unit -> <Trace> Nat
    a () = k
    b :: Unit -> <Trace> Nat
    b () = k
  }
",
    );
    assert_eq!(freeze, Vec::<String>::new());
    assert_eq!(
        runs,
        [
            ("both".to_owned(), Ok(vec!["k".to_owned()])),
            ("again".to_owned(), Ok(vec!["k".to_owned()]))
        ]
    );
}

#[test]
fn adr0166_i1_i3_evaluated_lazy_values() {
    let (_, runs) = run_frozen_tests(
        "
import std::Test

data S = S Nat S

hd :: S -> Nat
hd (S n _) = n

nx :: S -> S
nx (S _ s) = s

call :: ((Unit -> Nat), Nat) -> Nat
call (g, _) = g ()

snd2 :: ((Unit -> Nat), Nat) -> Nat
snd2 (_, n) = n

mk :: ((Unit -> Nat), Nat) -> ((Unit -> Nat), Nat)
mk p = (\\() -> snd2 p, 4)

tk :: Nat -> List Nat -> Nat
tk 0 _ = 0
tk n (x : xs) = x + tk (n - 1) xs

pick :: Nat -> TestTree -> TestTree
pick 10 t = t

tests :: TestTree
tests = pick (call pair + hd (nx ones) + tk 3 xs) (describe \"g\" [it \"argument\" a, it \"data\" b, it \"list\" c])
  where {
    pair :: ((Unit -> Nat), Nat)
    pair = mk (lazy pair)
    ones :: S
    ones = S 1 (lazy ones)
    xs :: List Nat
    xs = 1 : lazy (3 : lazy xs)
    a :: Unit -> <Fail> Unit
    a () = assertEqual \"a\" 4 (call pair)
    b :: Unit -> <Fail> Unit
    b () = assertEqual \"b\" 1 (hd (nx (nx ones)))
    c :: Unit -> <Fail> Unit
    c () = assertEqual \"c\" 9 (tk 5 xs)
  }
",
    );
    assert_eq!(runs.len(), 3);
    assert!(runs.iter().all(|(_, r)| r.is_ok()), "{runs:?}");
}

/// The local frames that are alive after 4 runs of the frozen function `make`.
/// Checks also that the frozen frames are freed.
fn alive(src: &str, ok: bool) -> usize {
    let module = test_module(src);
    let config = EvalConfig::default();
    let frozen = eval_module_binding_frozen(&module, "make", &config).unwrap();
    start_recording_frames();
    for _ in 0..4 {
        let out = invoke_frozen_callable(
            &module,
            &frozen,
            vec![FrozenVal::Nat(BigNat::from_u64(1))],
            &config,
            None,
        );
        assert_eq!(out.is_ok(), ok, "{out:?}");
    }
    if let FrozenVal::PartialFn { env: Some(env), .. } = &frozen {
        let weak = Arc::downgrade(env.arena.as_ref().unwrap());
        drop(frozen);
        assert!(weak.upgrade().is_none(), "the table is freed");
    }
    let frames = recorded_frames();
    assert!(!frames.is_empty());
    frames.iter().filter(|w| w.upgrade().is_some()).count()
}

const CYCLE: &str = "
fst2 :: ((Nat -> Nat), Nat) -> Nat -> Nat
fst2 (g, _) n = g n
snd2 :: ((Nat -> Nat), Nat) -> Nat
snd2 (_, n) = n
pub make :: Nat -> Nat
make = COND ? call : call
  where {
    k :: Nat
    k = 4
    add :: Nat -> Nat
    add n = n + k
    pair :: ((Nat -> Nat), Nat)
    pair = (add, 1)
    call :: Nat -> Nat
    call n = BODY
  }
";

#[test]
fn adr0166_i4_cycles_are_released() {
    for (what, cond, body, ok) in [
        ("evaluated before", "snd2 pair > 0", "fst2 pair n", true),
        ("evaluated after", "k > 0", "fst2 pair n", true),
        ("error", "snd2 pair > 0", "fst2 pair n + div 1 0", false),
        ("error after", "k > 0", "fst2 pair n + div 1 0", false),
    ] {
        let src = CYCLE.replace("COND", cond).replace("BODY", body);
        assert_eq!(alive(&src, ok), 0, "{what}");
    }
    assert_eq!(alive(LAZY_CYCLE, true), 0, "through a `lazy` value");
}

const LAZY_CYCLE: &str = "
snd2 :: ((Unit -> Nat), Nat) -> Nat
snd2 (_, n) = n
fst2 :: ((Unit -> Nat), Nat) -> Nat
fst2 (g, _) = g ()
mk :: ((Unit -> Nat), Nat) -> ((Unit -> Nat), Nat)
mk p = (\\() -> snd2 p, 4)
pub make :: Nat -> Nat
make = fst2 pair > 0 ? call : call
  where {
    pair :: ((Unit -> Nat), Nat)
    pair = mk (lazy pair)
    call :: Nat -> Nat
    call n = n + fst2 pair
  }
";

/// A value behind a container is not evaluated before the freeze, so a `lazy`
/// value there can lead back to itself.
#[test]
fn adr0166_i3_evaluated_lazy_value_in_a_map() {
    let module = test_module(
        "
import std::Map

data S = S Nat S

hd :: S -> Nat
hd (S n _) = n

nx :: S -> S
nx (S _ s) = s

pub make :: Nat -> Map Nat S
make = hd (nx ones) == 1 ? single : single
  where {
    ones :: S
    ones = S 1 (lazy ones)
    single :: Nat -> Map Nat S
    single k = Map.singleton k ones
  }

pub use :: Map Nat S -> Nat
use = thirdOfOne

thirdOfOne :: Map Nat S -> Nat
thirdOfOne m = case Map.lookup 1 m of {
  Just s -> hd (nx (nx s));
  Nothing -> 0
}
",
    );
    let config = EvalConfig::default();
    let call = |name: &str, arg| {
        let f = eval_module_binding_frozen(&module, name, &config).unwrap();
        let out = invoke_frozen_callable(&module, &f, vec![arg], &config, None);
        out.unwrap().0
    };
    let map = call("make", FrozenVal::Nat(BigNat::from_u64(1)));
    assert_eq!(show_frozen_val(&call("use", map)), "1");
}

/// A mutable cell that holds a function of the scope that holds the cell.
#[test]
fn adr0166_i3_i4_mutable_cells_to_their_own_scope() {
    let program = Program::from_module(&Module::default());
    let reference = Rc::new(RefCell::new(RuntimeVal::Unit));
    let array = Rc::new(RefCell::new(empty_mut_array()));
    let set_reference = |val| drop(reference.replace(val));
    let set_array = |val| {
        let elems = vec![val];
        array.replace(MutArrayData {
            elems,
            ..empty_mut_array()
        });
    };
    let cells: [(RuntimeVal, &dyn Fn(RuntimeVal)); 2] = [
        (RuntimeVal::MutRefVal(Rc::clone(&reference)), &set_reference),
        (RuntimeVal::MutArrayVal(Rc::clone(&array)), &set_array),
    ];
    let function = |val: &RuntimeVal| match val {
        RuntimeVal::PartialFn { fn_def, .. } => fn_def.captured_env.clone().unwrap(),
        other => panic!("{other:?}"),
    };
    for (cell, set) in cells {
        let env = Env::scope(
            BTreeMap::from([("r".to_owned(), cell)]),
            Some(Env::scope(BTreeMap::new(), None)),
        );
        let f = RuntimeVal::PartialFn {
            fn_def: Rc::new(FnDef {
                name: "f".to_owned(),
                arity: 1,
                lazy_params: Rc::from([false]),
                return_type: None,
                return_type_hint: None,
                is_caf: false,
                equations: Rc::from([]),
                raw_equations: Rc::from([]),
                captured_env: Some(env),
            }),
            defining: None,
            args: Fields::default(),
        };
        set(f.clone());
        let frozen = freeze_runtime_val(&f);
        set(RuntimeVal::Unit);

        let mut restored = Restored::default();
        let env = function(&thaw_frozen_val(&frozen, &program, &mut restored));
        let inner = match env.lookup("r") {
            Some(RuntimeVal::MutRefVal(cell)) => function(&cell.borrow()),
            Some(RuntimeVal::MutArrayVal(cell)) => function(&cell.borrow().elems[0]),
            _ => panic!("a mutable cell"),
        };
        assert!(Rc::ptr_eq(&inner.0, &env.0));
        let weak = Rc::downgrade(&env.0);
        drop((inner, env, restored));
        assert!(weak.upgrade().is_none());
    }
}
