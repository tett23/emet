//! Emet ADR 0099: `where` equation exhaustiveness grouping and `Read Int` instance.

use std::fs;
use std::path::{Path, PathBuf};

use emet::compiler::mcore_ir::emit_mcore_ir_artifacts;
use emet::compiler::{BuildConfig, CompileBoundary, compile_and_run_compiled};
use emet::diagnostic::{DiagnosticBag, Severity};
use emet::eval::{EvalConfig, Value, compile_and_eval};
use emet::numeric::BigInt;
use emet::syntax::parse_module;
use emet::typesys::check_module_with_artifacts;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

fn check_diagnostics(file: &str, src: &str) -> DiagnosticBag {
    let mut bag = DiagnosticBag::new();
    if let Some(module) = parse_module(file, src, &mut bag) {
        let _ = check_module_with_artifacts(file, src, &module, &mut bag);
    }
    bag
}

fn diag_codes(bag: &DiagnosticBag, severity: Severity) -> Vec<String> {
    bag.resolve()
        .iter()
        .filter(|d| d.severity() == severity)
        .map(|d| d.code().as_str().to_owned())
        .collect()
}

fn maybe_int(v: Option<i64>) -> Value {
    match v {
        Some(n) => Value::Data {
            type_name: "Maybe".to_owned(),
            ctor_name: "Just".to_owned(),
            type_module: None,
            fields: vec![Value::Int(BigInt::from_i64(n))],
            field_names: None,
        },
        None => Value::Data {
            type_name: "Maybe".to_owned(),
            ctor_name: "Nothing".to_owned(),
            type_module: None,
            fields: Vec::new(),
            field_names: None,
        },
    }
}

fn collect_emet_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read_dir {}: {e}", dir.display()))
        .map(|e| e.expect("dir entry").path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            collect_emet_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "emet") {
            out.push(path);
        }
    }
}

fn stdlib_module_name(stdlib_root: &Path, file: &Path) -> String {
    let rel = file
        .strip_prefix(stdlib_root)
        .expect("under stdlib")
        .to_string_lossy()
        .replace('\\', "/");
    rel.strip_suffix(".emet").unwrap_or(&rel).replace('/', ".")
}

#[test]
fn adr0099_i1_where_multi_equation_exhaustiveness() {
    let ok_src = "\
lenList :: List Int -> Int
lenList xs = go 0 xs
  where {
    go :: Int -> List Int -> Int
    go n [] = n
    go n (_ : rest) = go (n + 1) rest
  }

sumMaybe :: Maybe Int -> Int
sumMaybe m = unwrap m
  where {
    unwrap :: Maybe Int -> Int
    unwrap Nothing = 0
    unwrap (Just x) = x
  }

main :: Int
main = lenList [10, 20, 30] + sumMaybe (Just 4) + sumMaybe Nothing
";
    let ok_bag = check_diagnostics("adr0099_i1_ok.emet", ok_src);
    assert!(
        !ok_bag.has_errors(false),
        "expected no errors, got: {:?}",
        ok_bag.resolve()
    );
    assert!(
        diag_codes(&ok_bag, Severity::Warning).is_empty(),
        "expected no warnings, got: {:?}",
        ok_bag.resolve()
    );

    let eval_res = compile_and_eval(
        "adr0099_i1_ok.emet",
        ok_src,
        "main",
        vec![],
        &EvalConfig::default(),
    )
    .expect("eval where multi-equation");
    assert_eq!(eval_res.value, Value::Int(BigInt::from_i64(7)));

    let vm_res = compile_and_run_compiled(
        "adr0099_i1_ok.emet",
        ok_src,
        "main",
        vec![],
        &EvalConfig::default(),
        &BuildConfig::default(),
    )
    .expect("mSSA compile and run where multi-equation");
    assert_eq!(vm_res.value, Value::Int(BigInt::from_i64(7)));

    let missing_src = "\
badLen :: List Int -> Int
badLen xs = go 0 xs
  where {
    go n [] = n
  }
";
    let missing_bag = check_diagnostics("adr0099_i1_missing.emet", missing_src);
    let missing_errs = diag_codes(&missing_bag, Severity::Error);
    assert!(
        missing_errs.contains(&"E02103".to_owned()),
        "expected E02103 for missing `where` equation branch, got: {:?}",
        missing_bag.resolve()
    );

    let dup_src = "\
dupWhere :: Int -> Int
dupWhere x = f x
  where {
    f 0 = 1
    f 0 = 2
  }
";
    let dup_bag = check_diagnostics("adr0099_i1_dup.emet", dup_src);
    let dup_warns = diag_codes(&dup_bag, Severity::Warning);
    assert!(
        dup_warns.contains(&"E07100".to_owned()),
        "expected E07100 for redundant `where` equation branch, got: {:?}",
        dup_bag.resolve()
    );
}

#[test]
fn adr0099_i2_read_int_instance_eval_and_compile() {
    let src = "\
import std::Read

parseViaRead :: String -> Maybe Int
parseViaRead s = Read.read s

main :: (Maybe Int, Maybe Int, Maybe Int, Maybe Int, Maybe Int, Maybe Int, Maybe Int, Maybe Int, Maybe Int, Maybe Int, Maybe Int, Maybe Int, Maybe Int, Maybe Int)
main = (
  Read.readInt \"0\",
  Read.readInt \"42\",
  Read.readInt \"-42\",
  Read.readInt \"\",
  Read.readInt \"abc\",
  Read.readInt \"42abc\",
  Read.readInt \"-\",
  parseViaRead \"0\",
  parseViaRead \"42\",
  parseViaRead \"-42\",
  parseViaRead \"\",
  parseViaRead \"abc\",
  parseViaRead \"42abc\",
  parseViaRead \"-\"
)
";
    let mut bag = DiagnosticBag::new();
    let module = parse_module("adr0099_i2.emet", src, &mut bag).expect("parse adr0099_i2");
    assert!(!bag.has_errors(false), "parse errors: {:?}", bag.resolve());

    let _ = check_module_with_artifacts("adr0099_i2.emet", src, &module, &mut bag);
    assert!(
        !bag.has_errors(false),
        "typecheck errors: {:?}",
        bag.resolve()
    );

    let expected = Value::Tuple(vec![
        maybe_int(Some(0)),
        maybe_int(Some(42)),
        maybe_int(Some(-42)),
        maybe_int(None),
        maybe_int(None),
        maybe_int(None),
        maybe_int(None),
        maybe_int(Some(0)),
        maybe_int(Some(42)),
        maybe_int(Some(-42)),
        maybe_int(None),
        maybe_int(None),
        maybe_int(None),
        maybe_int(None),
    ]);

    let eval_res = compile_and_eval(
        "adr0099_i2.emet",
        src,
        "main",
        vec![],
        &EvalConfig::default(),
    )
    .expect("eval Read.readInt and Read.read");
    assert_eq!(eval_res.value, expected);

    let mcor = emit_mcore_ir_artifacts("adr0099_i2.emet", src, &module, &BuildConfig::default())
        .expect("MCOR compile Read.readInt and Read.read");
    assert!(!mcor.binary.is_empty(), "MCOR binary must be non-empty");

    let vm_res = compile_and_run_compiled(
        "adr0099_i2.emet",
        src,
        "main",
        vec![],
        &EvalConfig::default(),
        &BuildConfig::default(),
    )
    .expect("mSSA VM execution for Read.readInt and Read.read");
    assert_eq!(vm_res.value, expected);
}

#[test]
fn adr0099_i3_all_stdlib_files_compile() {
    let stdlib_root = repo_root().join("stdlib");
    let mut files = Vec::new();
    collect_emet_files(&stdlib_root, &mut files);
    assert_eq!(
        files.len(),
        91,
        "expected 91 stdlib .emet files, found {}",
        files.len()
    );

    let mut failures = Vec::new();
    for path in &files {
        let rel = path
            .strip_prefix(repo_root())
            .expect("under repo")
            .to_string_lossy()
            .replace('\\', "/");
        let src =
            fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        let mut bag = DiagnosticBag::new();
        let Some(module) = parse_module(&rel, &src, &mut bag) else {
            failures.push(format!("{rel}: parse failed: {:?}", bag.resolve()));
            continue;
        };
        if bag.has_errors(false) {
            failures.push(format!("{rel}: parse errors: {:?}", bag.resolve()));
            continue;
        }
        let cfg = BuildConfig {
            boundary: CompileBoundary::StdlibSelf {
                self_module: stdlib_module_name(&stdlib_root, path),
            },
            ..BuildConfig::default()
        };
        match emit_mcore_ir_artifacts(&rel, &src, &module, &cfg) {
            Ok(art) => {
                if art.binary.is_empty() {
                    failures.push(format!("{rel}: emitted empty MCOR binary"));
                }
            }
            // `Ratio.add` and the like use the operators on `Rat`, which compiled code rejects
            // (Emet ADR 0144).
            Err(err_bag)
                if rel == "stdlib/Ratio.emet"
                    && err_bag
                        .resolve()
                        .iter()
                        .all(|d| d.code().as_str() == "E09002") => {}
            // `Num.subtract` and `Integral.lcm` use operators on a type variable. A program
            // compiles a copy for each type (Emet ADR 0156).
            Err(err_bag)
                if ["stdlib/Num.emet", "stdlib/Integral.emet"].contains(&rel.as_str())
                    && err_bag.resolve().iter().all(|d| {
                        d.code().as_str() == "E09008"
                            && ["`subtract`", "`lcm`"]
                                .iter()
                                .any(|name| d.message().contains(name))
                    }) => {}
            Err(err_bag) => {
                failures.push(format!(
                    "{rel}: MCOR compile failed: {:?}",
                    err_bag.resolve()
                ));
            }
        }
    }

    assert!(
        failures.is_empty(),
        "stdlib compilation failures ({}/{}):\n{}",
        failures.len(),
        files.len(),
        failures.join("\n")
    );
}
