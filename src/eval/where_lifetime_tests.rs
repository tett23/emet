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
        assert_eq!(runtime_to_value(&result), Value::Nat(BigNat::from_u64(8)));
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
    assert_eq!(runtime_to_value(&value), int(11));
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

#[test]
fn adr0049_i4_observations() {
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

    let ThunkStart::Eval(first) = thunk.start() else {
        panic!("expected the evaluation to start");
    };
    assert_eq!(busy_owner(cell), Some((me, true)));
    assert!(matches!(thunk.start(), ThunkStart::Cycle));

    drop(first);
    assert_eq!(busy_owner(cell), Some((me, false)));
    let ThunkStart::Eval(second) = thunk.start() else {
        panic!("expected a released cell to start again");
    };
    assert_eq!(busy_owner(cell), Some((me, true)));

    second.update.complete(RuntimeVal::Nat(BigNat::from_u64(8)));
    drop(second);
    assert!(matches!(
        thunk.start(),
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
        61,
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
    let FrozenVal::PartialFn {
        captured_layers, ..
    } = &frozen
    else {
        panic!("expected frozen function");
    };
    assert_eq!(captured_layers.len(), 1);
    let layer = &captured_layers[0];
    assert!(matches!(&layer["add"], FrozenVal::SelfWhereRef(name) if name == "add"));
    assert!(matches!(layer["force"], FrozenVal::Bool(true)));
    assert!(matches!(&layer["value"], FrozenVal::Nat(n) if *n == BigNat::from_u64(8)));
    assert!(matches!(layer["unused"], FrozenVal::Unit));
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
        assert_stats(&restored_stats, 12, 0, 0, &["call:add"]);
    }
}
