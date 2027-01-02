//! Emet ADR 0134: a `lazy` thunk is evaluated when the host or an operation outside the program
//! takes the value, also when a function returns the thunk that it received.

#[path = "support/wasmtime.rs"]
mod wasmtime;

use std::path::PathBuf;
use std::process::Command;

use emet::compiler::mcore_ir::{compile_source_to_mcore_ir, parse_frontend_core_binary};
use emet::compiler::{BuildConfig, compile_and_run_compiled};
use emet::eval::{EvalConfig, Value, compile_and_eval};
use emet::numeric::BigInt;
use wasmtime::wasmtime;

const FILE: &str = "force_returned_lazy.emet";

const PRELUDE: &str = "\
effect Src { get :: Int -> Int }
data P = P Int Int
late :: Int -> Int -> Int
late (lazy a) b = b > 100 ? a : b
keep :: a -> a
keep (lazy a) = a
total :: Int -> Int
total x = sum (map (\\i -> i + x) [1, 2])
first :: P -> Int
first (P a _) = a
pub main :: Int
main = ";

fn compiled(label: &str, src: &str, emit: &str) -> Option<String> {
    let target = match (emit, std::env::consts::OS, std::env::consts::ARCH) {
        ("wasm", ..) => "wasm32-wasip1",
        (_, "macos", "aarch64") => "aarch64-apple-darwin",
        (_, "linux", "x86_64") => "x86_64-unknown-linux-gnu",
        _ => return None,
    };
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("returned-lazy-{label}"));
    std::fs::create_dir_all(&dir).expect("create the directory");
    let input = dir.join("main.emet");
    std::fs::write(&input, src).expect("write the source");
    let artifact = dir.join(format!("main.{emit}"));
    let built = Command::new(env!("CARGO_BIN_EXE_emet"))
        .arg("build")
        .arg(&input)
        .args(["--emit", emit, "--target", target, "-o"])
        .arg(&artifact)
        .output()
        .expect("run emet build");
    let err = String::from_utf8_lossy(&built.stderr);
    assert!(built.status.success(), "{emit}: {err}\n{src}");
    let out = if emit == "wasm" {
        Command::new(wasmtime()).arg(&artifact).output()
    } else {
        Command::new(&artifact).output()
    }
    .expect("run the program");
    let err = String::from_utf8_lossy(&out.stderr);
    Some(
        format!("{}{err}", String::from_utf8_lossy(&out.stdout))
            .trim()
            .to_owned(),
    )
}

/// Runs `cases` of a label, the value of `main`, and its result.
fn assert_agree(cases: &[(&str, &str, i64)]) {
    for (label, main, expected) in cases {
        let src = format!("{PRELUDE}{main}\n");
        let config = EvalConfig::default();
        let value = Ok(Value::Int(BigInt::from_i64(*expected)));
        let tree = compile_and_eval(FILE, &src, "main", vec![], &config);
        assert_eq!(
            tree.map(|res| res.value).map_err(|bag| bag.resolve()),
            value,
            "{main}"
        );
        if !main.contains("perform") && !main.contains("div") {
            let build = BuildConfig::default();
            let vm = compile_and_run_compiled(FILE, &src, "main", vec![], &config, &build);
            assert_eq!(
                vm.map(|res| res.value).map_err(|bag| bag.resolve()),
                value,
                "{main}"
            );
        }
        for emit in ["exe", "wasm"] {
            if let Some(got) = compiled(label, &src, emit) {
                assert_eq!(got, expected.to_string(), "{emit}: {main}");
            }
        }
    }
}

#[test]
fn adr0134_the_host_takes_the_value_of_a_returned_thunk() {
    assert_agree(&[
        ("argument", "late (total 1) 101", 5),
        ("binding", "r\n  where { r = late (total 1) 101 }", 5),
        ("lazy", "lazy (total 1)", 5),
        ("field", "first (P (late (total 1) 101) 2)", 5),
        (
            "handler",
            "handle (perform Src.get 1) with { Src.get a -> resume (late (total 1) 101) }",
            5,
        ),
    ]);
}

#[test]
fn adr0134_a_builtin_takes_the_value_of_a_returned_thunk() {
    assert_agree(&[
        ("div", "div (late (total 9) 101) (late (total 1) 101)", 4),
        ("show", "String.length (show (late (total 10) 101))", 2),
        ("length", "String.length (keep (\"a\" ++ \"b\"))", 2),
        (
            "value",
            "sum (zipWith div [late (total 9) 101, 4] [late (total 1) 101, 2])",
            6,
        ),
    ]);
}

#[test]
fn adr0134_a_returned_thunk_of_bool_is_printed_as_bool() {
    let program =
        |value| format!("keep :: a -> a\nkeep (lazy a) = a\npub main :: Bool\nmain = {value}\n");
    for emit in ["exe", "wasm"] {
        let strict = compiled("bool", &program("keep True == True"), emit);
        for (value, same) in [("keep (1 == 1)", true), ("keep (1 == 2)", false)] {
            let got = compiled("bool", &program(value), emit);
            assert_eq!(
                got == strict,
                same || got.is_none(),
                "{emit}: {value}: {got:?}"
            );
        }
    }
}

/// A thunk of a scalar is no scalar for the callers of a function that gives it.
#[test]
fn adr0134_a_function_returns_a_thunk_of_a_scalar() {
    let src = "\
pick :: Int -> Bool -> Bool
pick n (lazy a) = n == 0 ? a : pick (n - 1) a
wide :: Int -> Int64 -> Int64
wide n (lazy a) = n == 0 ? a : wide (n - 1) a
pub main :: Int
main = (pick 5 (1 == 2) ? 3 : 4) * 100 + (pick 5 (1 == 1) ? 3 : 4) * 10 + (wide 5 (2 + 3) == 5 ? 1 : 2)
";
    for emit in ["exe", "wasm"] {
        if let Some(got) = compiled("scalar", src, emit) {
            assert_eq!(got, "431", "{emit}");
        }
    }
}

/// A public function that can give a thunk keeps its tail calls in a function of its own.
#[test]
fn adr0134_a_public_function_keeps_its_tail_calls() {
    let src = "\
pub loop :: Int -> Int -> Int
loop n (lazy acc) = n == 0 ? acc : loop (n - 1) acc
pub main :: Int
main = loop 3000000 7
";
    for emit in ["exe", "wasm"] {
        if let Some(got) = compiled("tail", src, emit) {
            assert_eq!(got, "7", "{emit}");
        }
    }
}

#[test]
fn adr0134_a_program_without_lazy_has_no_force_of_its_results() {
    let src = "pub same :: String -> Bool\nsame s = String.length s == 2\n";
    let binary = compile_source_to_mcore_ir(FILE, src, &BuildConfig::default()).expect("compile");
    let module = parse_frontend_core_binary(&binary).expect("decode");
    let names: Vec<&str> = module.funcs.iter().map(|func| func.name.as_str()).collect();
    assert!(!names.contains(&"same__exact"), "{names:?}");
}

#[test]
fn adr0134_the_host_gets_no_thunk_from_a_public_function_or_an_operation() {
    let src = "\
keep :: a -> a
keep (lazy a) = a
pub greet :: String -> String
greet s = keep (s ++ \"!\")
pub tell :: String -> <Console> Unit
tell s = perform Console.print (keep (s ++ \"!\"))
";
    let binary = compile_source_to_mcore_ir(FILE, src, &BuildConfig::default()).expect("compile");
    let module = parse_frontend_core_binary(&binary).expect("decode");
    let body = |name: &str| {
        let func = module.funcs.iter().find(|func| func.name == name);
        format!("{:?}", func.expect("the function").body)
    };
    assert!(
        body("greet").starts_with("Force(App { func: \"greet__exact\""),
        "{}",
        body("greet")
    );
    let tell = body("tell__exact");
    assert!(tell.contains("args: [Force("), "{tell}");
}
