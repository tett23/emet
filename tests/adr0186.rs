//! Emet ADR 0186: the static type of the base decides the power, so a `Rat` base gives the
//! same result for every form of its value.

use emet::compiler::{BuildConfig, compile_and_run_compiled};
use emet::diagnostic::{DiagnosticBag, SourceMap, format_human};
use emet::eval::{EvalConfig, Value, compile_and_eval};

const FILE: &str = "adr0186.emet";

const POWERS: &str = "
r :: Rat -> Rat
r x = x ** (0 - 2)

p :: Rat -> Int -> Rat
p x k = x ** k

g :: Num a => a -> a -> a
g x k = x ** k

two :: Rat
two = 2

minusTwo :: Rat
minusTwo = 0 - 2
";

/// The value of `main`, or the diagnostics as text, on the evaluator and the mSSA VM.
fn runs(definitions: &str, ty: &str, expression: &str) -> [(&'static str, String); 2] {
    let source = format!("{definitions}\nmain :: {ty}\nmain = {expression}\n");
    let render = |result: Result<Value, DiagnosticBag>| match result {
        Ok(value) => show(&value),
        Err(bag) => format_human(&bag.resolve(), &SourceMap::new().with(FILE, &source), false),
    };
    let config = EvalConfig::default();
    let tree = compile_and_eval(FILE, &source, "main", vec![], &config);
    let vm = compile_and_run_compiled(
        FILE,
        &source,
        "main",
        vec![],
        &config,
        &BuildConfig::default(),
    );
    [
        ("evaluator", render(tree.map(|run| run.value))),
        ("mSSA VM", render(vm.map(|run| run.value))),
    ]
}

/// Equal numbers have equal texts, whatever their forms are.
fn show(value: &Value) -> String {
    match value {
        Value::Nat(n) => n.to_string(),
        Value::Int(n) => n.to_string(),
        Value::Rat(n) => {
            let text = n.to_string();
            text.strip_suffix("/1").map_or(text.clone(), str::to_owned)
        }
        Value::List(items) => items.iter().map(show).collect::<Vec<_>>().join(" "),
        other => format!("{other:?}"),
    }
}

#[track_caller]
fn assert_value(definitions: &str, ty: &str, expression: &str, want: &str) {
    for (backend, got) in runs(definitions, ty, expression) {
        assert_eq!(got, want, "{expression} on the {backend}");
    }
}

/// `expression` stops with `code`. Returns the diagnostics.
#[track_caller]
fn assert_stops(definitions: &str, ty: &str, expression: &str, code: &str) -> Vec<String> {
    runs(definitions, ty, expression)
        .into_iter()
        .map(|(backend, got)| {
            assert!(
                got.contains(&format!("error[{code}]")),
                "{expression} on the {backend}: {got}"
            );
            got
        })
        .collect()
}

/// `base ** exponent` as a fraction in lowest terms.
fn power(base: i64, exponent: i64) -> String {
    let size = base.pow(u32::try_from(exponent.abs()).expect("a small exponent"));
    match (exponent < 0, size) {
        (false, n) | (true, n @ (1 | -1)) => n.to_string(),
        (true, n) if n < 0 => format!("-1/{}", -n),
        (true, n) => format!("1/{n}"),
    }
}

/// `n` in the forms of `Nat`, `Int`, and `Rat`. A negative number has no `Nat`.
fn forms(n: i64) -> Vec<String> {
    let mut forms = vec![
        format!("({} - 5)", n + 5),
        format!("(({} - 5) / 1)", n + 5),
        format!("({}.0 - 5)", n + 5),
    ];
    if n >= 0 {
        forms.push(n.to_string());
    }
    forms
}

#[test]
fn adr0186_i1_the_form_of_the_base_does_not_matter() {
    let mut expressions = Vec::new();
    let mut values = Vec::new();
    for base in -3..=3 {
        for exponent in -3..=3 {
            for form in forms(base) {
                let call = format!("p {form} ({} - 5)", exponent + 5);
                if base == 0 && exponent < 0 {
                    let stopped = assert_stops(POWERS, "Rat", &call, "E04103");
                    assert!(stopped.iter().all(|text| !text.contains("E02101")));
                } else {
                    expressions.push(call);
                    values.push(power(base, exponent));
                }
            }
        }
    }
    let list = format!("[{}]", expressions.join(", "));
    assert_value(POWERS, "List Rat", &list, &values.join(" "));

    for (expression, want) in [
        ("r 2", "1/4"),
        ("r (2 / 1)", "1/4"),
        ("r 2.0", "1/4"),
        ("r (0 - 2)", "1/4"),
        ("r 1", "1"),
        ("p 2 0", "1"),
        ("p 0 0", "1"),
        // The base has the type of a type variable.
        ("g two minusTwo", "1/4"),
        ("g (two / 1) minusTwo", "1/4"),
    ] {
        assert_value(POWERS, "Rat", expression, want);
    }
}

#[test]
fn adr0186_i2_negative_powers_are_reciprocals() {
    let bases = ["1", "2", "3", "(0 - 2)", "(1 / 2)", "(0 - 2 / 3)", "7.5"];
    let checks: Vec<String> = bases
        .iter()
        .flat_map(|x| (0..=4).map(move |n| format!("p {x} (0 - {n}) == 1 / p {x} {n}")))
        .collect();
    assert_value(
        POWERS,
        "Bool",
        &format!("({})", checks.join(") && (")),
        "Bool(true)",
    );
}

#[test]
fn adr0186_i3_integer_bases_are_unchanged() {
    let integers = "
q :: Int -> Int -> Int
q x k = x ** k

n :: Nat -> Nat -> Nat
n x k = x ** k

g :: Num a => a -> a -> a
g x k = x ** k

two :: Int
two = 2

minusTwo :: Int
minusTwo = 0 - 2
";
    let mut expressions = Vec::new();
    let mut values = Vec::new();
    for base in -3..=3 {
        for exponent in 0..=3 {
            expressions.push(format!("q ({} - 5) {exponent}", base + 5));
            values.push(power(base, exponent));
        }
    }
    let list = format!("[{}]", expressions.join(", "));
    assert_value(integers, "List Int", &list, &values.join(" "));
    assert_value(integers, "Nat", "n 3 4", "81");
    assert_value(integers, "Int", "2 ** (3 - 1)", "4");
    assert_value(integers, "Int", "g two 5", "32");

    for (ty, expression) in [
        ("Int", "2 ** (0 - 2)"),
        ("Rat", "2 ** (0 - 2)"),
        ("Int", "q 2 (0 - 1)"),
        ("Int", "q 0 (0 - 1)"),
        ("Int", "g two minusTwo"),
    ] {
        for text in assert_stops(integers, ty, expression, "E02101") {
            assert!(
                text.contains("negative exponent for Nat/Int power"),
                "{expression}: {text}"
            );
            assert!(
                text.contains("= help: write the base as a `Rat`, such as `2.0 ** k`"),
                "{expression}: {text}"
            );
        }
    }
}

#[test]
fn adr0186_a1_rat_parameters_take_integers() {
    for (expression, want) in [
        ("r 2", "1/4"),
        ("p 2 (0 - 1)", "1/2"),
        ("case Just 2 of { Just y -> r y; Nothing -> 0 }", "1/4"),
    ] {
        assert_value(POWERS, "Rat", expression, want);
    }
}
