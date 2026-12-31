//! Emet ADR 0185: `List.length` and `String.length` return a `Nat`, and `String.toInt`,
//! `String.all`, and `String.any` run on the evaluator, the mSSA VM, native, and wasm.

#[path = "adr0157/common.rs"]
#[allow(dead_code)]
mod common;

use common::{Target, build_and_run, comparing_program, evaluate, integer, native};
use emet::compiler::{BuildConfig, compile_and_run_compiled};
use emet::eval::{EvalConfig, Value, compile_and_eval};

/// What `read` gives for a string that is no number.
const NOTHING: i64 = 1_000_000;

const DEFINITIONS: &str = "
read :: String -> Int
read s = case String.toInt s of { Just n -> n; Nothing -> 1000000 }

size :: String -> Nat
size s = String.length s
";

const EFFECTS: &str = "
seen :: Char -> <Log> Bool
seen c = noted (Char.ord c) (c == 'a')

told :: (Unit -> <Log> Bool) -> Int
told run = notes (\\_ -> run () ? noted 7 1 : noted 8 1)
";

/// Agrees with `String.toNat`. The compiled backends reject `toNat`.
const FOLLOWS: &str = "
follows :: String -> Int
follows s = case String.toNat s of {
  Just n -> fromBool (read s == n && read (\"-\" ++ s) == 0 - n)
  Nothing -> fromBool (
    (String.startsWith \"-\" s || read s == 1000000) && read (\"-\" ++ s) == 1000000
  )
}
";

/// `rows` of the type `Int`, and a `main` that is the number of the first wrong one, or 0.
fn source_with(definitions: &str, rows: &[(String, String)]) -> String {
    let compared = comparing_program(
        "Int",
        rows.iter().map(|(e, want)| (e.as_str(), want.as_str())),
    );
    let rows = &compared[compared.find("row1 :: ").expect("a row")..];
    common::program(&format!("{definitions}\n{rows}"))
}

fn source(rows: &[(String, String)]) -> String {
    source_with(&format!("{DEFINITIONS}{EFFECTS}"), rows)
}

fn vm(source: &str) -> Result<i64, String> {
    compile_and_run_compiled(
        "main.emet",
        source,
        "main",
        vec![],
        &EvalConfig::default(),
        &BuildConfig::default(),
    )
    .map_err(|bag| format!("{:?}", bag.resolve()))
    .and_then(|r| integer(&r.value))
}

fn wrong_row(backend: &str, rows: &[(String, String)], got: Result<i64, String>) -> Option<String> {
    match got {
        Ok(0) => None,
        Ok(n) => {
            let (expression, want) = &rows[usize::try_from(n).expect("a row") - 1];
            Some(format!("{backend}: not {want}: {expression}"))
        }
        Err(e) => Some(format!("{backend}: {e}")),
    }
}

#[track_caller]
fn assert_evaluates(rows: &[(String, String)]) {
    let wrong = wrong_row("evaluator", rows, evaluate(&source(rows)));
    assert!(wrong.is_none(), "{}", wrong.unwrap_or_default());
}

/// Every backend gives the values of `rows` and `effects`. `--no-opt` is for the handler, as
/// in `check_callback_order` of ADR 0157. The VM has no handlers, so it runs `rows` alone.
#[track_caller]
fn assert_every_backend(rows: &[(String, String)], effects: &[(String, String)]) {
    let on_vm = vm(&source_with(DEFINITIONS, rows));
    let rows = &[rows, effects].concat();
    let source = source(rows);
    let mut runs = vec![("evaluator", evaluate(&source)), ("mSSA VM", on_vm)];
    match native() {
        Some(target) => runs.push(("native", build_and_run(target, &source, &["--no-opt"]))),
        None if cfg!(target_os = "linux") => panic!("CI must run a native target"),
        None => {}
    }
    runs.push(("wasm", build_and_run(Target::Wasm, &source, &["--no-opt"])));
    let wrong: Vec<String> = runs
        .into_iter()
        .filter_map(|(backend, got)| wrong_row(backend, rows, got))
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

fn row(expression: impl Into<String>, want: impl ToString) -> (String, String) {
    (expression.into(), want.to_string())
}

/// Every string of at most `longest` characters of `alphabet`.
fn strings(alphabet: &[char], longest: usize) -> Vec<String> {
    let mut all = vec![String::new()];
    let mut last = all.clone();
    for _ in 0..longest {
        last = last
            .iter()
            .flat_map(|s| alphabet.iter().map(move |c| format!("{s}{c}")))
            .collect();
        all.extend(last.iter().cloned());
    }
    all
}

/// The value of `String.toInt s`, or `NOTHING`, by the rule of the ADR.
fn to_int(s: &str) -> i64 {
    let (sign, digits) = s.strip_prefix('-').map_or((1, s), |rest| (-1, rest));
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        NOTHING
    } else {
        sign * digits.parse::<i64>().expect("a short number")
    }
}

/// The value of `main` of `source` on the evaluator.
fn value(source: &str) -> Value {
    compile_and_eval("main.emet", source, "main", vec![], &EvalConfig::default())
        .unwrap_or_else(|bag| panic!("{:?}\n{source}", bag.resolve()))
        .value
}

/// The rows of the table of boundaries about `length`.
fn length_rows() -> Vec<(String, String)> {
    let many = "漢".repeat(1000);
    vec![
        row("List.length (List.select small [])", 0),
        row("List.length [7]", 1),
        row(
            "List.length (List.iterateN 1000 (\\n -> n) (whole 0))",
            1000,
        ),
        row("length [7, 8]", 2),
        row("String.length \"\"", 0),
        row("String.length \"a\"", 1),
        row(format!("String.length \"{many}\""), 1000),
        row("size \"漢字\"", 2),
        row("List.length [1] - 5", -4),
        row("String.length \"a\" - 5", -4),
    ]
}

/// The rows of the table of boundaries about `toInt`.
fn to_int_rows() -> Vec<(String, String)> {
    let rows = [
        ("12", 12),
        ("-12", -12),
        ("007", 7),
        ("-0", 0),
        ("", NOTHING),
        ("-", NOTHING),
        ("--1", NOTHING),
        ("+1", NOTHING),
        (" 1", NOTHING),
        ("1.5", NOTHING),
        ("１", NOTHING),
    ];
    rows.iter()
        .map(|(s, want)| row(format!("read \"{s}\""), want))
        .chain([
            row("read \"-1180591620717411303424\" + 2 ** 70", 0),
            row("read \"1180591620717411303424\" - 2 ** 70", 0),
        ])
        .collect()
}

/// The rows about `all` and `any` whose function has no effect.
fn predicate_rows() -> Vec<(String, String)> {
    vec![
        row("fromBool (String.all Char.isDigit \"\")", 1),
        row("fromBool (String.any Char.isDigit \"\")", 0),
        row("fromBool (String.all Char.isDigit \"12\")", 1),
        row("fromBool (String.all Char.isDigit \"1a\")", 0),
        row("fromBool (String.any Char.isDigit \"a1\")", 1),
        row("fromBool (String.any Char.isDigit \"ab\")", 0),
    ]
}

/// The rows of the table of boundaries about the effects of `all` and `any`. 97 is `a` and 98 is `b`; the
/// first call is the lowest digit in base 500, and 7 or 8 after the calls is the result.
fn callback_rows() -> Vec<(String, String)> {
    vec![
        row(
            "told (\\_ -> String.all seen \"aba\")",
            97 + 500 * (98 + 500 * 8),
        ),
        row(
            "told (\\_ -> String.any seen \"bab\")",
            98 + 500 * (97 + 500 * 7),
        ),
    ]
}

#[test]
fn adr0185_i1_length_is_a_nat_with_the_same_value() {
    assert_evaluates(&length_rows());
    for (expression, want) in [
        ("List.length []", 0_u32),
        ("List.length [7]", 1),
        ("List.length (List.replicate 1000 'a')", 1000),
        ("length [7, 8]", 2),
        ("String.length \"\"", 0),
        ("String.length \"漢字\"", 2),
    ] {
        let source =
            format!("import std::List\nimport std::String\nmain :: Nat\nmain = {expression}\n");
        match value(&source) {
            Value::Nat(n) => assert_eq!(n.to_string(), want.to_string(), "{expression}"),
            other => panic!("{expression}: {other:?} is no Nat"),
        }
    }
    let difference = "import std::List\nmain :: Int\nmain = List.length [1] - 5\n";
    assert_eq!(integer(&value(difference)), Ok(-4));
}

#[test]
fn adr0185_i2_i3_to_int_follows_to_nat() {
    let all = strings(&['0', '7', '-', ' '], 4);
    let values: Vec<_> = all
        .iter()
        .map(|s| row(format!("read \"{s}\""), to_int(s)))
        .collect();
    assert_evaluates(&values);

    let follows: Vec<_> = all
        .iter()
        .map(|s| row(format!("follows \"{s}\""), 1))
        .collect();
    let source = source_with(&format!("{DEFINITIONS}{FOLLOWS}"), &follows);
    assert_eq!(wrong_row("evaluator", &follows, evaluate(&source)), None);
}

#[test]
fn adr0185_i4_all_and_any_follow_the_list_functions() {
    let rows: Vec<_> = strings(&['a', 'b'], 4)
        .iter()
        .flat_map(|s| {
            ["all", "any"].map(|f| {
                row(
                    format!("told (\\_ -> String.{f} seen \"{s}\")"),
                    format!("told (\\_ -> List.{f} seen (String.chars \"{s}\"))"),
                )
            })
        })
        .collect();
    assert_evaluates(&rows);
    assert_evaluates(&predicate_rows());
    assert_evaluates(&callback_rows());
}

#[test]
fn adr0185_i5_every_backend_returns_the_same_values() {
    let mut rows = length_rows();
    rows.extend(to_int_rows());
    rows.extend(predicate_rows());
    assert_every_backend(&rows, &callback_rows());
}

fn shown(value: &Value) -> String {
    let all = |values: &[Value], separator: &str| {
        let parts: Vec<_> = values.iter().map(shown).collect();
        parts.join(separator)
    };
    match value {
        Value::Nat(n) => n.to_string(),
        Value::Int(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Tuple(parts) => format!("({})", all(parts, ", ")),
        Value::Data {
            ctor_name, fields, ..
        } if fields.is_empty() => ctor_name.clone(),
        Value::Data {
            ctor_name, fields, ..
        } => format!("{ctor_name} {}", all(fields, " ")),
        other => panic!("unexpected value {other:?}"),
    }
}

#[test]
fn adr0185_a1_golem_functions_type_check() {
    let imports = "import std::Char\nimport std::List\nimport std::String\n";
    for (program, want) in [
        (
            "main :: (Maybe Int, Maybe Int)\nmain = (f \"-12\", f \"x\")\nf :: String -> Maybe Int\nf s = String.toInt s\n",
            "(Just -12, Nothing)",
        ),
        (
            "main :: (Bool, Bool)\nmain = (f \"1a\", g \"1a\")\nf :: String -> Bool\nf s = String.all isDigit s\ng :: String -> Bool\ng s = String.any isDigit s\n",
            "(false, true)",
        ),
        (
            "main :: Nat\nmain = f \"漢字\"\nf :: String -> Nat\nf s = String.length s\n",
            "2",
        ),
        (
            "main :: Nat\nmain = f \"漢字\"\nf :: String -> Nat\nf s = List.length [s]\n",
            "1",
        ),
    ] {
        let got = shown(&value(&format!("{imports}{program}")));
        assert_eq!(got, want, "{program}");
    }
}
