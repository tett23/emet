//! Emet ADR 0188: a 0-arity `where` binding that is named in a field or an argument is
//! evaluated before its value is stored. Only an explicit `lazy` stores a thunk.

#[path = "support/wasmtime.rs"]
mod wasmtime;

use std::path::PathBuf;
use std::process::Command;

use emet::compiler::{BuildConfig, compile_and_run_compiled};
use emet::diagnostic::DiagnosticBag;
use emet::eval::{EvalConfig, Value, compile_and_eval};
use wasmtime::wasmtime;

const FILE: &str = "adr0188.emet";

const PRELUDE: &str = "\
data Box = Box Int Int
data Rec = Rec { f :: Int, g :: Int }

effect Src {
  get :: Unit -> Int
}

effect Log {
  put :: Int -> Int
}

k :: Int -> Int -> Int
k a b = a

late :: Int -> lazy Int -> Int
late a (lazy b) = a

hd :: List Int -> Int
hd [] = 0
hd (x : r) = x

tup :: (Int, Int) -> Int
tup (a, _) = a

bx :: Box -> Int
bx (Box a _) = a

mb :: Maybe Int -> Int
mb Nothing = 0
mb (Just _) = 7

base :: Int -> { x :: Int, y :: Int }
base n = { x = n, y = n }

mk :: Int -> Int -> Int
mk a = \\x -> a

ap :: (Int -> Int) -> Int
ap h = h 0

tk :: Int -> List Int -> List Int
tk 0 _ = []
tk n [] = []
tk n (x : r) = x : tk (n - 1) r

";

fn code(bag: &DiagnosticBag) -> String {
    bag.resolve()
        .first()
        .map_or_else(String::new, |d| d.code().to_string())
}

fn shown(result: Result<Value, DiagnosticBag>) -> String {
    match result {
        Ok(Value::String(s)) => s.to_string(),
        Ok(Value::Int(n)) => n.to_string(),
        Ok(other) => format!("{other:?}"),
        Err(bag) => code(&bag),
    }
}

fn tree(src: &str) -> String {
    shown(compile_and_eval(FILE, src, "main", vec![], &EvalConfig::default()).map(|r| r.value))
}

fn vm(src: &str) -> String {
    shown(
        compile_and_run_compiled(
            FILE,
            src,
            "main",
            vec![],
            &EvalConfig::default(),
            &BuildConfig::default(),
        )
        .map(|r| r.value),
    )
}

/// `main` with the binding `n`, which fails when it is evaluated.
fn failing(expr: &str) -> String {
    format!(
        "{PRELUDE}rat :: Rat -> Int\nrat x = x > 0 ? 1 : 0\n\npub main :: Int\nmain = {expr}\n  where {{\n    n = rat (1 / 0)\n    m = n\n  }}\n"
    )
}

/// The digits that the bindings `a` and `b` record, in the order of their evaluation.
fn recorded(expr: &str) -> String {
    let src = format!(
        "{PRELUDE}act :: Int -> <Log> Int
act _ = 0 * {expr}
  where {{
    a = perform Log.put 1
    b = perform Log.put 2
    r = base 1
  }}

pub main :: Int
main = handle act 0 with {{
  Log.put d -> d + 10 * resume 0
}}
"
    );
    tree(&src).chars().rev().collect()
}

/// A program that makes each value with `n` inside a handler, reads it outside as 5, and
/// gives the numbers as the digits of one `Int`.
fn outside_the_handler() -> String {
    let values = [
        ("List Int", "[n]", "hd"),
        ("(Int, Int)", "(n, 1)", "tup"),
        ("Box", "Box n 1", "bx"),
        ("Rec", "Rec { f = n, g = 1 }", "readF"),
        ("Int -> Int", "mk n", "ap"),
    ];
    let decls: String = (0..)
        .zip(values)
        .map(|(i, (ty, value, _))| {
            format!(
                "act{i} :: Int -> <Src> ({ty})
act{i} _ = {value}
  where {{ n = perform Src.get () }}

run{i} :: Int -> ({ty})
run{i} a = handle act{i} a with {{
  Src.get () -> resume 5
}}

"
            )
        })
        .collect();
    let sum = (0..)
        .zip(values)
        .fold("0".to_string(), |sum, (i, (_, _, read))| {
            format!("({sum}) * 10 + {read} (run{i} 1)")
        });
    format!("{PRELUDE}readF :: Rec -> Int\nreadF r = r.f\n\n{decls}pub main :: Int\nmain = {sum}\n")
}

#[test]
fn adr0188_i1_stored_values_are_evaluated() {
    for (ty, value, expected) in [
        ("List String", "[]", "[]"),
        ("List String", "[n]", "[\"ab\"]"),
        ("List String", "[n, n]", "[\"ab\", \"ab\"]"),
        ("List String", "n : []", "[\"ab\"]"),
        ("(String, String)", "(n, \"c\")", "(\"ab\", \"c\")"),
        ("Maybe String", "Just n", "Just \"ab\""),
    ] {
        let src = format!(
            "s :: ({ty}) -> String\ns x = show x\n\npub main :: String\nmain = s ({value})\n  where {{ n = \"a\" ++ \"b\" }}\n"
        );
        assert_eq!(tree(&src), expected, "{value}");
    }
    assert_eq!(tree(&outside_the_handler()), "55555");
    // The argument of an operation is evaluated before the handler receives it.
    assert_eq!(recorded("perform Log.put b"), "2");
}

#[test]
fn adr0188_i2_bindings_run_left_to_right() {
    for expr in [
        "k a b",
        "k b a",
        "hd [a, b]",
        "hd (a : b : [])",
        "tup (a, b)",
        "bx (Box a b)",
        "(Rec { f = a, g = b }).f",
        "{ x = a, y = b }.x",
        "{ r | x := a, y := b }.x",
        "{ r | z = a, w = b }.x",
        "perform Log.put (k 2 a)",
    ] {
        let expected = if expr == "k b a" { "21" } else { "12" };
        assert_eq!(recorded(expr), expected, "{expr}");
    }
}

#[test]
fn adr0188_i3_bindings_run_at_most_once() {
    for (expr, expected) in [
        ("k a a", "1"),
        ("hd [a, a]", "1"),
        ("(k a a + a)", "1"),
        ("k 7 7", "0"),
        ("(1 > 0 ? 7 : k a b)", "0"),
    ] {
        assert_eq!(recorded(expr), expected, "{expr}");
    }
}

#[test]
fn adr0188_i4_tree_and_vm_agree() {
    for (expr, expected) in [
        ("k 7 n", "E04103"),
        ("hd [7, n]", "E04103"),
        ("hd (7 : n : [])", "E04103"),
        ("tup (7, n)", "E04103"),
        ("bx (Box 7 n)", "E04103"),
        ("mb (Just n)", "E04103"),
        ("(Rec { f = 7, g = n }).f", "E04103"),
        ("k 7 (1 > 0 ? n : 0)", "E04103"),
        ("k 7 m", "E04103"),
        ("7", "7"),
        ("k 7 (lazy n)", "7"),
        ("hd [7, lazy n]", "7"),
        ("mb (Just (lazy n))", "7"),
        ("late 7 n", "7"),
    ] {
        let src = failing(expr);
        assert_eq!(tree(&src), expected, "tree: {expr}");
        assert_eq!(vm(&src), expected, "VM: {expr}");
    }
}

#[test]
fn adr0188_i5_explicit_lazy_is_kept() {
    for expr in ["k 7 (lazy n)", "hd [7, lazy n]", "late 7 n"] {
        assert_eq!(tree(&failing(expr)), "7", "{expr}");
    }
    let stream = format!(
        "{PRELUDE}s :: List Int -> String\ns x = show x\n\npub main :: String\nmain = s (tk 3 xs)\n  where {{ xs = 1 : lazy xs }}\n"
    );
    assert_eq!(tree(&stream), "[1, 1, 1]");
}

#[test]
fn adr0188_a1_native_reads_fields_outside_the_handler() {
    let host = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Some("aarch64-apple-darwin"),
        ("linux", "x86_64") => Some("x86_64-unknown-linux-gnu"),
        _ => None,
    };
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("adr0188");
    std::fs::create_dir_all(&dir).expect("create the directory");
    let input = dir.join("main.emet");
    std::fs::write(&input, outside_the_handler()).expect("write the source");
    for (emit, target) in [("exe", host), ("wasm", Some("wasm32-wasip1"))] {
        let Some(target) = target else { continue };
        let artifact = dir.join(format!("main.{emit}"));
        let built = Command::new(env!("CARGO_BIN_EXE_emet"))
            .arg("build")
            .arg(&input)
            .args(["--emit", emit, "--target", target, "-o"])
            .arg(&artifact)
            .output()
            .expect("run emet build");
        assert!(
            built.status.success(),
            "{target}: {}",
            String::from_utf8_lossy(&built.stderr)
        );
        let mut run = if emit == "wasm" {
            let mut run = Command::new(wasmtime());
            run.arg(&artifact);
            run
        } else {
            Command::new(&artifact)
        };
        let out = run.output().expect("run the program");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            "55555",
            "{target}"
        );
    }
}
