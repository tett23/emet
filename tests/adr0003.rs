use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::check::{check_module, check_project_dir};
use emet::diagnostic::{DiagnosticBag, DiagnosticCode};
use emet::eval::{AssumeMode, EvalConfig, Value, compile_and_eval, eval_function};
use emet::explain::DiagnosticRegistry;
use emet::numeric::BigInt;
use emet::peg_json::{decode_peg_json, peg_ast_to_module};
use emet::syntax::parse_module;

struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("emet-adr0003-{label}-{}-{id}", std::process::id()));
        if root.exists() {
            let _ = fs::remove_dir_all(&root);
        }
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

fn assert_all_codes_registered(diags: &[emet::diagnostic::Diagnostic]) {
    let registry = DiagnosticRegistry::builtin();
    for d in diags {
        assert!(
            registry.get(d.code()).is_some(),
            "diagnostic code {} must be registered in DiagnosticRegistry::builtin()",
            d.code()
        );
    }
}

fn has_code(diags: &[emet::diagnostic::Diagnostic], code: &'static str) -> bool {
    let target = DiagnosticCode::from_static(code);
    diags.iter().any(|d| d.code() == target)
}

fn check_source(file: &str, src: &str) -> DiagnosticBag {
    let mut bag = DiagnosticBag::new();
    if let Some(module) = parse_module(file, src, &mut bag) {
        check_module(file, src, &module, &mut bag);
    }
    let resolved = bag.resolve();
    assert_all_codes_registered(&resolved);
    bag
}

#[test]
fn adr0003_i1_rejects_kind_mismatch_and_invalid_class_instances() {
    // 1. `Functor Maybe` is accepted (* -> *), while `Functor Int` is rejected by kind checking (E02110).
    let good_functor = "\
class Functor f where {
  fmap :: (a -> b) -> f a -> f b
}

instance Functor Maybe where {
  fmap f Nothing = Nothing
  fmap f (Just x) = Just (f x)
}

inc :: Int -> Int
inc x = x + 1

main :: Maybe Int
main = fmap inc (Just 1)
";
    let good_bag = check_source("good_functor.emet", good_functor);
    assert!(
        !good_bag.has_errors(false),
        "Functor Maybe must pass kind and type checking, got: {:?}",
        good_bag.resolve()
    );

    let bad_functor_int = "\
class Functor f where {
  fmap :: (a -> b) -> f a -> f b
}

instance Functor Int where {
  fmap f x = x
}
";
    let bad_int_bag = check_source("bad_functor_int.emet", bad_functor_int);
    assert!(bad_int_bag.has_errors(false));
    assert!(
        has_code(&bad_int_bag.resolve(), "E02110"),
        "expected E02110 kind mismatch for `instance Functor Int`, got: {:?}",
        bad_int_bag.resolve()
    );

    // 2. Type application kind mismatch: `Int Bool` must fail kind checking before unification (E02110).
    let bad_ty_app = "\
bad :: Int Bool -> Int
bad x = 0
";
    let bad_app_bag = check_source("bad_ty_app.emet", bad_ty_app);
    assert!(bad_app_bag.has_errors(false));
    assert!(
        has_code(&bad_app_bag.resolve(), "E02110"),
        "expected E02110 for `Int Bool`, got: {:?}",
        bad_app_bag.resolve()
    );

    // 3. Value-kind mismatch: `Vec Bool Int` where `Vec (n :: Int) a` expects `Int` index.
    let bad_value_kind = "\
data Vec (n :: Int) a where {
  VNil :: Vec 0 a
  VCons :: a -> Vec (n - 1) a -> Vec n a
}

bad :: Vec Bool Int -> Int
bad _ = 0
";
    let bad_vk_bag = check_source("bad_vk.emet", bad_value_kind);
    assert!(bad_vk_bag.has_errors(false));
    assert!(
        has_code(&bad_vk_bag.resolve(), "E02110"),
        "expected E02110 for `Vec Bool Int`, got: {:?}",
        bad_vk_bag.resolve()
    );

    // 4. Duplicate instance rejection (E02112).
    let dup_instance = "\
class Eq a where {
  eq :: a -> a -> Bool
}

data Box a = Box a

instance Eq (Box Int) where {
  eq (Box x) (Box y) = x == y
}

instance Eq (Box Int) where {
  eq (Box x) (Box y) = x == y
}
";
    let dup_bag = check_source("dup_inst.emet", dup_instance);
    assert!(dup_bag.has_errors(false));
    assert!(
        has_code(&dup_bag.resolve(), "E02112"),
        "expected E02112 for duplicate instance, got: {:?}",
        dup_bag.resolve()
    );

    // 5. Missing top-level signature (E01005).
    let missing_sig = "noSig x = x + 1\n";
    let missing_bag = check_source("missing_sig.emet", missing_sig);
    assert!(has_code(&missing_bag.resolve(), "E01005"));

    // 6. Superclass constraint check: `instance Ord Tag` without `instance Eq Tag` (E02114).
    let missing_super = "\
class Eq a where {
  eq :: a -> a -> Bool
}

class Eq a => Ord a where {
  lt :: a -> a -> Bool
}

data Tag = A | B

instance Ord Tag where {
  lt A B = True
  lt _ _ = False
}
";
    let super_bag = check_source("missing_super.emet", missing_super);
    assert!(super_bag.has_errors(false));
    assert!(
        has_code(&super_bag.resolve(), "E02114"),
        "expected E02114 for missing superclass instance, got: {:?}",
        super_bag.resolve()
    );

    // 7. Orphan instance rejection across modules (E02113).
    let ws = TempWorkspace::new("orphan");
    ws.write(
        "emet.toml",
        "[package]\nname = \"orphan_test\"\nversion = \"0.1.0\"\n",
    );
    ws.write(
        "src/cls.emet",
        "\
pub class MyShow a where {
  myShow :: a -> String
}
",
    );
    ws.write(
        "src/ty.emet",
        "\
pub data Tag = Tag
",
    );
    ws.write(
        "src/main.emet",
        "\
import package::cls
import package::ty

instance MyShow Tag where {
  myShow Tag = \"Tag\"
}

main :: String
main = \"ok\"
",
    );
    let orphan_bag = check_project_dir(ws.path());
    let orphan_diags = orphan_bag.resolve();
    assert_all_codes_registered(&orphan_diags);
    assert!(orphan_bag.has_errors(false));
    assert!(
        has_code(&orphan_diags, "E02113"),
        "expected E02113 for orphan instance, got: {orphan_diags:?}"
    );
}

#[test]
fn adr0003_i2_rejects_refinement_violations_and_accepts_valid_values() {
    let base_def = "\
requirePos :: {n :: Int | n > 0} -> Int
requirePos n = n
";

    // Valid literal 5 -> accepted and evaluates to 5.
    let valid_lit = format!("{base_def}\nmain :: Int\nmain = requirePos 5\n");
    let valid_res = compile_and_eval(
        "ref_ok.emet",
        &valid_lit,
        "main",
        vec![],
        &EvalConfig::default(),
    )
    .expect("requirePos 5 must typecheck and evaluate");
    assert_eq!(valid_res.value, Value::Int(BigInt::from_i64(5)));

    // Boundary violation: 0 -> E02111.
    let zero_src = format!("{base_def}\nbadZero :: Int\nbadZero = requirePos 0\n");
    let zero_bag = check_source("ref_zero.emet", &zero_src);
    assert!(zero_bag.has_errors(false));
    assert!(
        has_code(&zero_bag.resolve(), "E02111"),
        "expected E02111 for 0 passed to {{n :: Int | n > 0}}, got: {:?}",
        zero_bag.resolve()
    );

    // Boundary violation: -1 -> E02111.
    let neg_src = format!("{base_def}\nbadNeg :: Int\nbadNeg = requirePos (-1)\n");
    let neg_bag = check_source("ref_neg.emet", &neg_src);
    assert!(neg_bag.has_errors(false));
    assert!(
        has_code(&neg_bag.resolve(), "E02111"),
        "expected E02111 for -1 passed to {{n :: Int | n > 0}}, got: {:?}",
        neg_bag.resolve()
    );

    // Unrefined `Int` variable without `assume` -> E02111.
    let unrefined_src = format!("{base_def}\nfromRaw :: Int -> Int\nfromRaw n = requirePos n\n");
    let unrefined_bag = check_source("ref_raw.emet", &unrefined_src);
    assert!(unrefined_bag.has_errors(false));
    assert!(
        has_code(&unrefined_bag.resolve(), "E02111"),
        "expected E02111 for unrefined Int passed to {{n :: Int | n > 0}}, got: {:?}",
        unrefined_bag.resolve()
    );

    // Valid with `assume (n > 0) in ...`, linear arithmetic `k + 1`, multi-var LIA, and guard propagation.
    let refined_flow = format!(
        "{base_def}
withAssume :: Int -> Int
withAssume n = assume (n > 0) in requirePos n

withMultiVarLia :: Int -> Int -> Int
withMultiVarLia x y = assume (x > y && y > 0) in requirePos (x - 1)

withArith :: {{k :: Int | k >= 0}} -> Int
withArith k = requirePos (k + 1)

withGuard :: Int -> Int
withGuard n
  | n > 0 = requirePos n
  | otherwise = 1

subRef :: {{k :: Int | k > 5}} -> Int
subRef k = requirePos k
"
    );
    let flow_bag = check_source("ref_flow.emet", &refined_flow);
    assert!(
        !flow_bag.has_errors(false),
        "valid refinement flows must pass, got: {:?}",
        flow_bag.resolve()
    );
}

#[test]
fn adr0003_i3_gadt_refinement_dependent_index_and_unreachability() {
    // 1. GADT `Expr a` with local type equality `a ~ Int` and `a ~ Bool`, plus unreachable `LitInt` in `Expr Bool`.
    let gadt_ok = "\
data Expr a where {
  LitInt :: Int -> Expr Int
  LitBool :: Bool -> Expr Bool
}

eval :: Expr a -> a
eval (LitInt n) = n + 1
eval (LitBool b) = b

evalBool :: Expr Bool -> Bool
evalBool (LitBool b) = b

evalBoolCase :: Expr Bool -> Bool
evalBoolCase e = case e of {
  LitBool b -> b
}

mainInt :: Int
mainInt = eval (LitInt 41)

mainBool :: Bool
mainBool = evalBool (LitBool True)
";
    let gadt_bag = check_source("gadt_ok.emet", gadt_ok);
    assert!(
        !gadt_bag.has_errors(false),
        "GADT eval & unreachable-branch-omitted evalBool must pass, got: {:?}",
        gadt_bag.resolve()
    );

    let int_res = compile_and_eval(
        "gadt_ok.emet",
        gadt_ok,
        "mainInt",
        vec![],
        &EvalConfig::default(),
    )
    .expect("eval (LitInt 41)");
    assert_eq!(int_res.value, Value::Int(BigInt::from_i64(42)));

    let bool_res = compile_and_eval(
        "gadt_ok.emet",
        gadt_ok,
        "mainBool",
        vec![],
        &EvalConfig::default(),
    )
    .expect("evalBool (LitBool True)");
    assert_eq!(bool_res.value, Value::Bool(true));

    // 2. GADT branch returning inconsistent type (violating `a ~ Int`) and unreachable GADT branch (E07100).
    let gadt_bad_ret = "\
data Expr a where {
  LitInt :: Int -> Expr Int
  LitBool :: Bool -> Expr Bool
}

badEval :: Expr a -> a
badEval (LitInt n) = True
badEval (LitBool b) = b

evalBoolWithUnreachable :: Expr Bool -> Bool
evalBoolWithUnreachable (LitInt n) = True
evalBoolWithUnreachable (LitBool b) = b
";
    let gadt_bad_bag = check_source("gadt_bad.emet", gadt_bad_ret);
    assert!(gadt_bad_bag.has_errors(false));
    assert!(has_code(&gadt_bad_bag.resolve(), "E02101"));
    assert!(has_code(&gadt_bad_bag.resolve(), "E07100"));

    // 3. `Vec 0 a` returning `VCons x xs` -> index mismatch error (`n + 1 /= 0`, E02111).
    let vec_bad_cons = "\
data Vec (n :: Int) a where {
  VNil :: Vec 0 a
  VCons :: a -> Vec (n - 1) a -> Vec n a
}

badZero :: a -> Vec n a -> Vec 0 a
badZero x xs = VCons x xs
";
    let vec_bad_bag = check_source("vec_bad.emet", vec_bad_cons);
    assert!(vec_bad_bag.has_errors(false));
    assert!(
        has_code(&vec_bad_bag.resolve(), "E02111"),
        "expected E02111 for VCons returning Vec 0 a, got: {:?}",
        vec_bad_bag.resolve()
    );

    // 4. `Vec 0 a` matching only `VNil` omits unreachable `VCons` without E02103.
    let vec_nil_only = "\
data Vec (n :: Int) a where {
  VNil :: Vec 0 a
  VCons :: a -> Vec (n - 1) a -> Vec n a
}

isEmptyZero :: Vec 0 a -> Bool
isEmptyZero VNil = True
";
    let vec_nil_bag = check_source("vec_nil.emet", vec_nil_only);
    assert!(
        !vec_nil_bag.has_errors(false),
        "Vec 0 a matching only VNil must be exhaustive, got: {:?}",
        vec_nil_bag.resolve()
    );
}

#[test]
fn adr0003_i4_rejects_non_bool_assume_predicate() {
    for bad_assume in [
        "f :: Int\nf = assume 42 in 1\n",
        "f :: Int\nf = assume \"true\" in 1\n",
        "f :: Int\nf = assume (1 + 2) in 3\n",
    ] {
        let bag = check_source("bad_assume.emet", bad_assume);
        assert!(bag.has_errors(false), "expected error for:\n{bad_assume}");
        assert!(
            has_code(&bag.resolve(), "E02101"),
            "expected E02101 for non-Bool assume predicate:\n{bad_assume}\ngot: {:?}",
            bag.resolve()
        );
    }

    let ok_assume = "f :: Int\nf = assume True in 1\n";
    let ok_bag = check_source("ok_assume.emet", ok_assume);
    assert!(!ok_bag.has_errors(false));
}

#[test]
fn adr0003_a1_typechecks_functor_applicative_monad_and_deriving_across_modules() {
    // Single-module HKT Functor / Applicative / Monad + deriving + default + evaluation.
    let hkt_src = "\
default (Rat)

class Functor f where {
  fmap :: (a -> b) -> f a -> f b
}

class Functor f => Applicative f where {
  pure :: a -> f a
}

class Applicative m => Monad m where {
  bind :: m a -> (a -> m b) -> m b
}

data Color = Red | Green | Blue deriving (Eq, Ord, Show)

data Box a = Box a deriving (Eq, Ord, Show)

instance Functor Maybe where {
  fmap f Nothing = Nothing
  fmap f (Just x) = Just (f x)
}

instance Applicative Maybe where {
  pure x = Just x
}

instance Monad Maybe where {
  bind Nothing f = Nothing
  bind (Just x) f = f x
}

instance Functor Box where {
  fmap f (Box x) = Box (f x)
}

instance Applicative Box where {
  pure x = Box x
}

instance Monad Box where {
  bind (Box x) f = f x
}

addOne :: Int -> Int
addOne x = x + 1

wrapAndInc :: Monad m => Int -> m Int
wrapAndInc x = bind (pure x) step
  where {
    step n = pure (addOne n)
  }

resMaybe :: Maybe Int
resMaybe = wrapAndInc 41

resBox :: Box Int
resBox = fmap addOne (Box 9)

eqCheck :: Bool
eqCheck = Red == Red && Red < Blue && Box 1 == Box 1

showColor :: String
showColor = show Green
";
    let bag = check_source("hkt.emet", hkt_src);
    assert!(
        !bag.has_errors(false),
        "HKT Functor/Applicative/Monad + deriving must typecheck, got: {:?}",
        bag.resolve()
    );

    let r_maybe = compile_and_eval(
        "hkt.emet",
        hkt_src,
        "resMaybe",
        vec![],
        &EvalConfig::default(),
    )
    .expect("resMaybe");
    assert_eq!(
        r_maybe.value,
        Value::Data {
            type_name: "Maybe".to_owned(),
            ctor_name: "Just".to_owned(),
            type_module: None,
            fields: vec![Value::Int(BigInt::from_i64(42))],
            field_names: None,
        }
    );

    let r_box = compile_and_eval(
        "hkt.emet",
        hkt_src,
        "resBox",
        vec![],
        &EvalConfig::default(),
    )
    .expect("resBox");
    assert_eq!(
        r_box.value,
        Value::Data {
            type_name: "Box".to_owned(),
            ctor_name: "Box".to_owned(),
            type_module: Some("package".to_owned()),
            fields: vec![Value::Int(BigInt::from_i64(10))],
            field_names: None,
        }
    );

    let r_eq = compile_and_eval(
        "hkt.emet",
        hkt_src,
        "eqCheck",
        vec![],
        &EvalConfig::default(),
    )
    .expect("eqCheck");
    assert_eq!(r_eq.value, Value::Bool(true));

    let r_show = compile_and_eval(
        "hkt.emet",
        hkt_src,
        "showColor",
        vec![],
        &EvalConfig::default(),
    )
    .expect("showColor");
    assert_eq!(r_show.value, Value::String("Green".to_owned()));

    // Multi-module instance resolution across `core`, `box`, and `main`.
    let ws = TempWorkspace::new("multi-mod-hkt");
    ws.write(
        "emet.toml",
        "[package]\nname = \"hkt_pkg\"\nversion = \"0.1.0\"\n",
    );
    ws.write(
        "src/core.emet",
        "\
pub class Functor f where {
  fmap :: (a -> b) -> f a -> f b
}

pub class Functor f => Applicative f where {
  pure :: a -> f a
}

pub class Applicative m => Monad m where {
  bind :: m a -> (a -> m b) -> m b
}
",
    );
    ws.write(
        "src/box.emet",
        "\
import package::core

pub data Box a = Box a deriving (Eq, Show)

instance Functor Box where {
  fmap f (Box x) = Box (f x)
}

instance Applicative Box where {
  pure x = Box x
}

instance Monad Box where {
  bind (Box x) f = f x
}
",
    );
    ws.write(
        "src/main.emet",
        "\
import package::core
import package::box

inc :: Int -> Int
inc x = x + 1

liftInc :: Monad m => Int -> m Int
liftInc n = bind (pure n) step
  where {
    step v = pure (inc v)
  }

main :: Box Int
main = liftInc 10
",
    );

    let proj_bag = check_project_dir(ws.path());
    let proj_diags = proj_bag.resolve();
    assert_all_codes_registered(&proj_diags);
    assert!(
        !proj_bag.has_errors(false),
        "multi-module Functor/Applicative/Monad must resolve without errors, got: {proj_diags:?}"
    );
}

#[test]
fn adr0003_a2_gadt_vec_and_refinements_static_verification() {
    let valid_src = "\
data Expr a where {
  LitInt :: Int -> Expr Int
  LitBool :: Bool -> Expr Bool
  Add :: Expr Int -> Expr Int -> Expr Int
  EqInt :: Expr Int -> Expr Int -> Expr Bool
}

eval :: Expr a -> a
eval (LitInt n) = n
eval (LitBool b) = b
eval (Add l r) = eval l + eval r
eval (EqInt l r) = eval l == eval r

data Vec (n :: Int) a where {
  VNil :: Vec 0 a
  VCons :: a -> Vec (n - 1) a -> Vec n a
}

vhead :: {n :: Int | n > 0} -> Vec n a -> a
vhead _ (VCons x _) = x

vmap :: (a -> b) -> Vec n a -> Vec n b
vmap _ VNil = VNil
vmap f (VCons x xs) = VCons (f x) (vmap f xs)

double :: Int -> Int
double x = x * 2

sampleVec :: Vec 2 Int
sampleVec = VCons 10 (VCons 20 VNil)

mainExpr :: Bool
mainExpr = eval (EqInt (Add (LitInt 2) (LitInt 3)) (LitInt 5))

mainVec :: Int
mainVec = vhead 2 (vmap double sampleVec)
";
    let ok_bag = check_source("a2_ok.emet", valid_src);
    assert!(
        !ok_bag.has_errors(false),
        "valid GADT + Vec + refinement program must pass, got: {:?}",
        ok_bag.resolve()
    );

    let expr_res = compile_and_eval(
        "a2_ok.emet",
        valid_src,
        "mainExpr",
        vec![],
        &EvalConfig::default(),
    )
    .expect("mainExpr");
    assert_eq!(expr_res.value, Value::Bool(true));

    let vec_res = compile_and_eval(
        "a2_ok.emet",
        valid_src,
        "mainVec",
        vec![],
        &EvalConfig::default(),
    )
    .expect("mainVec");
    assert_eq!(vec_res.value, Value::Int(BigInt::from_i64(20)));

    // Index length mismatch: `Vec 2 Int` returned where `Vec 1 Int` expected -> E02111.
    let bad_vec_len = "\
data Vec (n :: Int) a where {
  VNil :: Vec 0 a
  VCons :: a -> Vec (n - 1) a -> Vec n a
}

wrongLen :: Vec 1 Int
wrongLen = VCons 1 (VCons 2 VNil)
";
    let bad_len_bag = check_source("bad_len.emet", bad_vec_len);
    assert!(bad_len_bag.has_errors(false));
    assert!(
        has_code(&bad_len_bag.resolve(), "E02111"),
        "expected E02111 for Vec 2 Int vs Vec 1 Int, got: {:?}",
        bad_len_bag.resolve()
    );
}

#[test]
fn adr0003_a3_assume_context_propagation_and_check_trust_modes() {
    let src = "\
requirePos :: {k :: Int | k > 0} -> Int
requirePos k = k

checkedUse :: Int -> Int
checkedUse n = assume (n > 0) in requirePos n

erasedTrap :: Int -> Int
erasedTrap n = assume (n > 0 && (1 % 0 == 0)) in n
";
    let bag = check_source("assume_modes.emet", src);
    assert!(
        !bag.has_errors(false),
        "assume context propagation must typecheck, got: {:?}",
        bag.resolve()
    );

    // Valid input passes in both Check and Trust modes.
    for mode in [AssumeMode::Check, AssumeMode::Trust] {
        let cfg = EvalConfig {
            assume_mode: mode,
            ..EvalConfig::default()
        };
        let res = compile_and_eval(
            "assume_modes.emet",
            src,
            "checkedUse",
            vec![Value::Int(BigInt::from_i64(7))],
            &cfg,
        )
        .expect("checkedUse 7 succeeds");
        assert_eq!(res.value, Value::Int(BigInt::from_i64(7)));
    }

    // Violated assume predicate in AssumeMode::Check fails at runtime with E04106.
    let check_cfg = EvalConfig {
        assume_mode: AssumeMode::Check,
        ..EvalConfig::default()
    };
    let check_err = compile_and_eval(
        "assume_modes.emet",
        src,
        "checkedUse",
        vec![Value::Int(BigInt::from_i64(-3))],
        &check_cfg,
    )
    .expect_err("AssumeMode::Check must fail at runtime when predicate is false");
    let check_diags = check_err.resolve();
    assert_all_codes_registered(&check_diags);
    assert!(
        has_code(&check_diags, "E04106"),
        "expected E04106 for failed runtime assume check, got: {check_diags:?}"
    );

    // In AssumeMode::Trust, assume predicate is erased and not evaluated at runtime.
    let trust_cfg = EvalConfig {
        assume_mode: AssumeMode::Trust,
        ..EvalConfig::default()
    };
    let trust_res = compile_and_eval(
        "assume_modes.emet",
        src,
        "checkedUse",
        vec![Value::Int(BigInt::from_i64(-3))],
        &trust_cfg,
    )
    .expect("AssumeMode::Trust erases runtime assume predicate");
    assert_eq!(trust_res.value, Value::Int(BigInt::from_i64(-3)));

    // Also verify `erasedTrap`: Check triggers E04103 (div by zero in predicate), Trust skips it.
    let trap_check = compile_and_eval(
        "assume_modes.emet",
        src,
        "erasedTrap",
        vec![Value::Int(BigInt::from_i64(5))],
        &check_cfg,
    )
    .expect_err("AssumeMode::Check evaluates predicate and hits 1 % 0");
    assert!(has_code(&trap_check.resolve(), "E04103"));

    let trap_trust = compile_and_eval(
        "assume_modes.emet",
        src,
        "erasedTrap",
        vec![Value::Int(BigInt::from_i64(5))],
        &trust_cfg,
    )
    .expect("AssumeMode::Trust skips predicate and returns 5");
    assert_eq!(trap_trust.value, Value::Int(BigInt::from_i64(5)));

    // Invalid default / deriving -> E02115.
    let bad_default = "default (String)\nx :: Int\nx = 1\n";
    assert!(has_code(
        &check_source("bad_def.emet", bad_default).resolve(),
        "E02115"
    ));

    let bad_deriving = "data T = T deriving (UnknownClass)\n";
    assert!(has_code(
        &check_source("bad_drv.emet", bad_deriving).resolve(),
        "E02115"
    ));

    // peg-hs rc7 JSON decoding for ADR 0003 GADT + Refinement + Assume constructs.
    let peg_json = r#"{
  "cst": {
    "type": "rule",
    "kind": "Module",
    "label": null,
    "range": { "start": { "offset": 0, "line": 1, "column": 1 }, "end": { "offset": 1, "line": 1, "column": 2 } },
    "children": []
  },
  "ast": {
    "type": "Module",
    "constructor": "Module",
    "fields": [[
      {
        "type": "Decl",
        "constructor": "TypeSigDecl",
        "fields": [
          "pos",
          {
            "type": "Type",
            "constructor": "TyFun",
            "fields": [
              {
                "type": "Type",
                "constructor": "TyRefinement",
                "fields": [
                  "k",
                  { "type": "Type", "constructor": "TyCon", "fields": ["Int"] },
                  {
                    "type": "Expr",
                    "constructor": "ExprBinOp",
                    "fields": [
                      ">",
                      { "type": "Expr", "constructor": "ExprVar", "fields": ["k"] },
                      { "type": "Expr", "constructor": "ExprNat", "fields": ["0"] }
                    ]
                  }
                ]
              },
              { "type": "Type", "constructor": "TyCon", "fields": ["Int"] }
            ]
          }
        ]
      },
      {
        "type": "Decl",
        "constructor": "FunEqDecl",
        "fields": [
          "pos",
          [{ "type": "Pat", "constructor": "PatVar", "fields": ["k"] }],
          { "type": "Expr", "constructor": "ExprVar", "fields": ["k"] },
          []
        ]
      },
      {
        "type": "Decl",
        "constructor": "TypeSigDecl",
        "fields": ["main", { "type": "Type", "constructor": "TyCon", "fields": ["Int"] }]
      },
      {
        "type": "Decl",
        "constructor": "FunEqDecl",
        "fields": [
          "main",
          [],
          {
            "type": "Expr",
            "constructor": "ExprAssume",
            "fields": [
              {
                "type": "Expr",
                "constructor": "ExprBinOp",
                "fields": [
                  ">",
                  { "type": "Expr", "constructor": "ExprNat", "fields": ["9"] },
                  { "type": "Expr", "constructor": "ExprNat", "fields": ["0"] }
                ]
              },
              {
                "type": "Expr",
                "constructor": "ExprApp",
                "fields": [
                  { "type": "Expr", "constructor": "ExprVar", "fields": ["pos"] },
                  { "type": "Expr", "constructor": "ExprNat", "fields": ["9"] }
                ]
              }
            ]
          },
          []
        ]
      }
    ]]
  },
  "errors": []
}"#;
    let peg = decode_peg_json(peg_json).expect("decode ADR 0003 peg json");
    let mut peg_bag = DiagnosticBag::new();
    let peg_mod = peg_ast_to_module("peg_adr0003.emet", &peg, &mut peg_bag).expect("peg module");
    check_module("peg_adr0003.emet", "", &peg_mod, &mut peg_bag);
    assert!(!peg_bag.has_errors(false), "got {:?}", peg_bag.resolve());
    let peg_val =
        eval_function(&peg_mod, "main", vec![], &EvalConfig::default()).expect("peg eval");
    assert_eq!(peg_val.value, Value::Int(BigInt::from_i64(9)));
}
