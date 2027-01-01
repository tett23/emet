//! Emet ADR 0081: a memo cell whose writer frame a handler dropped is
//! evaluated again instead of reporting a spurious cycle (`E04102`).

use emet::eval::{EvalConfig, Value, compile_and_eval};
use emet::numeric::BigInt;

fn eval_main(src: &str) -> Result<Value, String> {
    compile_and_eval("adr0081.emet", src, "main", vec![], &EvalConfig::default())
        .map(|res| res.value)
        .map_err(|bag| {
            bag.resolve()
                .iter()
                .map(|diag| diag.code().as_str().to_owned())
                .collect::<Vec<_>>()
                .join(",")
        })
}

fn int(n: i64) -> Value {
    Value::Int(BigInt::from_i64(n))
}

const ABORT: &str = "
effect Abort {
  abort :: String -> a
}
";

const ASK: &str = "
effect Ask {
  ask :: Unit -> Int
}
";

#[test]
fn adr0081_a1_abort_then_force_again() {
    let src = format!(
        "{ABORT}
pub main :: Int
main = (handle x with {{
    return v -> v
    abort _ -> 0
  }}) + (handle x with {{
    return v -> v
    abort _ -> 1
  }})
  where {{
    x :: <Abort> Int
    x = perform abort \"zero\"
  }}
"
    );
    assert_eq!(eval_main(&src), Ok(int(1)));
}

#[test]
fn adr0081_i1_i3_dropped_general_cont() {
    let src = format!(
        "{ABORT}
pub main :: Int
main = (handle x with {{
    return v -> v
    abort _ -> False ? resume 5 : 0
  }}) + (handle x with {{
    return v -> v
    abort _ -> False ? resume 7 : 1
  }})
  where {{
    x :: <Abort> Int
    x = perform abort \"zero\"
  }}
"
    );
    assert_eq!(eval_main(&src), Ok(int(1)));
}

#[test]
fn adr0081_i1_i2_suspended_cont() {
    let src = format!(
        "{ASK}
pub main :: Int
main = handle x with {{
    return v -> v
    ask _ -> (handle x with {{
        return v -> v
        ask _ -> resume 3
      }}) + resume 0
  }}
  where {{
    x :: <Ask> Int
    x = perform ask ()
  }}
"
    );
    assert_eq!(eval_main(&src), Err("E04102".to_owned()));
}

#[test]
fn adr0081_i4_multi_shot_resume() {
    let src = format!(
        "{ASK}
pub main :: Int
main = (handle x with {{
    return v -> v
    ask _ -> resume 1 + resume 2
  }}) + (handle x with {{
    return v -> v
    ask _ -> resume 100
  }})
  where {{
    x :: <Ask> Int
    x = 10 + perform ask ()
  }}
"
    );
    // The two resumptions write 11 and then 12; the second handler reads the
    // memoized 12 without performing `ask` again.
    assert_eq!(eval_main(&src), Ok(int(11 + 12 + 12)));
}

#[test]
fn adr0081_i2_true_cycle() {
    // `x = y; y = x` is `E02126` before the run (Emet ADR 0135); the cycle
    // through the body of `g` is found at run time.
    let src = "
pub main :: Int
main = x
  where {
    x :: Int
    y :: Int
    x = g 0
    g n = y + n
    y = x
  }
";
    assert_eq!(eval_main(src), Err("E04102".to_owned()));
}

#[test]
fn adr0081_i1_i3_lazy_expr() {
    let src = format!(
        "{ABORT}
pub main :: Int
main = (handle y with {{
    return v -> v
    abort _ -> 0
  }}) + (handle y with {{
    return v -> v
    abort _ -> 1
  }})
  where {{
    y = lazy (perform abort \"zero\")
  }}
"
    );
    assert_eq!(eval_main(&src), Ok(int(1)));
}

/// A clause can request the suspended binding in the last operand of a call, a tuple, a list
/// or a record, because nothing can use `resume` after it.
#[test]
fn adr0081_i1_i3_clause_requests_in_the_last_operand() {
    for operand in [
        "sel (x > 0 ? n : resume 2)",
        "second (1, x > 0 ? n : resume 2)",
        "total [0, x > 0 ? n : resume 2]",
        "(Box { v = x > 0 ? n : resume 2 }).v",
        "{ w = 0, v = x > 0 ? n : resume 2 }.v",
    ] {
        let src = format!(
            "
effect Src {{
  get :: Int -> Int
}}
data Box = Box {{ v :: Int }}
sel :: Int -> Int
sel a = a
second :: (Int, Int) -> Int
second (_, b) = b
total :: List Int -> Int
total [] = 0
total (x : xs) = x + total xs
g :: Int -> <Src> Int
g x = handle (n + 1) with {{ Src.get a -> {operand} }}
  where {{ n = perform Src.get 1 }}
pub main :: Int
main = handle g 1 with {{ Src.get a -> resume 55 }}
"
        );
        assert_eq!(eval_main(&src), Ok(int(55)), "{operand}");
    }
}
