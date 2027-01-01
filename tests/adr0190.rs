//! Emet ADR 0190: a request for a suspended binding is a cycle only while what is left of the
//! run can still resume it.

use std::path::PathBuf;
use std::process::Command;

use emet::eval::{EvalConfig, Value, compile_and_eval};
use emet::numeric::BigInt;

fn eval_main(src: &str) -> Result<Value, String> {
    compile_and_eval("adr0190.emet", src, "main", vec![], &EvalConfig::default())
        .map(|res| res.value)
        .map_err(|bag| {
            bag.resolve()
                .iter()
                .map(|diag| format!("{} {diag:?}", diag.code().as_str()))
                .collect::<Vec<_>>()
                .join(",")
        })
}

const PRELUDE: &str = "
effect Src { get :: Int -> Int }
effect Pick { pick :: Int -> Int }
effect Ask { ask :: Int -> Int }
sel :: Int -> Int
sel a = a
add :: Int -> Int -> Int
add a b = a + b
second :: ((Int -> <Src, Pick> Int), Int) -> <Src, Pick> Int
second (_, b) = b
call :: (Int -> <Src, Pick> Int) -> Int -> <Src, Pick> Int
call f a = f a
late :: Int -> Int -> Int
late (lazy a) b = b > 100 ? a : b
";

/// A program whose clause for the suspended `n` is `clause`, run by `main`.
fn clause_program(g: &str, main: &str, clause: &str, pick: &str) -> String {
    format!(
        "
{g} :: Int -> <Src, Pick> Int
{g} x = handle (n + 1) with {{ Src.get a -> {clause} }}
  where {{
    n = perform Src.get 1
    drops :: (Int -> <Src, Pick> Int) -> <Src, Pick> Int
    drops k = n + 0
    keeps :: (Int -> <Src, Pick> Int) -> <Src, Pick> Int
    keeps k = n + k 2
  }}
pub {main} :: Int
{main} = handle (handle {g} 1 with {{ Pick.pick a -> {pick} }}) with {{ Src.get a -> resume 55 }}
"
    )
}

fn with_clause(clause: &str, pick: &str) -> Result<Value, String> {
    eval_main(&format!(
        "{PRELUDE}{}",
        clause_program("g", "main", clause, pick)
    ))
}

fn is_cycle(value: &Result<Value, String>) -> bool {
    value.as_ref().is_err_and(|err| err.starts_with("E04102"))
}

fn assert_values(cases: &[(&str, i64)], pick: &str) {
    for (clause, expected) in cases {
        let value = with_clause(clause, pick);
        assert_eq!(
            value,
            Ok(Value::Int(BigInt::from_i64(*expected))),
            "{clause}"
        );
    }
}

fn assert_cycles(clauses: &[&str], pick: &str) {
    for clause in clauses {
        let value = with_clause(clause, pick);
        assert!(is_cycle(&value), "{clause}: {value:?}");
    }
}

#[test]
fn adr0190_i1_a_request_on_a_path_without_resume_starts_again() {
    assert_values(
        &[
            ("x > 0 ? n : resume 2", 55),
            ("sel (x > 0 ? n : resume 2)", 55),
            ("x > 0 ? n + 0 : resume 2", 55),
            ("x > 0 ? 0 + n : resume 2", 55),
            ("x > 0 ? (n > 0 ? 55 : 0) : resume 2", 55),
            ("add (x > 0 ? n : resume 2) 1", 56),
            ("add 1 (x > 0 ? n : resume 2)", 56),
            ("(x > 0 ? n : resume 2) + 1", 56),
            ("sum [(x > 0 ? n : resume 2), 1]", 56),
            ("x > 0 ? (case n of { m -> m + n }) : resume 2", 110),
            (
                "x > 0 ? n + (handle (perform Ask.ask 0) with { Ask.ask _ -> 1 + resume 1 }) : resume 2",
                57,
            ),
        ],
        "0",
    );
}

#[test]
fn adr0190_i2_a_request_before_a_resume_is_a_cycle() {
    assert_cycles(
        &[
            "n + (x > 0 ? 1 : resume 2)",
            "n + resume 2",
            "sum [n, resume 2]",
            "resume n",
            "1 + resume n",
            "(n > 0 ? 1 : 2) + resume 2",
        ],
        "0",
    );
}

#[test]
fn adr0190_i1_i2_captured_resume_counts_while_it_can_be_used() {
    assert_values(
        &[
            ("x > 0 ? call (\\y -> y + 0) n : resume 2", 55),
            ("x > 0 ? sum (map (\\i -> i + n) [1, 2]) : resume 2", 113),
            ("drops (\\y -> resume y)", 55),
            ("drops resume", 55),
        ],
        "0",
    );
    assert_cycles(
        &[
            "call (\\y -> resume y) n",
            "second ((\\y -> resume y), n)",
            "late (resume 3) n",
            "sum (map (\\i -> i > 1 ? resume i : n + 0) [1, 2])",
            "x > 0 ? call (\\y -> n + y) 1 + resume 2 : 0",
            "keeps resume",
            "keeps (\\y -> resume y)",
        ],
        "0",
    );
}

#[test]
fn adr0190_i1_i2_i4_an_outer_clause_resumes_twice() {
    // The second resumption still uses the result of the first one.
    assert_values(
        &[
            (
                "x > 0 ? perform Pick.pick 0 + n : resume 2",
                1 + 55 + 2 + 55,
            ),
            ("perform Pick.pick 0 > 1 ? n : resume 2", 3 + 2),
        ],
        "resume 1 + resume 2",
    );
    // The second resumption can still resume `n`.
    assert_cycles(
        &["perform Pick.pick 0 > 1 ? n : resume 2"],
        "resume 2 + resume 1",
    );
}

#[test]
fn adr0190_i3_a_cycle_through_another_machine_is_found() {
    // `elem` runs the written `eq` in a machine of its own.
    let src = "
data T = T Int
instance Eq T where {
  eq (T a) (T b) = a + c == b
  neq a b = not (eq a b)
}
c :: Int
c = elem (T 1) [T 1] ? 1 : 2
pub main :: Int
main = c
";
    let value = eval_main(src);
    assert!(is_cycle(&value), "{value:?}");
}

#[test]
fn adr0190_i5_the_search_counts_as_steps() {
    // Each of the `n` requests looks through all the frames around it.
    let steps = |depth: u32| {
        let src = format!(
            "{PRELUDE}
g :: Int -> <Src> Int
g x = handle (n + 1) with {{ Src.get a -> x > 0 ? n + 0 : resume 2 }}
  where {{ n = perform Src.get 1 }}
deep :: Int -> Int
deep i = i == 0 ? 0 : (handle g 1 with {{ Src.get a -> resume 55 }}) + deep (i - 1)
pub main :: Int
main = deep {depth}
"
        );
        compile_and_eval("adr0190.emet", &src, "main", vec![], &EvalConfig::default())
            .unwrap()
            .stats
            .steps
    };
    assert!(steps(200) > 3 * steps(100));
}

/// Row names, expected results (`None` is `E04102`) and programs of mimoid ADR 0472. The
/// declarations of the effects and `sel` are left out.
const MIMOID_0472_CLAUSES: &[(&str, Option<i64>, &str, &str, &str)] = &[
    // (name, result, body of `g x`, call, clauses), where `g` has `n = perform Src.get 1`.
    (
        "f",
        Some(7),
        "x > 5 ? n : (x > 0 ? 7 : n * 2)",
        "g 1",
        "Src.get _ -> 3",
    ),
    (
        "g",
        Some(8),
        "1 + (x > 0 ? 7 : n) + (x > 0 ? 0 : n)",
        "g 1",
        "Src.get _ -> 3",
    ),
    (
        "gcount",
        Some(1101),
        "1 + (x > 0 ? 7 : n) + (x > 0 ? 0 : n)",
        "g 0",
        "Src.get _ -> 1000 + resume 50",
    ),
    (
        "h",
        Some(52),
        "handle (n + 1) with { Src.get a -> resume 50 }",
        "1 + g 1",
        "Src.get a -> resume 5",
    ),
    (
        "hgen",
        Some(1052),
        "handle (n + 1) with { Src.get a -> 1000 + resume 50 }",
        "1 + g 1",
        "Src.get a -> 100 + resume 5",
    ),
    (
        "order",
        Some(7),
        "perform Pick.pick 0 + (x > 0 ? n : 0) + (x > 1 ? n : 0)",
        "g 1",
        "Src.get _ -> 3\n  Pick.pick _ -> 7",
    ),
    (
        "clauseafter",
        Some(57),
        "handle (n + 1) with { Src.get a -> n + 2 }",
        "g 1",
        "Src.get a -> resume 55",
    ),
    (
        "condcont",
        Some(55),
        "handle (n + 1) with { Src.get a -> x > 0 ? n : 1 + resume 2 }",
        "g 1",
        "Src.get a -> resume 55",
    ),
    (
        "cc2",
        Some(55),
        "handle (n + 1) with { Src.get a -> sel (x > 0 ? n : resume 2) }",
        "g 1",
        "Src.get a -> resume 55",
    ),
    (
        "cc3",
        None,
        "handle (n + 1) with { Src.get a -> n + (x > 0 ? 1 : resume 2) }",
        "g 1",
        "Src.get a -> resume 55",
    ),
    (
        "trclause",
        None,
        "handle (n + 1) with { Src.get a -> resume n }",
        "g 1",
        "Src.get a -> resume 55",
    ),
];

const MIMOID_0472_PROGRAMS: &[(&str, Option<i64>, &str)] = &[
    (
        "fn",
        Some(1150),
        r#"
g :: Int -> <Src> Int
g x = sel 1 + sel 2 + sel 3
  where {
    n = perform Src.get 1
    sel :: Int -> <Src> Int
    sel j = j > 1 ? n : 50
  }
pub main :: Int
main = handle g 0 with { Src.get _ -> 1000 + resume 50 }
"#,
    ),
    (
        "fnunused",
        Some(150),
        r#"
g :: Int -> <Src> Int
g x = sel 0 + sel 1 + sel 0
  where {
    n = perform Src.get 1
    sel :: Int -> <Src> Int
    sel j = j > 1 ? n : 50
  }
pub main :: Int
main = handle g 0 with { Src.get _ -> 1000 + resume 50 }
"#,
    ),
    (
        "recmix",
        Some(1153),
        r#"
g :: Int -> <Src> Int
g x = (x > 0 ? c : 0) + n + p + k 1 + n
  where {
    c = f0 0 > 3 ? c : 2
    p = div 2 2
    k = \j -> n + j
    n = perform Src.get 1
    f0 :: Int -> Int
    f0 z = z
  }
pub main :: Int
main = handle g 0 with { Src.get _ -> 1001 + resume 50 }
"#,
    ),
    (
        "lazyfield",
        Some(1151),
        r#"
hd :: List Int -> <Src> Int
hd (a : _) = a
hd _ = 0
snd2 :: List Int -> <Src> Int
snd2 (_ : b : _) = b
snd2 _ = 0
g :: Int -> <Src> Int
g x = hd xs + snd2 xs + snd2 xs
  where {
    n = perform Src.get 1
    xs = [51, lazy n]
  }
pub main :: Int
main = handle g 0 with { Src.get _ -> 1000 + resume 50 }
"#,
    ),
    (
        "suspended",
        None,
        r#"
pub main :: Int
main = handle x with {
    return v -> v
    Src.get _ -> (handle x with {
        return v -> v
        Src.get _ -> resume 3
      }) + resume 0
  }
  where {
    x :: <Src> Int
    x = perform Src.get 1
  }
"#,
    ),
    (
        "dropgen",
        Some(1),
        r#"
pub main :: Int
main = (handle x with {
    return v -> v
    abort _ -> False ? resume 5 : 0
  }) + (handle x with {
    return v -> v
    abort _ -> False ? resume 7 : 1
  })
  where {
    x :: <Abort> Int
    x = perform abort "zero"
  }
"#,
    ),
    (
        "tworel",
        Some(13),
        r#"
g :: Int -> <Abort> Int
g x = (handle n with { Src.get a -> resume a
    Pick.pick _ -> 3 }) + (handle n with { Src.get a -> resume a
    Pick.pick b -> resume (b + 8) })
  where { n = perform Src.get 1 + perform Pick.pick 1 }
pub main :: Int
main = handle g 1 with { abort _ -> 0 }
"#,
    ),
    (
        "lazyexpr",
        Some(1),
        r#"
pub main :: Int
main = (handle x with {
    return v -> v
    abort _ -> 0
  }) + (handle x with {
    return v -> v
    abort _ -> 1
  })
  where {
    x = lazy (perform abort "zero")
  }
"#,
    ),
    (
        "afterresume",
        Some(8),
        r#"
pub main :: Int
main = handle x with {
    return v -> v
    Src.get _ -> resume 4 + (handle x with {
        return v -> v
        Src.get _ -> resume 3
      })
  }
  where {
    x :: <Src> Int
    x = perform Src.get 1
  }
"#,
    ),
    (
        "argorder",
        Some(1055),
        r#"
pub main :: Int
main = handle (handle x with { Src.get _ -> 1000 + resume 3 } + perform Src.get 1 + x) with { Src.get _ -> resume 49 }
  where {
    x :: <Src> Int
    x = perform Src.get 1
  }
"#,
    ),
    (
        "cycle2",
        None,
        r#"
pub main :: Int
main = handle x with { Src.get _ -> 1 + resume 1 }
  where {
    x :: <Src> Int
    x = perform Src.get 1 + g 0
    g :: Int -> <Src> Int
    g n = x + n
  }
"#,
    ),
    (
        "multi",
        Some(35),
        r#"
pub main :: Int
main = (handle x with {
    return v -> v
    Src.get _ -> resume 1 + resume 2
  }) + (handle x with {
    return v -> v
    Src.get _ -> resume 100
  })
  where {
    x :: <Src> Int
    x = 10 + perform Src.get 1
  }
"#,
    ),
    (
        "multishare",
        Some(1103),
        r#"
g :: Int -> <Src, Pick> Int
g x = perform Pick.pick 0 + n
  where { n = perform Src.get 1 }
pub main :: Int
main = handle g 1 with {
  Src.get _ -> 1000 + resume 50
  Pick.pick _ -> resume 1 + resume 2
}
"#,
    ),
    (
        "outerresume",
        Some(2202),
        r#"
g :: Int -> <Src, Pick> Int
g x = n + n
  where { n = perform Src.get 1 + perform Pick.pick 1 }
pub main :: Int
main = handle (handle g 1 with { Src.get a -> 1000 + resume 5 }) with { Pick.pick a -> resume 1 + resume 90 }
"#,
    ),
];

/// Every row of the tables of mimoid ADR 0472, so that the evaluator and compiled code agree.
#[test]
fn adr0190_i1_i2_the_programs_of_mimoid_adr0472_agree() {
    const DECLARATIONS: &str = "
effect Src { get :: Int -> Int }
effect Pick { pick :: Int -> Int }
effect Abort { abort :: String -> a }
sel :: Int -> Int
sel a = a
";
    let clauses = MIMOID_0472_CLAUSES
        .iter()
        .map(|(name, expected, body, call, clauses)| {
            let row = if *name == "order" {
                "<Src, Pick>"
            } else {
                "<Src>"
            };
            let src = format!(
                "{DECLARATIONS}
g :: Int -> {row} Int
g x = {body}
  where {{ n = perform Src.get 1 }}
pub main :: Int
main = handle ({call}) with {{
  {clauses}
}}
"
            );
            (*name, *expected, src)
        });
    let programs = MIMOID_0472_PROGRAMS
        .iter()
        .map(|(name, expected, src)| (*name, *expected, format!("{DECLARATIONS}{src}")));
    for (name, expected, src) in clauses.chain(programs) {
        let value = eval_main(&src);
        match expected {
            Some(expected) => {
                assert_eq!(value, Ok(Value::Int(BigInt::from_i64(expected))), "{name}");
            }
            None => assert!(is_cycle(&value), "{name}: {value:?}"),
        }
    }
}

#[test]
fn adr0190_a1_emet_test_agrees() {
    let cases = [
        ("value", "x > 0 ? n + 0 : resume 2", "0", "55"),
        ("lambda", "drops (\\y -> resume y)", "0", "55"),
        (
            "twice",
            "x > 0 ? perform Pick.pick 0 + n : resume 2",
            "resume 1 + resume 2",
            "113",
        ),
        ("cycle", "n + (x > 0 ? 1 : resume 2)", "0", "57"),
    ];
    let (programs, tests): (String, Vec<_>) = cases
        .iter()
        .map(|(name, clause, pick, expected)| {
            let program =
                clause_program(&format!("g_{name}"), &format!("main_{name}"), clause, pick);
            let test = format!("it \"{name}\" (\\_ -> shouldBe main_{name} {expected})");
            (program, test)
        })
        .unzip();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("adr0190");
    std::fs::create_dir_all(&dir).expect("create the directory");
    let input = dir.join("adr0190_test.emet");
    let src = format!(
        "import std::Test::Spec\n{PRELUDE}{programs}
aT :: TestTree
aT = describe \"adr0190\" [ {} ]
",
        tests.join(",\n  ")
    );
    std::fs::write(&input, src).expect("write the source");
    let out = Command::new(env!("CARGO_BIN_EXE_emet"))
        .arg("test")
        .arg(&input)
        .arg("--no-history")
        .output()
        .expect("run emet test");
    let text = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
    assert!(text.contains("3 passed, 1 failed"), "{text}");
    assert!(text.contains("[FAIL] adr0190/cycle"), "{text}");
    assert!(text.contains("cyclic evaluation detected: `n`"), "{text}");
}
