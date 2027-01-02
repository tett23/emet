//! `resume` as a value: compiled code passes the continuation instead of running it at once.

#[path = "support/wasmtime.rs"]
mod wasmtime;

use std::path::PathBuf;
use std::process::Command;

use emet::compiler::mcore::{CoreExpr, lower_module_to_mcore};
use emet::diagnostic::DiagnosticBag;
use emet::eval::{EvalConfig, Value, compile_and_eval};
use emet::numeric::BigInt;
use emet::syntax::parse_module;
use wasmtime::wasmtime;

const FILE: &str = "resume_value.emet";

/// The clause of `Src.get` is `clause`. The handled computation goes on to `Pick.pick`, which
/// does not come back, so a continuation that runs by mistake gives 77.
fn program(clause: &str) -> String {
    format!(
        "\
effect Src {{ get :: Int -> Int }}
effect Pick {{ pick :: Int -> Int }}
drops :: (Int -> <Src, Pick> Int) -> <Src, Pick> Int
drops k = 7
call :: (Int -> <Src, Pick> Int) -> Int -> <Src, Pick> Int
call f a = f a
keeps :: (Int -> <Src, Pick> Int) -> <Src, Pick> Int
keeps k = 10 + k 2
second :: ((Int -> <Src, Pick> Int), Int) -> <Src, Pick> Int
second (_, b) = b
size :: List (Int -> <Src, Pick> Int) -> Int
size (_ : r) = 1 + size r
size _ = 0
g :: Int -> <Src, Pick> Int
g x = handle (perform Src.get 1 + perform Pick.pick 1) with {{ Src.get a -> {clause} }}
pub main :: Int
main = handle (handle g 1 with {{ Pick.pick q -> 77 }}) with {{ Src.get b -> resume 55 }}
"
    )
}

#[test]
fn resume_value_is_a_closure_in_mcore() {
    let src = "\
effect Src { get :: Int -> Int }
drops :: (Int -> Int) -> Int
drops k = 7
pub main :: Int
main = handle (perform Src.get 1) with { Src.get a -> drops resume }
";
    let mut bag = DiagnosticBag::new();
    let module = parse_module(FILE, src, &mut bag).expect("parse");
    let core = lower_module_to_mcore(&module).expect("lower to mCore");
    let main = core.funcs.iter().find(|func| func.name == "main");
    let CoreExpr::Handle { handlers, .. } = &main.expect("main").body else {
        panic!("not a handler: {main:?}");
    };
    let CoreExpr::App { args, .. } = &handlers[0].body else {
        panic!("not a call: {:?}", handlers[0].body);
    };
    let [CoreExpr::Closure { func, .. }] = args.as_slice() else {
        panic!("not a closure: {args:?}");
    };
    let lifted = core.funcs.iter().find(|f| f.name == *func).expect("lifted");
    let CoreExpr::Let {
        name, value, body, ..
    } = &lifted.body
    else {
        panic!("no parameter: {:?}", lifted.body);
    };
    assert_eq!(**value, CoreExpr::Var(lifted.params[0].clone()));
    let resumed = CoreExpr::Resume(Box::new(CoreExpr::Var(name.clone())));
    assert_eq!(**body, resumed);
}

/// The output of the program that `emit` builds or the diagnostics of the build, or `None` on a
/// host without that target.
fn compiled(label: &str, src: &str, emit: &str) -> Option<Result<String, String>> {
    let target = match (emit, std::env::consts::OS, std::env::consts::ARCH) {
        ("wasm", ..) => "wasm32-wasip1",
        (_, "macos", "aarch64") => "aarch64-apple-darwin",
        (_, "linux", "x86_64") => "x86_64-unknown-linux-gnu",
        _ => return None,
    };
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("resume-value-{label}"));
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
    if !built.status.success() {
        return Some(Err(String::from_utf8_lossy(&built.stderr).into_owned()));
    }
    let out = if emit == "wasm" {
        Command::new(wasmtime()).arg(&artifact).output()
    } else {
        Command::new(&artifact).output()
    }
    .expect("run the program");
    Some(Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned()))
}

fn assert_evaluates(src: &str, expected: i64) {
    let value = compile_and_eval(FILE, src, "main", vec![], &EvalConfig::default());
    assert_eq!(
        value.map(|res| res.value).map_err(|bag| bag.resolve()),
        Ok(Value::Int(BigInt::from_i64(expected))),
        "{src}"
    );
}

#[test]
fn resume_value_that_is_not_called_does_not_run() {
    for (label, clause, expected) in [
        ("argument", "drops resume", 7),
        ("tuple", "second (resume, 5)", 5),
    ] {
        let src = program(clause);
        assert_evaluates(&src, expected);
        for emit in ["exe", "wasm"] {
            if let Some(got) = compiled(label, &src, emit) {
                assert_eq!(got, Ok(expected.to_string()), "{emit}: {clause}");
            }
        }
    }
}

/// The pinned mimoid does not build every use of a continuation as a value. The build has to stop
/// then; it must not give a program with a wrong result.
#[test]
fn resume_value_is_right_or_does_not_build() {
    for (label, clause, expected) in [
        ("call", "call resume 4", 5),
        ("keeps", "keeps resume", 13),
        ("case", "case resume of { k -> k 3 }", 4),
        ("list", "size [resume, resume]", 2),
    ] {
        let src = program(clause).replace("perform Pick.pick 1)", "1)");
        assert_evaluates(&src, expected);
        for emit in ["exe", "wasm"] {
            match compiled(label, &src, emit) {
                Some(Ok(got)) => assert_eq!(got, expected.to_string(), "{emit}: {clause}"),
                Some(Err(err)) => assert!(err.contains("E09008"), "{emit}: {clause}: {err}"),
                None => {}
            }
        }
    }
}
