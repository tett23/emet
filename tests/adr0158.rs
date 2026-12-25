//! Emet ADR 0158: exact numbers have up to `2^32` bits on every way to run a program.

#[cfg(feature = "haskell-import")]
mod haskell_project;
#[path = "support/wasmtime.rs"]
mod wasmtime;

use std::fs::File;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use emet::cbor::{encode_cbor, parse_cbor};
use emet::check::check_module;
use emet::compiler::{BuildConfig, compile_and_run_compiled, run_build_cli};
use emet::diagnostic::{DiagnosticBag, Severity};
use emet::eval::{EvalConfig, EvalResult, Value, compile_and_eval};
use emet::ffi::{
    EmetBytes, emet_buffer_free, emet_call_cbor, emet_engine_free, emet_engine_new,
    emet_load_memory_project, emet_program_free,
};
use emet::json::{JsonValue, render_json};
use emet::lsp::LspServer;
use emet::numeric::{BigInt, BigRat, Unmetered};
use emet::syntax::parse_module;
use wasmtime::wasmtime;

const FILE: &str = "adr0158.emet";

/// The numbers of the functions come from arguments, so the compiler calculates nothing.
const DECLARATIONS: &str = "\
import std::Int
import std::Read
import std::List

pow :: Int -> Int -> Int
pow x y = x ** y

p :: Int -> Int
p n = 2 ** n - 1

read :: String -> String
read s = case readInt s of {
  Just n -> show n
  Nothing -> \"none\"
}

natural :: String -> String
natural s = shown (readNatural s)

readNatural :: String -> Maybe Nat
readNatural s = Read.read s

shown :: Maybe Nat -> String
shown r = case r of {
  Just n -> show n
  Nothing -> \"none\"
}
";

fn program(ty: &str, expr: &str) -> String {
    format!("{DECLARATIONS}\npub main :: {ty}\nmain = {expr}\n")
}

/// Either the value of a program or the diagnostic that stops it: `E04104`, or `error 6` for
/// the runtime error 6 of a compiled program.
type Outcome = Result<String, String>;

fn stops(code: &str) -> Outcome {
    Err(code.to_owned())
}

fn codes(bag: &DiagnosticBag) -> String {
    let codes: Vec<String> = bag
        .resolve()
        .iter()
        .filter(|d| d.severity() == Severity::Error)
        .map(|d| d.code().to_string())
        .collect();
    codes.join(" ")
}

fn show(value: &Value) -> String {
    match value {
        Value::Nat(n) => n.to_string(),
        Value::Int(n) => n.to_string(),
        Value::String(text) => text.clone(),
        other => format!("{other:?}"),
    }
}

fn outcome(result: Result<EvalResult, DiagnosticBag>) -> Outcome {
    result
        .map(|run| show(&run.value))
        .map_err(|bag| codes(&bag))
}

fn evaluate(
    src: &str,
    args: Vec<Value>,
    step_limit: Option<u64>,
) -> Result<EvalResult, DiagnosticBag> {
    let mut config = EvalConfig::default();
    if let Some(step_limit) = step_limit {
        config.step_limit = step_limit;
    }
    compile_and_eval(FILE, src, "main", args, &config)
}

fn evaluator(src: &str) -> Outcome {
    outcome(evaluate(src, Vec::new(), None))
}

fn vm(src: &str) -> Outcome {
    let (config, build) = (EvalConfig::default(), BuildConfig::default());
    compile_and_run_compiled(FILE, src, "main", Vec::new(), &config, &build)
        .map(|run| show(&run.value))
        .map_err(|bag| codes(&bag))
}

/// The time that a program may take. It is long, because the tests share the machine.
const TIME_LIMIT: Duration = Duration::from_secs(120);

/// Starts `command`. On Linux a program that this process has just written is busy while a child
/// that another test forked still has the file open.
fn spawn(command: &mut Command) -> Child {
    for _ in 0..500 {
        match command.spawn() {
            Err(e) if e.kind() == ErrorKind::ExecutableFileBusy => {
                std::thread::sleep(Duration::from_millis(10));
            }
            child => return child.expect("run the program"),
        }
    }
    panic!("the program stays busy: {command:?}");
}

/// Runs a program, and stops it after `TIME_LIMIT`. The output goes to files in `dir`, because
/// a pipe that nobody reads would block the program.
fn run_within(mut command: Command, dir: &Path) -> (ExitStatus, String, String) {
    let paths = [dir.join("stdout"), dir.join("stderr")];
    let [stdout, stderr] = paths
        .each_ref()
        .map(|path| File::create(path).expect("a file"));
    let command = command.stdin(Stdio::null()).stdout(stdout).stderr(stderr);
    let mut child = spawn(command);
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait for the program") {
            break status;
        }
        if start.elapsed() > TIME_LIMIT {
            child.kill().expect("stop the program");
            let _ = child.wait();
            panic!("the program did not end in {TIME_LIMIT:?}: {command:?}");
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let [stdout, stderr] = paths.map(|path| std::fs::read(path).expect("read the output"));
    let text = |bytes: Vec<u8>| String::from_utf8_lossy(&bytes).into_owned();
    (status, text(stdout), text(stderr))
}

/// Builds and runs `src`. `None` when the host has no native target.
fn compiled(name: &str, src: &str, is_wasm: bool) -> Option<Outcome> {
    compiled_with(name, src, is_wasm, &[])
}

/// Like `compiled`, with options for wasmtime.
fn compiled_with(name: &str, src: &str, is_wasm: bool, options: &[&str]) -> Option<Outcome> {
    let (emit, target) = if is_wasm {
        ("wasm", "wasm32-wasip1")
    } else {
        ("exe", host_target()?)
    };
    let dir =
        std::env::temp_dir().join(format!("emet_adr0158_{name}_{emit}_{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create a directory");
    let outcome = build(&dir, src, emit, target).and_then(|artifact| {
        let command = if is_wasm {
            let mut command = Command::new(wasmtime());
            command.arg("run").args(options).arg(artifact);
            command
        } else {
            Command::new(artifact)
        };
        let (status, stdout, stderr) = run_within(command, &dir);
        if status.success() {
            return Ok(stdout.trim_end().to_owned());
        }
        assert_eq!(status.code(), Some(70), "{stderr}");
        let error = stderr
            .split("runtime error ")
            .nth(1)
            .and_then(|rest| rest.split(':').next())
            .map(|error| format!("error {error}"));
        Err(error.unwrap_or(stderr))
    });
    let _ = std::fs::remove_dir_all(&dir);
    Some(outcome)
}

fn host_target() -> Option<&'static str> {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some("aarch64-apple-darwin")
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        Some("aarch64-unknown-linux-gnu")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("x86_64-unknown-linux-gnu")
    } else {
        None
    }
}

fn build(dir: &Path, src: &str, emit: &str, target: &str) -> Result<PathBuf, String> {
    let (input, artifact) = (dir.join("main.emet"), dir.join("main.out"));
    std::fs::write(&input, src).expect("write source");
    let path = |path: &Path| path.to_str().expect("a UTF-8 path").to_owned();
    let args = [
        path(&input),
        "--emit".to_owned(),
        emit.to_owned(),
        "--target".to_owned(),
        target.to_owned(),
        "-o".to_owned(),
        path(&artifact),
    ];
    let mut stderr = Vec::new();
    match run_build_cli(&args, &mut Vec::new(), &mut stderr) {
        0 => Ok(artifact),
        _ => Err(String::from_utf8_lossy(&stderr).into_owned()),
    }
}

/// A2 and the table of the invariants. Each line of the fixture has the ways to run the
/// expression, the expression, and its value, which Python calculated.
#[test]
fn adr0158_i3_routes_agree_around_4096_bits() {
    let table = include_str!("fixtures/adr0158/routes.tsv");
    let rows: Vec<Vec<&str>> = table
        .lines()
        .map(|line| line.split('\t').collect())
        .collect();
    let lines = |rows: &[&Vec<&str>]| {
        let mut functions = String::new();
        let mut calls = Vec::new();
        for (i, row) in rows.iter().enumerate() {
            functions.push_str(&format!("r{i} :: Unit -> String\nr{i} _ = {}\n", row[1]));
            calls.push(format!("r{i} ()"));
        }
        program("String", &calls.join(" ++ \"\\n\" ++ "))
            .replace("pub main", &format!("{functions}\npub main"))
    };
    let assert_lines = |label: &str, rows: &[&Vec<&str>], actual: Outcome| {
        let actual = actual.unwrap_or_else(|codes| panic!("{label}: {codes}"));
        let actual: Vec<&str> = actual.split('\n').collect();
        assert_eq!(actual.len(), rows.len(), "{label}");
        for (row, actual) in rows.iter().zip(actual) {
            assert_eq!(actual, row[2], "{label}: {}", row[1]);
        }
    };
    let every: Vec<_> = rows.iter().collect();
    let in_vm: Vec<_> = rows.iter().filter(|row| row[0] == "all").collect();
    let src = lines(&every);
    assert_lines("evaluator", &every, evaluator(&src));
    assert_lines("mSSA VM", &in_vm, vm(&lines(&in_vm)));
    for (label, is_wasm) in [("native", false), ("wasm", true)] {
        if let Some(actual) = compiled("routes", &src, is_wasm) {
            assert_lines(label, &every, actual);
        }
    }

    let src = program("String", "show (pow 10 100000)");
    let expected = format!("1{}", "0".repeat(100_000));
    let runs = [
        Some(evaluator(&src)),
        Some(vm(&src)),
        compiled("digits", &src, false),
        compiled("digits", &src, true),
    ];
    for actual in runs.into_iter().flatten() {
        assert!(actual.as_ref() == Ok(&expected), "show (10 ** 100000)");
    }
}

/// I2: a result above `2^32` bits stops on every way to run a program.
#[test]
fn adr0158_i2_results_above_the_limit_stop() {
    for (name, exponent) in [("exponent", "(pow 2 40)"), ("huge", "(pow 2 70)")] {
        let src = program("Int", &format!("pow 2 {exponent}"));
        assert_eq!(evaluator(&src), stops("E04104"), "{exponent}");
        assert_eq!(vm(&src), stops("E04104"), "{exponent}");
        for is_wasm in [false, true] {
            if let Some(actual) = compiled(name, &src, is_wasm) {
                assert_eq!(actual, stops("error 6"), "{exponent}, wasm: {is_wasm}");
            }
        }
    }
    let src = program("Int", "pow 2 4000000000");
    assert_eq!(evaluator(&src), stops("E04100"));
    assert_eq!(vm(&src), stops("E04100"));
    let src = program("Int8", "Int.toInt8 (pow 2 5000)");
    assert_eq!(evaluator(&src), stops("E04109"));
    if let Some(actual) = compiled("narrow", &src, false) {
        assert_eq!(actual, stops("error 12"));
    }
}

/// The options that limit the memory of a program to 64 MiB. Its module has no limit, so the
/// host sets it (Emet ADR 0169).
const MEMORY_LIMIT: [&str; 2] = ["-W", "max-memory-size=67108864"];

#[test]
fn adr0169_i1_host_memory_limit_keeps_powers_that_fit() {
    let src = program("Int", "pow 2 (pow 2 25) > 0 ? 1 : 0");
    let actual = compiled_with("fits", &src, true, &MEMORY_LIMIT);
    assert_eq!(actual, Some(Ok("1".to_owned())));
}

/// The squares before the one that does not fit take most of the time.
#[test]
fn adr0169_i1_host_memory_limit_stops_large_powers() {
    let src = program("Int", "pow 2 (pow 2 30)");
    let actual = compiled_with("large", &src, true, &MEMORY_LIMIT);
    assert_eq!(actual, Some(stops("error 4")));
}

fn power(base: i64, exponent: i64) -> BigInt {
    BigInt::from_i64(base)
        .checked_pow(&BigInt::from_i64(exponent), &mut Unmetered)
        .expect("a small power")
}

fn steps(src: &str, args: Vec<Value>) -> u64 {
    evaluate(src, args, None).expect("a value").stats.steps
}

fn with_arguments(ty: &str, body: &str) -> String {
    format!("{DECLARATIONS}\npub main :: {ty}\nmain x y = {body}\n")
}

#[test]
fn adr0158_i4_small_values_cost_no_extra_steps() {
    let largest = || Value::Int(power(2, 4095));
    let one = || Value::Int(BigInt::from_i64(1));
    let int = "Int -> Int -> Int";
    for (ty, body) in [
        (int, "(x + y) % (x * y + 1)"),
        ("Int -> Int -> String", "show (x - y)"),
        ("Int -> Int -> Int", "div x y + gcd x y"),
        ("Int -> Int -> Bool", "x < y"),
    ] {
        let src = with_arguments(ty, body);
        assert_eq!(
            steps(&src, vec![largest(), one()]),
            steps(&src, vec![one(), one()]),
            "{body}"
        );
    }
    // I5: 65537 equal words are 1024 steps more than one word.
    let src = with_arguments("Int -> Int -> Bool", "x == y");
    let large = || Value::Int(power(2, 65_536 * 64));
    assert_eq!(
        steps(&src, vec![large(), large()]),
        steps(&src, vec![one(), one()]) + 1024
    );
    // I9: a reference to a large number costs what a reference to a small one does.
    let src = with_arguments(
        "Int -> Int -> Int",
        "go 1000 x\n  where {\n    go n z = n == 0 ? 0 : go (n - 1) z\n  }",
    );
    assert_eq!(
        steps(&src, vec![large(), one()]),
        steps(&src, vec![one(), one()])
    );
}

#[test]
fn adr0158_i5_large_work_stops_early() {
    let large = || Value::Int(power(3, 400_000));
    let small = || Value::Int(power(3, 200_000));
    let rat = |exponent: i64| {
        let den = power(3, exponent).magnitude().clone();
        let one = BigInt::from_i64(1);
        Value::Rat(BigRat::new(one, den, &mut Unmetered).expect("a fraction"))
    };
    let int = "Int -> Int -> Int";
    let cases = [
        (int, "x * y", large(), small()),
        (int, "x % y", large(), small()),
        (int, "div x y", large(), small()),
        (int, "gcd x y", large(), small()),
        (int, "x ** 9 + y", large(), small()),
        ("Int -> Int -> String", "show (y - x)", large(), small()),
        ("Int -> Int -> Bool", "x == y", large(), large()),
        ("Rat -> Rat -> Rat", "x + y", rat(100_000), rat(99_999)),
        ("Rat -> Rat -> Bool", "x < y", rat(100_000), rat(99_999)),
    ];
    for (ty, body, x, y) in cases {
        let src = with_arguments(ty, body);
        let args = vec![x, y];
        let limited = outcome(evaluate(&src, args.clone(), Some(100)));
        assert_eq!(limited, stops("E04100"), "{body}");
        assert!(evaluate(&src, args.clone(), None).is_ok(), "{body}");
        if body.starts_with("div") || body.starts_with("gcd") {
            continue;
        }
        let build = BuildConfig::default();
        let mut config = EvalConfig {
            step_limit: 100,
            ..EvalConfig::default()
        };
        let run = |config: &EvalConfig| {
            compile_and_run_compiled(FILE, &src, "main", args.clone(), config, &build)
                .map(|_| ())
                .map_err(|bag| codes(&bag))
        };
        assert_eq!(run(&config), Err("E04100".to_owned()), "mSSA VM: {body}");
        config.step_limit = EvalConfig::default().step_limit;
        assert_eq!(run(&config), Ok(()), "mSSA VM: {body}");
    }
}

fn check(src: &str) -> DiagnosticBag {
    let mut bag = DiagnosticBag::new();
    if let Some(module) = parse_module(FILE, src, &mut bag) {
        check_module(FILE, src, &module, &mut bag);
    }
    bag
}

#[test]
fn adr0158_i6_check_and_lsp_reject_large_literals() {
    // The smallest number that is too large.
    let above = power(2, 4_194_304);
    let below = above
        .checked_sub(&BigInt::from_i64(1), &mut Unmetered)
        .expect("a number");
    let value = |ty: &str, literal: &str| format!("x :: {ty}\nx = {literal}\n");
    let accepted = [
        value("Int", &below.to_string()),
        value("Rat", "1e1262611"),
        value("Rat", "0e1000000000"),
        value("Rat", "1e-1234"),
    ];
    for src in accepted {
        let bag = check(&src);
        assert_eq!(codes(&bag), "", "{} bytes", src.len());
    }
    let above = above.to_string();
    let rejected = [
        value("Int", &above),
        value("Int", &format!("0 - {above}")),
        value("Rat", "1e1262612"),
        value("Rat", "1e1000000000"),
        value("Rat", "1e-1000000000"),
        format!("f :: Int -> Bool\nf {above} = True\nf _ = False\n"),
        format!("@limit({above})\n{}", value("Int", "1")),
    ];
    for src in rejected {
        let bag = check(&src);
        let label = &src[..src.len().min(60)];
        let diagnostics = bag.resolve();
        let found: Vec<_> = diagnostics
            .iter()
            .filter(|d| d.severity() == Severity::Error)
            .collect();
        assert_eq!(codes(&bag), "E09001", "{label}");
        let message = found[0].message();
        assert!(message.contains("(limit is below 2^4194304)"), "{message}");
        assert!(message.len() < 200, "{label}");
    }

    let mut server = LspServer::new();
    let text = value("Rat", "1e1000000000");
    let string = |text: &str| JsonValue::String(text.to_owned());
    let document = JsonValue::Object(vec![
        ("uri".into(), string("file:///adr0158/main.emet")),
        ("languageId".into(), string("emet")),
        ("version".into(), JsonValue::Number("1".into())),
        ("text".into(), string(&text)),
    ]);
    let open = JsonValue::Object(vec![
        ("jsonrpc".into(), string("2.0")),
        ("method".into(), string("textDocument/didOpen")),
        (
            "params".into(),
            JsonValue::Object(vec![("textDocument".into(), document)]),
        ),
    ]);
    let published: String = server
        .handle_message(&open)
        .iter()
        .map(render_json)
        .collect();
    assert!(published.contains("E09001"), "{published}");
}

#[test]
fn adr0158_i7_read_reports_oversized_numbers() {
    let read = |ty: &str, text: &str| {
        let shown = match ty {
            "Rat" => "\"number\"",
            _ => "show n",
        };
        evaluator(&format!(
            "import std::Read\n\nr :: String -> Maybe {ty}\nr s = Read.read s\n\nf :: Maybe {ty} -> String\nf x = case x of {{\n  Just n -> {shown}\n  Nothing -> \"none\"\n}}\n\npub main :: String\nmain = f (r \"{text}\")\n"
        ))
    };
    let number = power(2, 4096).to_string();
    assert_eq!(read("Int", &number), Ok(number.clone()));
    assert_eq!(read("Nat", &number), Ok(number.clone()));
    assert_eq!(read("Nat", "12x"), Ok("none".to_owned()));
    assert_eq!(read("Rat", "1e2000"), Ok("number".to_owned()));
    assert_eq!(read("Rat", "1e2000x"), Ok("none".to_owned()));
    assert_eq!(read("Rat", "1e3000000000"), stops("E04104"));
    assert_eq!(read("Rat", "1e-3000000000"), stops("E04104"));

    let src = format!(
        "import std::ByteString\nimport std::ByteString::Char8\n\npub main :: String\nmain = case ByteString.Char8.readInt (ByteString.Char8.pack \"{number}\") of {{\n  Just (n, rest) -> show n ++ (ByteString.null rest ? \"\" : \"rest\")\n  Nothing -> \"none\"\n}}\n"
    );
    assert_eq!(evaluator(&src), Ok(number));
}

#[cfg(feature = "haskell-import")]
#[test]
fn adr0158_i8_haskell_integer_round_trip() {
    let main = "import std::Haskell\nimport h::{same}\n\npow :: Int -> Int -> Int\npow x y = x ** y\n\npub main :: String\nmain = show (Haskell.toInteger (same (Haskell.fromInteger (pow 2 5000)))) ++ \" \" ++ show (Haskell.toInteger (same (Haskell.fromInteger (0 - pow 2 4096))))\n";
    let hs = "module M where\n\nsame :: Integer -> Integer\nsame n = n\n";
    let expected = format!("{} {}", power(2, 5000), power(2, 4096).negate());
    haskell_project::assert_runs("Integer", &[("M.hs", hs)], main, &expected);
}

/// Calls a function with the host value `$rat`: the status, and the response as JSON.
fn call_with_rat(rat: &str) -> (i32, String) {
    let string = |text: &str| JsonValue::String(text.to_owned());
    let files = JsonValue::Object(vec![
        (
            "emet.toml".into(),
            string("[package]\nname = \"rat\"\nversion = \"0.1.0\"\n"),
        ),
        (
            "src/main.emet".into(),
            string("pub isPositive :: Rat -> Bool\nisPositive x = x > 0\n"),
        ),
    ]);
    let request = JsonValue::Object(vec![
        ("fn".into(), string("isPositive")),
        (
            "args".into(),
            JsonValue::Array(vec![JsonValue::Object(vec![("$rat".into(), string(rat))])]),
        ),
    ]);
    let files = encode_cbor(&files).expect("files");
    let request = encode_cbor(&request).expect("request");
    let mut program = std::ptr::null_mut();
    let mut diagnostics = EmetBytes::empty();
    let mut response = EmetBytes::empty();
    // SAFETY: The buffers live until the calls return, and each result is freed once.
    unsafe {
        let engine = emet_engine_new();
        let status = emet_load_memory_project(
            engine,
            files.as_ptr(),
            files.len(),
            &mut program,
            &mut diagnostics,
        );
        emet_buffer_free(diagnostics);
        emet_engine_free(engine);
        assert_eq!(status, 0);
        let status = emet_call_cbor(program, request.as_ptr(), request.len(), &mut response);
        emet_program_free(program);
        let value = parse_cbor(std::slice::from_raw_parts(response.ptr, response.len));
        emet_buffer_free(response);
        (status, render_json(&value.expect("a response")))
    }
}

#[test]
fn adr0158_i10_host_rationals_with_exponents_are_limited() {
    for rat in ["1/3", "-2.5", "1e-1234", "1e1262611"] {
        let (status, response) = call_with_rat(rat);
        assert_eq!(status, 0, "{rat}: {response}");
    }
    for rat in ["1e1262612", "1e1000000000", "-1e-1000000000"] {
        let (status, response) = call_with_rat(rat);
        assert_ne!(status, 0, "{rat}");
        assert!(response.contains("too large"), "{rat}: {response}");
    }
}
