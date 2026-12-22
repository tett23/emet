//! Emet ADR 0148: a `True` or `False` pattern is a conditional on the raw
//! `Bool` value, so the tree evaluator, the built-in mSSA VM, the native
//! backend, and wasm32-wasip1 select the same branch.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::compiler::mcore_ir::{
    FrontendAlt, FrontendCoreModule, FrontendExpr, FrontendFunc, FrontendValType,
    MCORE_IR_SCHEMA_VERSION, compile_source_to_mcore_ir,
};
use emet::compiler::{BuildConfig, compile_and_run_compiled};
use emet::diagnostic::DiagnosticBag;
use emet::eval::{EvalConfig, Value, compile_and_eval};

const FILE: &str = "adr0148.emet";

static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

/// The rows of the boundary table that only need Emet: name, source, and the
/// value of `main`.
const ROWS: &[(&str, &str, i64)] = &[
    (
        "function argument",
        "b :: Bool -> Int
b True = 1
b False = 0

pub main :: Int
main = 1000 * b True + 100 * b False + 10 * b (3 == 3) + b (3 == 4)
",
        1010,
    ),
    (
        "False first",
        "b :: Bool -> Int
b False = 0
b True = 1

pub main :: Int
main = 1000 * b True + 100 * b False + 10 * b (3 == 3) + b (3 == 4)
",
        1010,
    ),
    (
        "case",
        "f :: Int -> Int
f x = case x == 3 of {
  True -> 1
  False -> 0
}

pub main :: Int
main = 10 * f 3 + f 4
",
        10,
    ),
    (
        "Bool result",
        "t :: Bool -> Bool
t True = False
t False = True

pub main :: Int
main = 10 * (t (3 == 4) ? 1 : 2) + (t (3 == 3) ? 1 : 2)
",
        12,
    ),
    (
        "tuple",
        "f :: (Bool, Int) -> Int
f (True, n) = n
f (False, n) = 0 - n

pub main :: Int
main = 10 * f (True, 3) + f (False, 4)
",
        26,
    ),
    (
        "constructor field",
        "data W = W Bool Int

f :: W -> Int
f (W True n) = n
f (W False n) = 0 - n

pub main :: Int
main = 10 * f (W True 3) + f (W False 4)
",
        26,
    ),
    (
        "Maybe Bool",
        "f :: Maybe Bool -> Int
f Nothing = 7
f (Just True) = 1
f (Just False) = 2

pub main :: Int
main = 100 * f Nothing + 10 * f (Just True) + f (Just False)
",
        712,
    ),
    (
        "list",
        "f :: List Bool -> Int
f [] = 0
f (True : xs) = 1 + f xs
f (False : xs) = f xs

pub main :: Int
main = 10 * f [True, False, True] + f []
",
        20,
    ),
    (
        "next to another argument",
        "f :: Bool -> Int -> Int
f True 0 = 5
f _ n = n

pub main :: Int
main = 100 * f True 0 + 10 * f False 0 + f True 3
",
        503,
    ),
    (
        "or-pattern",
        "g :: Bool -> Int -> Int
g (True | False) 0 = 5
g _ n = n

pub main :: Int
main = 100 * g True 0 + 10 * g False 0 + g True 3
",
        553,
    ),
    (
        "guard that holds",
        "f :: Bool -> Int -> Int
f True n | n > 0 = 1
f _ _ = 2

pub main :: Int
main = 10 * f True 1 + f False 1
",
        12,
    ),
];

/// A `Bool` field that is an explicit `lazy` thunk (Emet ADR 0134).
const LAZY_ROW: (&str, &str, i64) = (
    "lazy field",
    "f :: Maybe Bool -> Int
f Nothing = 7
f (Just True) = 1
f (Just False) = 2

pub main :: Int
main = 10 * f (Just (lazy (3 == 4))) + f (Just (lazy (3 == 3)))
",
    21,
);

/// A guard that fails goes on to the next equation (Emet ADR 0136).
const GUARD_ROW: (&str, &str, i64) = (
    "guard fallthrough",
    "f :: Bool -> Int -> Int
f True n | n > 0 = 1
f _ _ = 2

pub main :: Int
main = 100 * f True 1 + 10 * f True 0 + f False 1
",
    122,
);

/// Uses the patterns next to `Bool` in the lowering, and no `Bool` pattern.
const OTHER_PATTERNS: &str = "o :: Ordering -> Int
o LT = 1
o EQ = 2
o GT = 3

m :: Maybe Int -> Int
m Nothing = 0
m (Just n) = n

i :: Int -> Int
i 0 = 5
i -1 = 6
i n = n

p :: (Int, Int) -> Int
p (0, n) = n
p (k, _) = k

pub main :: Int
main = o LT + m (Just 3) + i 0 + p (0, 4)
";

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "emet_adr0148_{}_{}",
            std::process::id(),
            TEST_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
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

fn wasmtime() -> Option<PathBuf> {
    let bin =
        std::env::var_os("EMET_WASMTIME").map_or_else(|| PathBuf::from("wasmtime"), PathBuf::from);
    let probe = Command::new(&bin).arg("--version").output().ok()?;
    probe.status.success().then_some(bin)
}

fn interpreted(res: Result<Value, DiagnosticBag>) -> Result<String, String> {
    match res {
        Ok(Value::Int(n)) => Ok(n.to_string()),
        Ok(other) => Err(format!("{other:?}")),
        Err(bag) => Err(format!("{:?}", bag.resolve())),
    }
}

/// Builds the file or the package `input` with the `emet` CLI.
fn build(input: &Path, emit: &str, target: &str, artifact: &Path) -> Result<(), String> {
    let res = Command::new(env!("CARGO_BIN_EXE_emet"))
        .arg("build")
        .arg(input)
        .args(["--emit", emit, "--target", target, "-o"])
        .arg(artifact)
        .output()
        .expect("run emet build");
    if res.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&res.stderr).into_owned())
    }
}

fn stdout_of(out: Output) -> Result<String, String> {
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    } else {
        Err(format!(
            "{}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        ))
    }
}

/// The output of `input` on native and wasm, each only where the host can run
/// it.
fn compiled(input: &Path, dir: &Path) -> Vec<(&'static str, Result<String, String>)> {
    let native = host_target().map(|target| {
        let exe = dir.join("main.bin");
        let run = build(input, "exe", target, &exe)
            .and_then(|()| stdout_of(Command::new(&exe).output().expect("run executable")));
        ("native", run)
    });
    let wasm = wasmtime().map(|bin| {
        let file = dir.join("main.wasm");
        let run = build(input, "wasm", "wasm32-wasip1", &file).and_then(|()| {
            stdout_of(
                Command::new(bin)
                    .arg("run")
                    .arg(&file)
                    .output()
                    .expect("run wasmtime"),
            )
        });
        ("wasm", run)
    });
    native.into_iter().chain(wasm).collect()
}

/// The backends whose result for `src` is not `expected`.
fn failures(name: &str, src: &str, expected: i64) -> Vec<String> {
    let eval = EvalConfig::default();
    let tree = compile_and_eval(FILE, src, "main", vec![], &eval).map(|r| r.value);
    let vm = compile_and_run_compiled(FILE, src, "main", vec![], &eval, &BuildConfig::default())
        .map(|r| r.value);
    let dir = TempDir::new();
    let input = dir.0.join("main.emet");
    std::fs::write(&input, src).expect("write source");
    [
        ("evaluator", interpreted(tree)),
        ("mSSA VM", interpreted(vm)),
    ]
    .into_iter()
    .chain(compiled(&input, &dir.0))
    .filter(|(_, got)| *got != Ok(expected.to_string()))
    .map(|(backend, got)| format!("{name} on {backend}: expected {expected}, got {got:?}"))
    .collect()
}

fn mcore_ir(src: &str) -> FrontendCoreModule {
    let bytes = compile_source_to_mcore_ir(FILE, src, &BuildConfig::default())
        .unwrap_or_else(|bag| panic!("lowering failed: {:?}", bag.resolve()));
    FrontendCoreModule::from_binary_bytes(&bytes).expect("decode mcore-ir")
}

#[test]
fn adr0148_i1_bool_patterns_select_the_same_branch() {
    let failed: Vec<String> = ROWS
        .iter()
        .flat_map(|(name, src, expected)| failures(name, src, *expected))
        .collect();
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

#[test]
fn adr0148_i1_lazy_bool_fields() {
    let (name, src, expected) = LAZY_ROW;
    let failed = failures(name, src, expected);
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

#[test]
fn adr0148_i1_guard_fallthrough() {
    let (name, src, expected) = GUARD_ROW;
    let failed = failures(name, src, expected);
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// A module whose only function matches `x` against the constructor
/// `ctor_name`, inside a branch of an `If`.
fn module_with_alternative(ctor_name: &str, bindings: &[&str]) -> FrontendCoreModule {
    let case = FrontendExpr::Case {
        scrutinee: Box::new(FrontendExpr::Var("x".to_owned())),
        alts: vec![FrontendAlt {
            tag: 1,
            ctor_name: ctor_name.to_owned(),
            bindings: bindings.iter().map(|&b| b.to_owned()).collect(),
            body: FrontendExpr::IntLit(1),
        }],
        default: Some(Box::new(FrontendExpr::IntLit(0))),
    };
    FrontendCoreModule {
        schema_version: MCORE_IR_SCHEMA_VERSION,
        source_lang: Some("emet".to_owned()),
        ctors: Vec::new(),
        builtins: Vec::new(),
        host_effects: Vec::new(),
        funcs: vec![FrontendFunc {
            name: "f".to_owned(),
            is_pub: true,
            params: vec!["x".to_owned()],
            param_types: vec![FrontendValType::Unknown],
            ret_type: FrontendValType::Unknown,
            constraints: Vec::new(),
            erased_params: BTreeSet::new(),
            unique_params: BTreeSet::new(),
            assumes: Vec::new(),
            inline_hint: Default::default(),
            body: FrontendExpr::If {
                cond: Box::new(FrontendExpr::BoolLit(true)),
                then_br: Box::new(case),
                else_br: Box::new(FrontendExpr::IntLit(2)),
            },
        }],
        origins: Vec::new(),
        cafs: Vec::new(),
    }
}

#[test]
fn adr0148_i2_bool_constructor_alternatives_are_rejected() {
    for name in ["True", "False"] {
        let diags = module_with_alternative(name, &[])
            .validate()
            .expect_err("a Bool alternative")
            .resolve();
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert_eq!(diags[0].code().as_str(), "E09008");
        assert_eq!(
            diags[0].message(),
            "internal error: Bool matched as a constructor"
        );
    }
    for (name, bindings) in [("H.True", &[][..]), ("H.False", &[]), ("True", &["a"])] {
        module_with_alternative(name, bindings)
            .validate()
            .unwrap_or_else(|bag| panic!("{name} {bindings:?}: {:?}", bag.resolve()));
    }
    for (name, src, _) in ROWS.iter().chain([&LAZY_ROW, &GUARD_ROW]) {
        mcore_ir(src)
            .validate()
            .unwrap_or_else(|bag| panic!("{name}: {:?}", bag.resolve()));
    }
}

#[test]
fn adr0148_i3_other_patterns_are_unchanged() {
    let actual = format!("{:#?}\n", mcore_ir(OTHER_PATTERNS));
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/adr0148/other_patterns.mcore-ir.txt");
    let expected = std::fs::read_to_string(&path)
        .expect("read the saved mcore-ir")
        .replace("\r\n", "\n");
    assert!(actual == expected, "mcore-ir changed:\n{actual}");
}

#[cfg(feature = "haskell-import")]
mod haskell {
    use super::{TempDir, compiled};

    const MANIFEST: &str = "[package]
name = \"adr0148\"
version = \"0.1.0\"

[dependencies]
h = { path = \"hs\", lang = \"haskell\" }
";

    #[track_caller]
    fn assert_runs(hs: &str, main_emet: &str, expected: &str) {
        let dir = TempDir::new();
        for sub in ["src", "hs"] {
            std::fs::create_dir_all(dir.0.join(sub)).expect("create source dir");
        }
        for (path, text) in [
            ("emet.toml", MANIFEST),
            ("hs/H.hs", hs),
            ("src/main.emet", main_emet),
        ] {
            std::fs::write(dir.0.join(path), text).expect("write project file");
        }
        for (backend, got) in compiled(&dir.0, &dir.0) {
            assert_eq!(got, Ok(expected.to_owned()), "{backend}");
        }
    }

    #[test]
    fn adr0148_i1_haskell_bool_results() {
        assert_runs(
            "module H (isPos, m, toI) where

isPos :: Int -> Bool
isPos x = x > 0

m :: Int -> Maybe Bool
m x = Just (x > 0)

toI :: Bool -> Int
toI True = 1
toI False = 2
",
            "import std::Haskell
import h::{isPos, m, toI}

f :: Bool -> Int
f True = 1
f False = 2

g :: Maybe hs::Prelude::Bool -> Int
g Nothing = 3
g (Just b) = f (Haskell.toBool b)

pos :: Int -> Int
pos n = f (Haskell.toBool (isPos (Haskell.fromInt n)))

just :: Int -> Int
just n = g (Haskell.toMaybe (m (Haskell.fromInt n)))

back :: Bool -> Int
back b = Haskell.toInt (toI (Haskell.fromBool b))

pub main :: Int
main = 100000 * pos 3 + 10000 * pos (0 - 3) + 1000 * just 3 + 100 * just (0 - 3) + 10 * back (3 == 3) + back (3 == 4)
",
            "121212",
        );
    }

    #[test]
    fn adr0148_i2_haskell_constructors_named_true_are_accepted() {
        assert_runs(
            "module H (pick) where

import Prelude hiding (Bool(..))

data B = True | False

toB :: Int -> B
toB 0 = False
toB _ = True

pick :: Int -> Int
pick n = case toB n of
  True -> 1
  False -> 2
",
            "import std::Haskell
import h::{pick}

pub main :: Int
main = 10 * Haskell.toInt (pick (Haskell.fromInt 3)) + Haskell.toInt (pick (Haskell.fromInt 0))
",
            "12",
        );
    }
}
