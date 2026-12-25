//! Tail calls run in a constant number of frames (Emet ADR 0001 I3), and
//! the return type hints of the functions that they left go with them.

use super::*;

fn test_program(src: &str) -> Program {
    let mut diagnostics = DiagnosticBag::new();
    let module = parse_module("tail-call-hints.emet", src, &mut diagnostics)
        .unwrap_or_else(|| panic!("{:?}", diagnostics.resolve()));
    Program::from_module(&module)
}

/// The hints and the frames that a run of `main` holds when it stops at
/// the step limit.
fn held_at_limit(src: &str, step_limit: u64, bottom_frame: bool) -> (usize, usize) {
    let program = test_program(src);
    let config = EvalConfig {
        step_limit,
        ..EvalConfig::default()
    };
    let mut machine = Machine::new(&program, &config, None);
    let main = Rc::clone(&program.functions["main"]);
    let stopped = if bottom_frame {
        machine.run_function(main, vec![]).map(|_| ())
    } else {
        machine.run_function_raw(main, vec![]).map(|_| ())
    };
    let code = stopped.expect_err("a loop without an end").code();
    assert_eq!(code.as_str(), "E04100", "{src}");
    (machine.target_type_hints.len(), machine.kont.len())
}

#[test]
fn adr0001_i3_tail_calls_keep_a_constant_number_of_hints() {
    let loops = [
        (
            "itself",
            "
main :: Int
main = spin 1
spin :: Int -> Int
spin n = spin n
",
        ),
        (
            "each other",
            "
main :: Int
main = ping 1
ping :: Int -> Int
ping n = pong n
pong :: Int -> Int
pong n = ping n
",
        ),
        (
            "through a case",
            "
main :: Int
main = spin 1
spin :: Int -> Int
spin n = case n of { 0 -> 0; _ -> spin n }
",
        ),
        (
            "in an operand",
            "
main :: Int
main = 1 + spin 1
spin :: Int -> Int
spin n = spin n
",
        ),
        (
            "in a where binding",
            "
main :: Int
main = 1 + a
  where {
    a :: Int
    a = spin 1
  }
spin :: Int -> Int
spin n = spin n
",
        ),
        (
            "through a lambda",
            "
main :: Int
main = spin (\\n -> n) 1
spin :: (Int -> Int) -> Int -> Int
spin f n = (\\m -> spin f (f m)) n
",
        ),
        (
            "through a local function",
            "
main :: Int
main = spin (\\n -> n) 1
spin :: (Int -> Int) -> Int -> Int
spin f n = again f n
  where {
    again :: (Int -> Int) -> Int -> Int
    again g m = spin g (g m)
  }
",
        ),
    ];
    for (name, src) in loops {
        for bottom_frame in [true, false] {
            for step_limit in [1_000, 10_000] {
                let (hints, frames) = held_at_limit(src, step_limit, bottom_frame);
                // at most one for each frame that cuts the hints, and one
                // for the bottom of the run
                assert!(
                    hints <= frames + 1 && frames <= 8,
                    "{name}, {step_limit} steps: {hints} hints, {frames} frames"
                );
            }
        }
    }
}

/// `pure` takes its container from the last hint.
#[test]
fn adr0001_i3_the_hint_of_a_waiting_caller_outlives_a_loop_of_tail_calls() {
    let drain = "
drain :: Int -> List Int
drain n = case n of { 0 -> []; _ -> drain (n - 1) }
";
    let cases = [
        (
            "after a call",
            "
main :: Maybe Int
main = case drain 3 of { _ -> pure 7 }
",
        ),
        (
            "at the end of the loop",
            "
main :: List Int
main = 0 : seek 3
seek :: Int -> List Int
seek n = case n of { 0 -> pure 7; _ -> seek (n - 1) }
",
        ),
        (
            "after a where binding",
            "
main :: Maybe Int
main = case a of { _ -> pure 7 }
  where {
    a :: List Int
    a = drain 3
  }
",
        ),
    ];
    let seven = Value::Int(BigInt::from_i64(7));
    for (name, main) in cases {
        let result = compile_and_eval(
            "tail-call-hints.emet",
            &format!("{main}{drain}"),
            "main",
            vec![],
            &EvalConfig::default(),
        )
        .unwrap_or_else(|err| panic!("{name}: {err:?}"));
        match &result.value {
            Value::Data {
                ctor_name, fields, ..
            } => {
                assert_eq!(ctor_name, "Just", "{name}");
                assert_eq!(fields.as_slice(), std::slice::from_ref(&seven), "{name}");
            }
            Value::List(items) => assert_eq!(items.last(), Some(&seven), "{name}"),
            other => panic!("{name}: {other:?}"),
        }
    }
}
