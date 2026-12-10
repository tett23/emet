use std::collections::BTreeSet;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::diagnostic::DiagnosticCode;
use emet::effects::BUILTIN_HOST_OPS;
use emet::eval::{EvalConfig, Value, compile_and_eval_outcome, compile_and_eval_with_host};
use emet::numeric::BigInt;
use emet::repl::{
    ReplLineOutcome, ReplSession, complete_repl_input, run_repl_raw_with_io, run_repl_with_io,
};
use emet::run_cli;
use emet::runtime::RuntimeHostHandler;

struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("emet-adr0022-{label}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temp workspace");
        Self { root }
    }

    fn path(&self) -> &Path {
        &self.root
    }

    fn write(&self, rel: &str, content: &str) {
        let full = self.root.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(full, content).expect("write temp file");
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn run_cli_captured(args: &[&str]) -> (i32, String, String) {
    let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = run_cli(&owned, &mut stdout, &mut stderr);
    (
        code,
        String::from_utf8_lossy(&stdout).into_owned(),
        String::from_utf8_lossy(&stderr).into_owned(),
    )
}

#[test]
fn adr0022_i1_repl_import_root_resolution_and_error_recovery() {
    // 1. Plain --import-root directory without emet.toml.
    let ws = TempWorkspace::new("import-root");
    ws.write(
        "helper.emet",
        "\
privateStep :: Int -> Int
privateStep n = n + 100

pub double :: Int -> Int
double x = x * 2

pub offsetDouble :: Int -> Int
offsetDouble x = privateStep (double x)
",
    );
    ws.write(
        "shapes.emet",
        "\
pub data Shape = Circle Int | Rect Int Int

pub area :: Shape -> Int
area s = case s of {
  Circle r -> r * r * 3
  Rect w h -> w * h
}
",
    );

    let mut session = ReplSession::new(Some(ws.path().to_path_buf()));
    assert_eq!(
        session.eval_input("import helper"),
        ReplLineOutcome::Defined
    );
    assert_eq!(
        session.eval_input("helper.double 21"),
        ReplLineOutcome::Value("42".to_owned())
    );
    assert_eq!(
        session.eval_input("helper.offsetDouble 5"),
        ReplLineOutcome::Value("110".to_owned())
    );

    // Private symbol from imported module must be rejected, without aborting session.
    match session.eval_input("helper.privateStep 1") {
        ReplLineOutcome::Error(bag) => {
            assert!(bag.has_errors(false));
        }
        other => panic!("expected error for private helper.privateStep, got {other:?}"),
    }

    // Importing a module with public data types and constructors works.
    assert_eq!(
        session.eval_input("import shapes"),
        ReplLineOutcome::Defined
    );
    assert_eq!(
        session.eval_input("shapes.area (Rect 6 7)"),
        ReplLineOutcome::Value("42".to_owned())
    );

    // Missing module returns module resolution error and keeps session intact.
    match session.eval_input("import missing_module") {
        ReplLineOutcome::Error(bag) => {
            let codes: Vec<_> = bag.resolve().iter().map(|d| d.code()).collect();
            assert!(
                codes.contains(&DiagnosticCode::from_static("E03003")),
                "expected E03003 for missing module, got {codes:?}"
            );
        }
        other => panic!("expected error for missing module, got {other:?}"),
    }
    assert_eq!(
        session.eval_input("helper.double 10"),
        ReplLineOutcome::Value("20".to_owned())
    );

    // Unknown std module returns E03006 and keeps session intact.
    match session.eval_input("import std::NoSuchModule") {
        ReplLineOutcome::Error(bag) => {
            let codes: Vec<_> = bag.resolve().iter().map(|d| d.code()).collect();
            assert!(
                codes.contains(&DiagnosticCode::from_static("E03006")),
                "expected E03006 for unknown std module, got {codes:?}"
            );
        }
        other => panic!("expected error for std::NoSuchModule, got {other:?}"),
    }

    // Cyclic module import returns E03001 and keeps session intact.
    ws.write("cyc_a.emet", "import cyc_b\npub fa :: Int\nfa = 1\n");
    ws.write("cyc_b.emet", "import cyc_a\npub fb :: Int\nfb = 2\n");
    match session.eval_input("import cyc_a") {
        ReplLineOutcome::Error(bag) => {
            let codes: Vec<_> = bag.resolve().iter().map(|d| d.code()).collect();
            assert!(
                codes.contains(&DiagnosticCode::from_static("E03001")),
                "expected E03001 for cyclic import, got {codes:?}"
            );
        }
        other => panic!("expected cycle error, got {other:?}"),
    }
    assert_eq!(
        session.eval_input("1 + 2"),
        ReplLineOutcome::Value("3".to_owned())
    );

    // 2. Package directory with emet.toml (`import package::util::{triple}`).
    let pkg_ws = TempWorkspace::new("pkg-import");
    pkg_ws.write(
        "emet.toml",
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    );
    pkg_ws.write("src/main.emet", "pub main :: Int\nmain = 0\n");
    pkg_ws.write(
        "src/util.emet",
        "pub triple :: Int -> Int\ntriple x = x * 3\n",
    );

    let mut pkg_session = ReplSession::new(Some(pkg_ws.path().to_path_buf()));
    assert_eq!(
        pkg_session.eval_input("import package::util::{triple}"),
        ReplLineOutcome::Defined
    );
    assert_eq!(
        pkg_session.eval_input("triple 14"),
        ReplLineOutcome::Value("42".to_owned())
    );
}

#[test]
fn adr0022_i2_repl_multiline_typed_declarations_and_piped_output() {
    // Direct ReplSession API: unmatched signature returns Incomplete; full signature + eq defines.
    let mut session = ReplSession::new(None);
    assert_eq!(
        session.eval_input("f :: Int -> Int"),
        ReplLineOutcome::Incomplete
    );
    assert_eq!(
        session.eval_input("f :: Int -> Int\nf x = x + 1"),
        ReplLineOutcome::Defined
    );
    assert_eq!(
        session.eval_input("f 9"),
        ReplLineOutcome::Value("10".to_owned())
    );

    // Piped REPL: multi-line signature + equation committed on blank line, then single-line expr.
    let piped_input = b"f :: Int -> Int\nf x = x + 1\n\nf 9\n";
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_repl_with_io(
        &[],
        Cursor::new(&piped_input[..]),
        &mut out,
        &mut err,
        false,
    );
    assert_eq!(code, 0);
    assert!(
        err.is_empty(),
        "expected empty stderr, got: {}",
        String::from_utf8_lossy(&err)
    );
    assert_eq!(String::from_utf8_lossy(&out), "10\n");

    // Multi-equation function committed on blank line + multi-line data block + EOF commit.
    let multi_eq_input = b"\
fact :: Int -> Int
fact 0 = 1
fact n = n * fact (n - 1)

data PairBox =
  PairBox Int Int
  | EmptyBox

fact 5
PairBox 1 2
";
    let mut out2 = Vec::new();
    let mut err2 = Vec::new();
    let code2 = run_repl_with_io(
        &[],
        Cursor::new(&multi_eq_input[..]),
        &mut out2,
        &mut err2,
        false,
    );
    assert_eq!(code2, 0);
    assert!(
        err2.is_empty(),
        "expected empty stderr, got: {}",
        String::from_utf8_lossy(&err2)
    );
    assert_eq!(String::from_utf8_lossy(&out2), "120\nPairBox 1 2\n");

    // EOF commits pending declaration block without trailing blank line.
    let eof_decl = b"g :: Int -> Int\ng x = x * 2";
    let mut out3 = Vec::new();
    let mut err3 = Vec::new();
    let code3 = run_repl_with_io(&[], Cursor::new(&eof_decl[..]), &mut out3, &mut err3, false);
    assert_eq!(code3, 0);
    assert!(
        err3.is_empty(),
        "expected empty stderr on EOF commit, got: {}",
        String::from_utf8_lossy(&err3)
    );
    assert!(out3.is_empty());

    // Multi-line `effect`, `class`, and `instance` blocks commit cleanly on blank line.
    let block_input = b"\
class MyTag a where {
  tagOf :: a -> Int
}

instance MyTag Nat where {
  tagOf n = n + 1
}

tagOf 41
";
    let mut out4 = Vec::new();
    let mut err4 = Vec::new();
    let code4 = run_repl_with_io(
        &[],
        Cursor::new(&block_input[..]),
        &mut out4,
        &mut err4,
        false,
    );
    assert_eq!(code4, 0);
    assert!(
        err4.is_empty(),
        "expected empty stderr on class/instance block, got: {}",
        String::from_utf8_lossy(&err4)
    );
    assert_eq!(String::from_utf8_lossy(&out4), "42\n");
}

#[test]
fn adr0022_i3_repl_tab_completion_determinism_and_allow_effect_boundary() {
    let ws = TempWorkspace::new("completion");
    ws.write(
        "helper.emet",
        "pub double :: Int -> Int\ndouble x = x * 2\n",
    );

    let mut session = ReplSession::new(Some(ws.path().to_path_buf()));
    assert_eq!(
        session.eval_input("import helper"),
        ReplLineOutcome::Defined
    );
    assert_eq!(
        session.eval_input("my_add :: Int -> Int\nmy_add x = x + 1"),
        ReplLineOutcome::Defined
    );
    assert_eq!(
        session.eval_input("my_mul :: Int -> Int\nmy_mul x = x * 3"),
        ReplLineOutcome::Defined
    );

    // Session symbols completion is sorted and deduplicated.
    let my_cands = complete_repl_input(&session, "my_");
    assert_eq!(
        my_cands,
        vec!["my_add".to_owned(), "my_mul".to_owned()],
        "expected sorted session completions"
    );

    // Imported qualified symbol completion.
    let helper_cands = complete_repl_input(&session, "helper.d");
    assert!(
        helper_cands.contains(&"helper.double".to_owned()),
        "expected helper.double in {helper_cands:?}"
    );

    // Stdlib module completion.
    let std_cands = complete_repl_input(&session, "import std::L");
    assert_eq!(std_cands, vec!["std::List".to_owned()]);

    // Meta-commands completion only triggers at line start, not mid-expression.
    let meta_cands = complete_repl_input(&session, ":");
    assert_eq!(
        meta_cands,
        vec![
            ":help".to_owned(),
            ":quit".to_owned(),
            ":reset".to_owned(),
            ":type".to_owned(),
        ]
    );
    assert!(complete_repl_input(&session, ":type my_").contains(&"my_add".to_owned()));
    assert!(
        !complete_repl_input(&session, "1 + :").contains(&":type".to_owned()),
        "meta-commands must not be suggested mid-expression"
    );

    // Purity boundary: unauthorized effect produces E04001 and continues session.
    match session.eval_input("Console.print \"blocked\"") {
        ReplLineOutcome::Error(bag) => {
            let codes: Vec<_> = bag.resolve().iter().map(|d| d.code()).collect();
            assert!(
                codes.contains(&DiagnosticCode::from_static("E04001")),
                "expected E04001 for unauthorized Console.print, got {codes:?}"
            );
        }
        other => panic!("expected E04001 error, got {other:?}"),
    }
    assert_eq!(
        session.eval_input("1 + 2"),
        ReplLineOutcome::Value("3".to_owned())
    );

    // `--allow-effect Console`: Console.print succeeds while File.read still fails E04001.
    let eff_input = b"Console.print \"hello\"\nFile.read \"secret.txt\"\n1 + 2\n";
    let mut eff_out = Vec::new();
    let mut eff_err = Vec::new();
    let eff_code = run_repl_with_io(
        &["--allow-effect".to_owned(), "Console".to_owned()],
        Cursor::new(&eff_input[..]),
        &mut eff_out,
        &mut eff_err,
        false,
    );
    assert_eq!(eff_code, 0);
    assert_eq!(String::from_utf8_lossy(&eff_out), "hello\n()\n3\n");
    assert!(
        String::from_utf8_lossy(&eff_err).contains("E04001"),
        "expected E04001 for File.read when only Console allowed"
    );
}

#[test]
fn adr0022_i4_runtime_host_handler_console_readline_and_exit_with() {
    // 1. Direct RuntimeHostHandler::perform for Console.readLine with injectable reader.
    let reader = Cursor::new(b"hello\r\nworld\n".to_vec());
    let host = RuntimeHostHandler::new().with_console_reader(reader);

    let line1 = host
        .perform("Console", "readLine", &[Value::Unit])
        .expect("readLine 1");
    assert_eq!(line1, Value::String("hello".to_owned()));

    let line2 = host
        .perform("Console", "readLine", &[Value::Unit])
        .expect("readLine 2");
    assert_eq!(line2, Value::String("world".to_owned()));

    // EOF returns empty string without panicking.
    let eof_line = host
        .perform("Console", "readLine", &[Value::Unit])
        .expect("readLine EOF");
    assert_eq!(eof_line, Value::String(String::new()));

    // 2. Direct RuntimeHostHandler::perform for Exit.exitWith.
    let exit_res = host
        .perform("Exit", "exitWith", &[Value::Int(BigInt::from_i64(42))])
        .expect("Exit.exitWith must not return unsupported host effect");
    assert_eq!(exit_res, Value::Unit);
    assert_eq!(host.exit_code(), Some(42));

    // 3. End-to-end evaluation with Console.readLine.
    let read_src = "\
import std::Console

main :: Unit -> <Console> String
main () = Console.readLine ()
";
    let read_host =
        RuntimeHostHandler::new().with_console_reader(Cursor::new(b"emet-input\n".to_vec()));
    let eval_read = compile_and_eval_with_host(
        "readline.emet",
        read_src,
        "main",
        vec![Value::Unit],
        &EvalConfig::default(),
        &read_host,
    )
    .expect("eval Console.readLine");
    assert_eq!(eval_read.value, Value::String("emet-input".to_owned()));

    // 4. End-to-end evaluation with Exit.exitWith stops before subsequent effects and propagates exit_code.
    let exit_src = "\
import std::Exit
import std::File

main :: Unit -> <Exit, File> String
main () = case Exit.exitWith 42 of {
  () -> File.read \"must_not_run.txt\"
}
";
    let exit_host = RuntimeHostHandler::new();
    let outcome = compile_and_eval_outcome(
        "exit.emet",
        exit_src,
        "main",
        vec![Value::Unit],
        &EvalConfig::default(),
        Some(&exit_host),
    )
    .expect("Exit.exitWith returns structured exit outcome without calling process::exit");
    assert_eq!(outcome.exit_code, Some(42));
    assert_eq!(exit_host.exit_code(), Some(42));
}

#[test]
fn adr0022_a1_cli_repl_option_parsing_and_meta_commands() {
    // Help includes --import-root and --allow-effect.
    let (h_code, h_out, h_err) = run_cli_captured(&["repl", "--help"]);
    assert_eq!(h_code, 0);
    assert!(h_err.is_empty());
    assert!(h_out.contains("--import-root"));
    assert!(h_out.contains("--allow-effect"));

    // Missing value for --allow-effect -> exit 2.
    let (m_code, m_out, m_err) = run_cli_captured(&["repl", "--allow-effect"]);
    assert_eq!(m_code, 2);
    assert!(m_out.is_empty());
    assert!(!m_err.is_empty());

    // Nonexistent --import-root -> exit 2.
    let (d_code, d_out, d_err) =
        run_cli_captured(&["repl", "--import-root", "/nonexistent_emet_repl_dir_xyz"]);
    assert_eq!(d_code, 2);
    assert!(d_out.is_empty());
    assert!(!d_err.is_empty());

    // Meta-commands: :type, :help, :reset, :quit.
    let ws = TempWorkspace::new("meta");
    ws.write(
        "helper.emet",
        "pub double :: Int -> Int\ndouble x = x * 2\n",
    );
    let args = vec![
        "--import-root".to_owned(),
        ws.path().to_str().expect("utf8").to_owned(),
        "--allow-effect".to_owned(),
        "Exit".to_owned(),
    ];
    let script = b"\
import helper
inc :: Int -> Int
inc x = x + 1

:type helper.double
:type inc 5
:help
:reset
inc 5
:quit
1 + 2
";
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_repl_with_io(&args, Cursor::new(&script[..]), &mut out, &mut err, false);
    assert_eq!(code, 0);
    let out_str = String::from_utf8_lossy(&out);
    let err_str = String::from_utf8_lossy(&err);
    assert!(
        out_str.contains("helper.double :: (Int -> Int)")
            || out_str.contains("helper.double :: Int -> Int"),
        "expected :type output for helper.double, got: {out_str}"
    );
    assert!(
        out_str.contains("inc 5 :: Int"),
        "expected :type output for inc 5, got: {out_str}"
    );
    assert!(
        out_str.contains(":type") && out_str.contains(":reset") && out_str.contains(":quit"),
        "expected :help output in stdout, got: {out_str}"
    );
    assert!(
        !out_str.contains("3\n"),
        ":quit must stop loop before evaluating `1 + 2`, got: {out_str}"
    );
    assert!(
        err_str.contains("E02102") || err_str.contains("unbound"),
        "expected unbound error for `inc 5` after :reset, got: {err_str}"
    );

    // Exit.exitWith inside REPL propagates exit code cleanly when Exit is allowed.
    let exit_args = vec!["--allow-effect".to_owned(), "Exit".to_owned()];
    let mut exit_out = Vec::new();
    let mut exit_err = Vec::new();
    let exit_code = run_repl_with_io(
        &exit_args,
        Cursor::new(b"Exit.exitWith 7\n1 + 2\n"),
        &mut exit_out,
        &mut exit_err,
        false,
    );
    assert_eq!(exit_code, 7);
    assert!(
        exit_out.is_empty(),
        "subsequent expr must not evaluate after Exit.exitWith"
    );
}

#[test]
fn adr0022_a2_tty_completion_loop_abstraction_and_stdio_separation() {
    // Simulate interactive TTY raw input:
    // 1. Define `my_helper :: Unit -> Int\nmy_helper () = 42\n\n`
    // 2. Type `my_h\t()\n` -> Tab completes `my_helper`, evaluates `my_helper ()` -> `=> 42`
    // 3. Type `:\t` -> lists `:help :quit :reset :type` on stderr only, then `q\n` -> `:quit`
    let raw_bytes = b"my_helper :: Unit -> Int\nmy_helper () = 42\n\nmy_h\t()\n:\tq\n";
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_repl_raw_with_io(&[], &raw_bytes[..], &mut out, &mut err);
    assert_eq!(code, 0);

    let out_str = String::from_utf8_lossy(&out);
    let err_str = String::from_utf8_lossy(&err);

    assert_eq!(
        out_str, "=> 42\n",
        "stdout must only contain evaluated value, got: {out_str}"
    );
    assert!(
        err_str.contains("emet> ") && err_str.contains("....> "),
        "stderr must contain interactive prompts, got: {err_str}"
    );
    assert!(
        err_str.contains(":help") && err_str.contains(":quit") && err_str.contains(":type"),
        "stderr must display ambiguous Tab completion candidates, got: {err_str}"
    );
}

#[test]
fn adr0022_a3_all_builtin_host_effects_covered_by_runtime_host_handler() {
    let tmp = TempWorkspace::new("all-host-ops");
    let host = RuntimeHostHandler::with_sandbox_root(tmp.path().to_path_buf())
        .with_console_reader(Cursor::new(b"ok\n".to_vec()));

    let mut covered = BTreeSet::new();
    for spec in BUILTIN_HOST_OPS {
        let dummy_args: Vec<Value> = spec
            .args
            .iter()
            .map(|ty| match *ty {
                "Unit" => Value::Unit,
                "String" => Value::String("__adr0022_probe__".to_owned()),
                "Int" => Value::Int(BigInt::from_i64(0)),
                "ListString" => Value::List(Vec::new()),
                "Bytes" => Value::Data {
                    type_name: "Bytes".to_owned(),
                    ctor_name: "Bytes".to_owned(),
                    type_module: None,
                    fields: vec![Value::List(Vec::new())],
                    field_names: None,
                },
                other => panic!("unexpected arg type in BUILTIN_HOST_OPS: {other}"),
            })
            .collect();

        if let Err(diag) = host.perform(spec.effect, spec.op, &dummy_args) {
            assert!(
                !diag.message().contains("unsupported host effect"),
                "RuntimeHostHandler must implement {}.{}: {}",
                spec.effect,
                spec.op,
                diag.message()
            );
        }
        covered.insert((spec.effect, spec.op));
    }

    assert_eq!(covered.len(), BUILTIN_HOST_OPS.len());
}
