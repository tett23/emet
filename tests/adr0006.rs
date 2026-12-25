use std::collections::BTreeSet;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use emet::compiler::{
    BuildConfig, TargetTriple, compile_and_run_compiled, compile_module_to_artifacts,
};
use emet::diagnostic::{DiagnosticBag, DiagnosticCode, SourceMap};
use emet::eval::{AssumeMode, EvalConfig, Value, compile_and_eval};
use emet::explain::DiagnosticRegistry;
use emet::fmt::{format_source, run_fmt_cli_with_stdin};
use emet::json::{JsonValue, parse_json, render_json};
use emet::lint::lint_source;
use emet::lsp::{LspServer, recover_parsed_prefix, run_lsp_with_io};
use emet::numeric::{BigInt, BigNat, BigRat, Unmetered};
use emet::repl::run_repl_with_io;
use emet::run_cli;
use emet::syntax::parse_module;

fn unique_temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!(
        "emet_adr0006_{label}_{}_{nanos}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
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

fn first_error_code(bag: &DiagnosticBag) -> Option<DiagnosticCode> {
    bag.resolve().into_iter().next().map(|d| d.code())
}

#[test]
fn adr0006_i1_tree_evaluator_and_compiled_output_match_in_differential_tests() {
    let cases: &[(&str, &str, Vec<Value>)] = &[
        (
            "arith_exact",
            "\
calc :: Int -> Int -> Rat
calc a b = (a + b) * (a - b) / 2

main :: Rat
main = calc 7 3
",
            vec![],
        ),
        (
            "mutual_tail_rec",
            "\
isEven :: Int -> Bool
isEven 0 = True
isEven n = isOdd (n - 1)

isOdd :: Int -> Bool
isOdd 0 = False
isOdd n = isEven (n - 1)

main :: Bool
main = isEven 12000
",
            vec![],
        ),
        (
            "adt_and_where",
            "\
data Expr = Lit Int | Add Expr Expr | Mul Expr Expr

evalExpr :: Expr -> Int
evalExpr e = case e of {
  Lit n -> n
  Add a b -> evalExpr a + evalExpr b
  Mul a b -> evalExpr a * evalExpr b
}

main :: Int
main = evalExpr (Add (Lit 10) (Mul (Lit 3) (Lit factor)))
  where {
    factor = 4
  }
",
            vec![],
        ),
        (
            "guards_and_ternary",
            "\
classify :: Int -> Int
classify n
  | n < 0 = -1
  | n == 0 = 0
  | otherwise = (n > 10 ? 2 : 1)

main :: (Int, Int, Int)
main = (classify (-5), classify 0, classify 42)
",
            vec![],
        ),
    ];

    let eval_cfg = EvalConfig::default();
    let build_cfg = BuildConfig::default();

    for (name, src, args) in cases {
        let eval_res = compile_and_eval(
            &format!("{name}.emet"),
            src,
            "main",
            args.clone(),
            &eval_cfg,
        )
        .unwrap_or_else(|e| panic!("eval failed for {name}: {:?}", e.resolve()));
        let comp_res = compile_and_run_compiled(
            &format!("{name}.emet"),
            src,
            "main",
            args.clone(),
            &eval_cfg,
            &build_cfg,
        )
        .unwrap_or_else(|e| panic!("compiled run failed for {name}: {:?}", e.resolve()));

        assert_eq!(
            comp_res.value, eval_res.value,
            "differential value mismatch on case `{name}`"
        );
    }

    // Boundary: runtime error parity (division by zero E04103, cycle E04102, assume E04106).
    let div_zero_src = "\
badDiv :: Int -> Rat
badDiv x = 10 / x

main :: Rat
main = badDiv 0
";
    let eval_err = compile_and_eval("div0.emet", div_zero_src, "main", vec![], &eval_cfg)
        .expect_err("eval should fail with E04103");
    let comp_err = compile_and_run_compiled(
        "div0.emet",
        div_zero_src,
        "main",
        vec![],
        &eval_cfg,
        &build_cfg,
    )
    .expect_err("compiled should fail with E04103");
    assert_eq!(
        first_error_code(&comp_err),
        Some(DiagnosticCode::from_static("E04103"))
    );
    assert_eq!(first_error_code(&comp_err), first_error_code(&eval_err));

    // `x = x + 1` is `E02126` before the run (Emet ADR 0135); the cycle
    // through the body of `g` is left to the run-time check.
    let cycle_src = "\
loopVal :: Int
loopVal = x
  where {
    x = g 1
    g n = x + n
  }
";
    let eval_cycle = compile_and_eval("cycle.emet", cycle_src, "loopVal", vec![], &eval_cfg)
        .expect_err("eval should detect cycle E04102");
    let comp_cycle = compile_and_run_compiled(
        "cycle.emet",
        cycle_src,
        "loopVal",
        vec![],
        &eval_cfg,
        &build_cfg,
    )
    .expect_err("compiled should detect cycle E04102");
    assert_eq!(
        first_error_code(&comp_cycle),
        Some(DiagnosticCode::from_static("E04102"))
    );
    assert_eq!(first_error_code(&comp_cycle), first_error_code(&eval_cycle));

    let assume_src = "\
posOnly :: Int -> Int
posOnly x = assume (x > 0) in x

main :: Int
main = posOnly (-1)
";
    let check_cfg = EvalConfig {
        assume_mode: AssumeMode::Check,
        ..EvalConfig::default()
    };
    let eval_assume = compile_and_eval("assume.emet", assume_src, "main", vec![], &check_cfg)
        .expect_err("eval should fail assume E04106");
    let comp_assume = compile_and_run_compiled(
        "assume.emet",
        assume_src,
        "main",
        vec![],
        &check_cfg,
        &build_cfg,
    )
    .expect_err("compiled should fail assume E04106");
    assert_eq!(
        first_error_code(&comp_assume),
        Some(DiagnosticCode::from_static("E04106"))
    );
    assert_eq!(
        first_error_code(&comp_assume),
        first_error_code(&eval_assume)
    );

    // Boundary: step limit (E04100) and non-tail depth limit (E04101) parity.
    let non_tail_src = "\
sumNonTail :: Int -> Int
sumNonTail 0 = 0
sumNonTail n = 1 + sumNonTail (n - 1)

main :: Int
main = sumNonTail 25
";
    let shallow_cfg = EvalConfig {
        max_non_tail_depth: 5,
        ..EvalConfig::default()
    };
    let eval_depth = compile_and_eval("depth.emet", non_tail_src, "main", vec![], &shallow_cfg)
        .expect_err("eval should hit E04101");
    let comp_depth = compile_and_run_compiled(
        "depth.emet",
        non_tail_src,
        "main",
        vec![],
        &shallow_cfg,
        &build_cfg,
    )
    .expect_err("compiled should hit E04101");
    assert_eq!(
        first_error_code(&comp_depth),
        Some(DiagnosticCode::from_static("E04101"))
    );
    assert_eq!(first_error_code(&comp_depth), first_error_code(&eval_depth));

    let step_cfg = EvalConfig {
        step_limit: 5,
        ..EvalConfig::default()
    };
    let eval_step = compile_and_eval("step.emet", non_tail_src, "main", vec![], &step_cfg)
        .expect_err("eval should hit E04100");
    let comp_step = compile_and_run_compiled(
        "step.emet",
        non_tail_src,
        "main",
        vec![],
        &step_cfg,
        &build_cfg,
    )
    .expect_err("compiled should hit E04100");
    assert_eq!(
        first_error_code(&comp_step),
        Some(DiagnosticCode::from_static("E04100"))
    );
    assert_eq!(first_error_code(&comp_step), first_error_code(&eval_step));
}

/// `Nat` widens to `Int` and `Rat` inside other types too. A pattern compares the numbers, and
/// the evaluator and the mSSA VM return the same value.
#[test]
fn adr0006_i1_widened_numbers_inside_values() {
    let decls = "\
data P = P Int Rat
data Box a = Box a
data Rec a = Rec { count :: Int, item :: List a }

nats :: Maybe (List Nat)
nats = Just [3, 4]

rat :: Maybe Rat
rat = Just 3

isThree :: Rat -> Int
isThree 3.0 = 1
isThree _ = 0
";
    let run = |ty: &str, expr: &str| {
        let src = format!("{decls}\npub main :: {ty}\nmain = {expr}\n");
        let config = EvalConfig::default();
        let tree = compile_and_eval("main.emet", &src, "main", vec![], &config)
            .unwrap_or_else(|bag| panic!("{:?}\n{src}", bag.resolve()));
        let vm = compile_and_run_compiled(
            "main.emet",
            &src,
            "main",
            vec![],
            &config,
            &BuildConfig::default(),
        )
        .unwrap_or_else(|bag| panic!("{:?}\n{src}", bag.resolve()));
        assert_eq!(tree.value, vm.value, "{expr} :: {ty}");
        tree.value
    };
    let int = |n| Value::Int(BigInt::from_i64(n));
    let rat = |n| Value::Rat(BigRat::from_int(BigInt::from_i64(n)));
    for (ty, expr, expected) in [
        ("Maybe Int", "Just 3", vec![int(3)]),
        ("Maybe Rat", "rat", vec![rat(3)]),
        (
            "Maybe (List Rat)",
            "nats",
            vec![Value::List(vec![rat(3), rat(4)])],
        ),
        ("Either Int Rat", "Right 3", vec![rat(3)]),
        ("P", "P 3 4", vec![int(3), rat(4)]),
        ("Box Rat", "Box 3", vec![rat(3)]),
        (
            "Rec Rat",
            "Rec { count = 3, item = [4] }",
            vec![int(3), Value::List(vec![rat(4)])],
        ),
    ] {
        let Value::Data { fields, .. } = run(ty, expr) else {
            panic!("{expr} :: {ty} is no constructor");
        };
        assert_eq!(fields, expected, "{expr} :: {ty}");
    }
    for expr in [
        "isThree 3",
        "isThree (6 / 2)",
        "case rat of { Just 3.0 -> 1; _ -> 0 }",
        "case P 3 (6 / 2) of { P 3 3 -> 1; _ -> 0 }",
        "case P 3 (0 - 3) of { P 3 (-3.0) -> 1; _ -> 0 }",
        "case P 3 (-6 / 2) of { P 3 (-3) -> 1; _ -> 0 }",
    ] {
        assert_eq!(run("Int", expr), int(1), "{expr}");
    }
}

#[test]
fn adr0006_i2_emet_fmt_preserves_comments_and_semantics_and_is_idempotent() {
    let messy = "\u{FEFF}\
-- Leading module comment\r\n\
data   Boxed  a  =  Boxed   a  \r\n\
\r\n\
\r\n\
-- Function comment\r\n\
addOne ::  Int  ->  < Console , File >  Int  \r\n\
addOne   x  =  x  +  1  -- trailing comment\r\n\
  where {\r\n\
      unusedHelper  =  0\r\n\
  }\r\n";

    let formatted1 = format_source("sample.emet", messy).expect("first fmt succeeds");
    let formatted2 = format_source("sample.emet", &formatted1).expect("second fmt succeeds");

    // Idempotent byte-for-byte.
    assert_eq!(formatted1, formatted2, "emet fmt must be idempotent");
    // BOM and CR stripped, trailing spaces removed.
    assert!(!formatted1.starts_with('\u{FEFF}'));
    assert!(!formatted1.contains('\r'));
    for line in formatted1.lines() {
        assert!(!line.ends_with(' ') && !line.ends_with('\t'));
    }
    // Comments and intentional blank line preserved, multiple blank lines collapsed to 1.
    assert!(formatted1.contains("-- Leading module comment"));
    assert!(formatted1.contains("-- Function comment"));
    assert!(formatted1.contains("-- trailing comment"));
    assert!(!formatted1.contains("\n\n\n"));
    // Effect row sorted deterministically (<Console, File>).
    assert!(formatted1.contains("<Console, File>"));
    // 2-space indentation inside where block.
    assert!(formatted1.contains("  where {\n    unusedHelper = 0\n  }"));

    // AST invariance between normalized original and formatted output.
    let normalized = messy.trim_start_matches('\u{FEFF}').replace("\r\n", "\n");
    let mut bag_orig = DiagnosticBag::new();
    let ast_orig = parse_module("orig.emet", &normalized, &mut bag_orig).expect("orig parses");
    let mut bag_fmt = DiagnosticBag::new();
    let ast_fmt = parse_module("fmt.emet", &formatted1, &mut bag_fmt).expect("fmt parses");
    assert_eq!(ast_orig, ast_fmt, "AST must remain identical after fmt");

    // CLI `--check` behavior on unformatted vs formatted file without writing code to stdout.
    let dir = unique_temp_dir("fmt");
    let file_path = dir.join("Sample.emet");
    fs::write(&file_path, &normalized).expect("write unformatted file");
    let path_str = file_path.to_str().expect("utf8 path");

    let (check_fail_code, check_fail_out, check_fail_err) =
        run_cli_captured(&["fmt", "--check", path_str]);
    assert_eq!(check_fail_code, 1);
    assert!(
        check_fail_out.is_empty(),
        "fmt --check must not write code to stdout, got: {check_fail_out}"
    );
    assert!(!check_fail_err.is_empty());
    // File must remain untouched by --check.
    assert_eq!(
        fs::read_to_string(&file_path).expect("read back"),
        normalized
    );

    // Format in place, then re-run --check.
    let (fmt_code, fmt_out, fmt_err) = run_cli_captured(&["fmt", path_str]);
    assert_eq!(fmt_code, 0, "fmt stderr: {fmt_err}");
    assert!(fmt_out.is_empty());
    let (check_ok_code, check_ok_out, _) = run_cli_captured(&["fmt", "--check", path_str]);
    assert_eq!(check_ok_code, 0);
    assert!(check_ok_out.is_empty());

    // Syntax error file must not be overwritten and returns exit 1.
    let broken_path = dir.join("Broken.emet");
    let broken_src = "f :: Int -> Int\nf x = (\n";
    fs::write(&broken_path, broken_src).expect("write broken");
    let (broken_code, broken_out, broken_err) =
        run_cli_captured(&["fmt", broken_path.to_str().expect("utf8")]);
    assert_eq!(broken_code, 1);
    assert!(broken_out.is_empty());
    assert!(!broken_err.is_empty());
    assert_eq!(fs::read_to_string(&broken_path).expect("read"), broken_src);

    // `emet fmt -` reads stdin and writes formatted code to stdout.
    let mut stdin_out = Vec::new();
    let mut stdin_err = Vec::new();
    let stdin_code = run_fmt_cli_with_stdin(
        &["-".to_owned()],
        Cursor::new(b"id :: Int -> Int\nid   x =   x\n" as &[u8]),
        &mut stdin_out,
        &mut stdin_err,
    );
    assert_eq!(stdin_code, 0);
    assert_eq!(
        String::from_utf8_lossy(&stdin_out),
        "id :: Int -> Int\nid x = x\n"
    );
    assert!(stdin_err.is_empty());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0006_i3_all_cli_subcommands_enforce_exit_codes_and_stream_separation() {
    // Unknown subcommand -> stderr + exit 2, stdout empty.
    let (code, out, err) = run_cli_captured(&["unknown-subcommand"]);
    assert_eq!(code, 2);
    assert!(out.is_empty());
    assert!(!err.is_empty());

    // Unknown global option -> stderr + exit 2, stdout empty.
    let (code, out, err) = run_cli_captured(&["--no-such-flag"]);
    assert_eq!(code, 2);
    assert!(out.is_empty());
    assert!(!err.is_empty());

    // Unknown option per subcommand -> stderr + exit 2, stdout empty.
    for sub in ["build", "test", "repl", "lint", "fmt", "lsp", "explain"] {
        let (c, o, e) = run_cli_captured(&[sub, "--definitely-invalid-flag"]);
        assert_eq!(c, 2, "subcommand {sub} must exit 2 on unknown flag");
        assert!(o.is_empty(), "subcommand {sub} stdout must be empty");
        assert!(!e.is_empty(), "subcommand {sub} stderr must explain error");
    }

    // `emet explain` with unknown code -> exit 2, stderr non-empty.
    let (code, out, err) = run_cli_captured(&["explain", "E99999"]);
    assert_eq!(code, 2);
    assert!(out.is_empty());
    assert!(err.contains("E99999"));

    // `emet repl` pure-effect sandbox restriction: unhandled non-pure effect reports error
    // on stderr and continues evaluating subsequent valid expressions to stdout!
    let repl_input = b"perform File.read \"secret.txt\"\n1 + 2\n";
    let mut repl_out = Vec::new();
    let mut repl_err = Vec::new();
    let repl_code = run_repl_with_io(
        &[],
        Cursor::new(&repl_input[..]),
        &mut repl_out,
        &mut repl_err,
        false,
    );
    assert_eq!(repl_code, 0);
    let repl_stdout = String::from_utf8_lossy(&repl_out);
    let repl_stderr = String::from_utf8_lossy(&repl_err);
    assert_eq!(repl_stdout, "3\n");
    assert!(
        repl_stderr.contains("E04001") || repl_stderr.contains("error"),
        "expected pure-effect restriction diagnostic on stderr, got: {repl_stderr}"
    );

    // Terminal mode emits `emet> ` and `....> ` prompts to stderr and `=> ` to stdout.
    let tty_input = b"(1 +\n2)\n";
    let mut tty_out = Vec::new();
    let mut tty_err = Vec::new();
    let tty_code = run_repl_with_io(
        &[],
        Cursor::new(&tty_input[..]),
        &mut tty_out,
        &mut tty_err,
        true,
    );
    assert_eq!(tty_code, 0);
    let tty_stdout = String::from_utf8_lossy(&tty_out);
    let tty_stderr = String::from_utf8_lossy(&tty_err);
    assert!(tty_stdout.contains("=> 3"));
    assert!(tty_stderr.contains("emet> "));
    assert!(tty_stderr.contains("....> "));
}

#[test]
fn adr0006_a1_minimal_compilable_subset_matches_evaluator_and_emits_valid_wasm() {
    let dir = unique_temp_dir("build");
    let src_path = dir.join("Main.emet");
    let wasm_path = dir.join("Main.wasm");
    let src = "\
data ListInt = Nil | Cons Int ListInt

sumList :: ListInt -> Int -> Int
sumList Nil acc = acc
sumList (Cons x xs) acc = sumList xs (acc + x)

main :: Int
main = sumList (Cons 10 (Cons 20 (Cons 12 Nil))) 0
";
    fs::write(&src_path, src).expect("write source");

    let mut parse_bag = DiagnosticBag::new();
    let module = parse_module("Main.emet", src, &mut parse_bag).expect("parse");
    assert!(!parse_bag.has_errors(false));

    let artifacts = compile_module_to_artifacts(
        "Main.emet",
        src,
        &module,
        &BuildConfig {
            target: TargetTriple::Wasm32UnknownUnknown,
            optimize: true,
            tail_call: true,
            ..BuildConfig::default()
        },
    )
    .expect("compile to artifacts");

    assert!(artifacts.wasm.starts_with(b"\0asm\x01\x00\x00\x00"));
    assert!(!artifacts.core.funcs.is_empty());
    assert!(!artifacts.ssa.funcs.is_empty());

    // Differential equivalence check against tree-walking evaluator.
    let eval_res = compile_and_eval("Main.emet", src, "main", vec![], &EvalConfig::default())
        .expect("eval main");
    let comp_res = compile_and_run_compiled(
        "Main.emet",
        src,
        "main",
        vec![],
        &EvalConfig::default(),
        &BuildConfig::default(),
    )
    .expect("compiled main");
    assert_eq!(eval_res.value, Value::Int(BigInt::from_i64(42)));
    assert_eq!(comp_res.value, eval_res.value);

    // Exact Rat & Nat check.
    let rat_src = "\
halfOf :: Nat -> Rat
halfOf n = n / 2

main :: Rat
main = halfOf 5
";
    let eval_rat = compile_and_eval("Rat.emet", rat_src, "main", vec![], &EvalConfig::default())
        .expect("eval rat");
    let comp_rat = compile_and_run_compiled(
        "Rat.emet",
        rat_src,
        "main",
        vec![],
        &EvalConfig::default(),
        &BuildConfig::default(),
    )
    .expect("comp rat");
    assert_eq!(
        eval_rat.value,
        Value::Rat(
            BigRat::new(BigInt::from_i64(5), BigNat::from_u64(2), &mut Unmetered).expect("5/2")
        )
    );
    assert_eq!(comp_rat.value, eval_rat.value);
    assert_eq!(
        BigNat::from_u64(5),
        BigNat::from_decimal("5", &mut Unmetered).expect("nat 5")
    );

    // `emet build` CLI produces wasm file and dumps mCore/mSSA/stats to stderr only.
    let (code, out, err) = run_cli_captured(&[
        "build",
        src_path.to_str().expect("utf8"),
        "-o",
        wasm_path.to_str().expect("utf8"),
        "--target",
        "wasm32-unknown-unknown",
        "--dump-mcore",
        "--dump-mssa",
        "--stats",
    ]);
    assert_eq!(code, 0, "build stderr: {err}");
    assert!(out.is_empty());
    assert!(err.contains("mCore"));
    assert!(err.contains("mSSA"));
    assert!(err.contains("stats"));
    let written = fs::read(&wasm_path).expect("read wasm output");
    assert!(written.starts_with(b"\0asm\x01\x00\x00\x00"));

    // Invalid --emetc path fails with exit 2.
    let (emetc_code, _, emetc_err) = run_cli_captured(&[
        "build",
        src_path.to_str().expect("utf8"),
        "--emetc",
        "/nonexistent/emetc-missing-binary",
    ]);
    assert_eq!(emetc_code, 2);
    assert!(!emetc_err.is_empty());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0006_a2_all_eight_subcommands_parse_args_and_run_repl_lint_lsp_help() {
    // 1. All subcommands appear in global help and `emet help <sub>` matches `emet <sub> --help`.
    let (g_code, g_out, g_err) = run_cli_captured(&["--help"]);
    assert_eq!(g_code, 0);
    assert!(g_err.is_empty());
    for sub in [
        "build", "check", "test", "repl", "lint", "fmt", "lsp", "explain", "help",
    ] {
        assert!(g_out.contains(sub), "global help missing `{sub}`");
        let (h1_c, h1_o, h1_e) = run_cli_captured(&["help", sub]);
        let (h2_c, h2_o, h2_e) = run_cli_captured(&[sub, "--help"]);
        assert_eq!(h1_c, 0);
        assert_eq!(h2_c, 0);
        assert!(h1_e.is_empty());
        assert!(h2_e.is_empty());
        assert_eq!(h1_o, h2_o, "help mismatch for subcommand `{sub}`");
    }

    // 2. `emet lint`: detects unused import (E07101), unused where (E02109), unused pattern var (E07102),
    //    and enforces `--deny warnings` + `--format json`.
    let lint_src = "\
import std::List

f :: Int -> Int
f unusedParam = 1
  where {
    deadLocal = 99
  }
";
    let bag = lint_source("LintSample.emet", lint_src);
    let codes: BTreeSet<String> = bag
        .resolve()
        .iter()
        .map(|d| d.code().as_str().to_owned())
        .collect();
    assert!(codes.contains("E07101"), "expected E07101 in {codes:?}");
    assert!(codes.contains("E02109"), "expected E02109 in {codes:?}");
    assert!(codes.contains("E07102"), "expected E07102 in {codes:?}");

    // Every emitted diagnostic code must be registered in DiagnosticRegistry::builtin().
    let registry = DiagnosticRegistry::builtin();
    for code in &codes {
        let dc = DiagnosticCode::parse(code).expect("valid code");
        assert!(registry.get(dc).is_some(), "missing {code} in explain");
    }

    let dir = unique_temp_dir("lint");
    let lint_file = dir.join("LintSample.emet");
    fs::write(&lint_file, lint_src).expect("write lint sample");
    let lint_path = lint_file.to_str().expect("utf8");

    let (l_ok, l_out, l_err) = run_cli_captured(&["lint", lint_path]);
    assert_eq!(l_ok, 0, "warnings alone exit 0 without --deny warnings");
    assert!(l_out.is_empty());
    assert!(l_err.contains("E07101"));

    let (l_deny, l_deny_out, l_deny_err) =
        run_cli_captured(&["lint", "--deny", "warnings", "--format", "json", lint_path]);
    assert_eq!(l_deny, 1, "--deny warnings exits 1 on warnings");
    assert!(l_deny_out.is_empty());
    for line in l_deny_err.lines() {
        let parsed = parse_json(line).expect("lint json line");
        assert!(parsed.get("code").is_some());
    }

    // 3. `emet lsp`: `parsedPrefix` recovery + JSON-RPC 2.0 initialize, didOpen, documentSymbol,
    //    hover, definition, rename, shutdown, exit.
    let broken_but_prefix = "\
add :: Int -> Int -> Int
add x y = x + y

broken :: Int ->
broken x =
";
    let prefix = recover_parsed_prefix("file:///sample.emet", broken_but_prefix);
    assert!(prefix.syntax_errors.has_errors(false));
    assert!(
        prefix
            .module
            .decls
            .iter()
            .any(|d| matches!(&d.node, emet::syntax::Decl::FunEq(eq) if eq.name == "add")),
        "parsedPrefix must recover valid `add` declaration before syntax error"
    );

    let mut lsp = LspServer::new();
    let init_req = parse_json(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"capabilities":{}}}"#,
    )
    .expect("init json");
    let init_resp = lsp.handle_message(&init_req);
    assert_eq!(init_resp.len(), 1);
    assert!(init_resp[0].get("result").is_some());

    let open_doc = render_json(&JsonValue::Object(vec![
        ("jsonrpc".into(), JsonValue::String("2.0".into())),
        (
            "method".into(),
            JsonValue::String("textDocument/didOpen".into()),
        ),
        (
            "params".into(),
            JsonValue::Object(vec![(
                "textDocument".into(),
                JsonValue::Object(vec![
                    (
                        "uri".into(),
                        JsonValue::String("file:///sample.emet".into()),
                    ),
                    ("languageId".into(), JsonValue::String("emet".into())),
                    ("version".into(), JsonValue::Number("1".into())),
                    ("text".into(), JsonValue::String(broken_but_prefix.into())),
                ]),
            )]),
        ),
    ]));
    let open_msgs = lsp.handle_message(&parse_json(&open_doc).expect("open json"));
    assert!(
        open_msgs
            .iter()
            .any(|m| m.get("method").and_then(JsonValue::as_str)
                == Some("textDocument/publishDiagnostics"))
    );

    let sym_req = parse_json(
        r#"{"jsonrpc":"2.0","id":2,"method":"textDocument/documentSymbol","params":{"textDocument":{"uri":"file:///sample.emet"}}}"#,
    )
    .expect("sym json");
    let sym_resp = lsp.handle_message(&sym_req);
    let syms = sym_resp[0]
        .get("result")
        .and_then(JsonValue::as_array)
        .expect("documentSymbol array");
    assert!(
        syms.iter()
            .any(|s| s.get("name").and_then(JsonValue::as_str) == Some("add"))
    );

    let hover_req = parse_json(
        r#"{"jsonrpc":"2.0","id":3,"method":"textDocument/hover","params":{"textDocument":{"uri":"file:///sample.emet"},"position":{"line":1,"character":0}}}"#,
    )
    .expect("hover json");
    let hover_resp = lsp.handle_message(&hover_req);
    assert!(!hover_resp[0].get("result").expect("hover result").is_null());

    let def_req = parse_json(
        r#"{"jsonrpc":"2.0","id":4,"method":"textDocument/definition","params":{"textDocument":{"uri":"file:///sample.emet"},"position":{"line":1,"character":0}}}"#,
    )
    .expect("def json");
    let def_resp = lsp.handle_message(&def_req);
    assert!(!def_resp[0].get("result").expect("def result").is_null());

    let rename_req = parse_json(
        r#"{"jsonrpc":"2.0","id":5,"method":"textDocument/rename","params":{"textDocument":{"uri":"file:///sample.emet"},"position":{"line":1,"character":0},"newName":"plus"}}"#,
    )
    .expect("rename json");
    let rename_resp = lsp.handle_message(&rename_req);
    assert!(
        rename_resp[0]
            .get("result")
            .and_then(|r| r.get("changes"))
            .is_some()
    );

    // End-to-end JSON-RPC stdio framing with shutdown + exit.
    let init_str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#;
    let shut_str = r#"{"jsonrpc":"2.0","id":2,"method":"shutdown","params":null}"#;
    let exit_str = r#"{"jsonrpc":"2.0","method":"exit"}"#;
    let framed = format!(
        "Content-Length: {}\r\n\r\n{init_str}Content-Length: {}\r\n\r\n{shut_str}Content-Length: {}\r\n\r\n{exit_str}",
        init_str.len(),
        shut_str.len(),
        exit_str.len()
    );
    let mut lsp_out = Vec::new();
    let mut lsp_err = Vec::new();
    let lsp_code = run_lsp_with_io(
        &["--stdio".to_owned()],
        Cursor::new(framed.as_bytes()),
        &mut lsp_out,
        &mut lsp_err,
    );
    assert_eq!(lsp_code, 0);
    assert!(lsp_err.is_empty());
    let lsp_out_str = String::from_utf8_lossy(&lsp_out);
    assert!(lsp_out_str.contains("Content-Length:"));
    assert!(lsp_out_str.contains("documentSymbolProvider"));

    // Unused variable check for SourceMap sanity.
    let _sm = SourceMap::new().with("LintSample.emet", lint_src);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0006_a3_formal_verification_models_and_boundaries_are_traceable() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let lean_path = manifest_dir.join("formal/Termination.lean");
    let tla_path = manifest_dir.join("formal/TestScheduler.tla");
    let doc_path = manifest_dir.join("docs/research/formal-verification-models.md");

    let lean_src = fs::read_to_string(&lean_path).expect("formal/Termination.lean must exist");
    let tla_src = fs::read_to_string(&tla_path).expect("formal/TestScheduler.tla must exist");
    let doc_src = fs::read_to_string(&doc_path)
        .expect("docs/research/formal-verification-models.md must exist");

    // Lean 4 termination model must define Purity lattice, CoreExpr, and termination theorems.
    assert!(lean_src.contains("inductive Purity"));
    assert!(lean_src.contains("TotalPure"));
    assert!(lean_src.contains("PartialPure"));
    assert!(lean_src.contains("theorem"));
    assert!(lean_src.contains("termination"));

    // TLA+ scheduler model must cover LPT scheduling, deterministic ordering, and safety invariants.
    assert!(tla_src.contains("MODULE TestScheduler"));
    assert!(tla_src.contains("TypeInvariant"));
    assert!(tla_src.contains("DeterministicResults"));
    assert!(tla_src.contains("NoLostTests"));

    // Traceability document must connect formal models to compiler and testing modules.
    assert!(doc_src.contains("formal/Termination.lean"));
    assert!(doc_src.contains("formal/TestScheduler.tla"));
    assert!(doc_src.contains("src/compiler/mcore.rs"));
    assert!(doc_src.contains("src/compiler/mssa.rs"));
    assert!(doc_src.contains("src/testing/runner.rs"));
    assert!(doc_src.contains("src/timings.rs"));
}
