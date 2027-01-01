//! A step that does the work of several steps counts each of them, so that a run stops at the
//! same step limit, with the same value or the same diagnostic, as a run of single steps
//! (Emet ADR 0183).

use super::*;

/// The value and the statistics of a run of `main`, or its whole diagnostic, and the steps that
/// it counted.
fn outcome(program: &Program, step_limit: u64, merges_steps: bool) -> (String, u64) {
    let config = EvalConfig {
        step_limit,
        ..EvalConfig::default()
    };
    let mut machine = Machine::new(program, &config, None);
    machine.merges_steps = merges_steps;
    let main = Rc::clone(&program.functions["main"]);
    let given = format!("{:?}", machine.run_function(main, vec![]));
    (given, machine.order.meter.steps())
}

fn steps_agree(src: &str) {
    let mut diagnostics = DiagnosticBag::new();
    let module = parse_module("merged-steps.emet", src, &mut diagnostics)
        .unwrap_or_else(|| panic!("{:?}", diagnostics.resolve()));
    let program = Program::from_module(&module);
    let (given, steps) = outcome(&program, 100_000, false);
    assert!((1..2_000).contains(&steps), "{steps} steps, {given}: {src}");
    for limit in 0..=steps {
        assert_eq!(
            outcome(&program, limit, true),
            outcome(&program, limit, false),
            "limit {limit}: {src}"
        );
    }
}

#[test]
fn adr0183_i2_i3_merged_steps_stop_at_every_limit_as_single_steps() {
    for src in [
        // Operators, calls, and conditions.
        "
main :: Int
main = go 6 1
go :: Int -> Int -> Int
go n acc = n <= 1 ? acc : go (n - 1) (acc * n + (n - 2) * (n + 3))
",
        // Lazy bindings that are used twice, once, and never.
        "
main :: Int
main = area 3
area :: Int -> Int
area n =
  n + twice + twice * once
  where {
    base = 4
    twice = base * 2
    once = base + 1
    never = div 1 0
  }
",
        // Constructors, matches with guards, and fields.
        "
data Shape = Dot | Box Int Int
data Point = Point { px :: Int, py :: Int }
main :: List Int
main = [size Dot, size (Box 2 3), size (Box (1 + 1) (2 * 3)), (Point { px = 4, py = 5 }).py]
size :: Shape -> Int
size Dot = 0
size (Box a b)
  | a == b = a
  | a * b > 8 = case a of { 1 -> b; _ -> a * b + 1 }
  | otherwise = a - b
",
        // Tuples, logic, and functions that are values.
        "
main :: (Bool, Int, List Int)
main = (1 < 2 && not (3 == 4) || div 1 0 == 1, apply (add 2) 5, [1 + 2, add 3 4, 7])
apply :: (Int -> Int) -> Int -> Int
apply f x = f x
add :: Int -> Int -> Int
add a b = a + b
",
        // An error on the right of a nested operator.
        "
main :: Nat
main = 1 + (2 * (3 + bad 0))
bad :: Nat -> Nat
bad n = 1 + div 7 n
",
        // More operators inside one another than one step merges.
        "
main :: Int
main = deep 1
deep :: Int -> Int
deep x = x+(x+(x+(x+(x+(x+(x+(x+(x+(x+(x+(x+(x+(x+(x+(x+(x+(x+(x+(x+(x+(x+x)))))))))))))))))))))
",
    ] {
        steps_agree(src);
    }
}

#[test]
fn adr0188_i3_bindings_in_fields_and_arguments_count_the_same_steps() {
    for src in [
        "
data Box = Box Int Int
data Rec = Rec { f :: Int, g :: Int }
main :: (List Int, (Int, Int), Box, Rec, Int)
main = ([n, n], (n, m), Box m n, Rec { f = n, g = m }, k n m)
  where {
    n = 1 + 2
    m = n * 2
  }
k :: Int -> Int -> Int
k a b = a
",
        // A binding that is not read after it is stored fails.
        "
main :: Int
main = hd [7, n]
  where { n = div 1 0 }
hd :: List Int -> Int
hd [] = 0
hd (x : r) = x
",
        // An explicit `lazy` is not evaluated.
        "
main :: Int
main = k 7 (lazy n)
  where { n = div 1 0 }
k :: Int -> Int -> Int
k a b = a
",
    ] {
        steps_agree(src);
    }
}
