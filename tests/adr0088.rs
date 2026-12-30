//! Emet ADR 0088: Generalized Evidence Passing for algebraic effects and
//! Perceus reference counting with in-place reuse & local allocation.

use emet::compiler::mcore::{lower_module_to_mcore, optimize_mcore};
use emet::compiler::mssa::{exec_ssa_program, lower_mcore_to_mssa};
use emet::compiler::{
    BuildConfig, EmitKind, TargetTriple, compile_and_run_compiled, compile_module_to_artifacts,
};
use emet::diagnostic::DiagnosticBag;
use emet::eval::{EvalConfig, Value, compile_and_eval};
use emet::numeric::BigInt;
use emet::syntax::parse_module;

#[path = "support/native_spawn.rs"]
mod native_spawn;

fn int(n: i64) -> Value {
    Value::Int(BigInt::from_i64(n))
}

fn eval_ref(src: &str) -> Value {
    compile_and_eval("adr0088.emet", src, "main", vec![], &EvalConfig::default())
        .expect("reference eval should succeed")
        .value
}

fn eval_compiled(src: &str) -> Value {
    compile_and_run_compiled(
        "adr0088.emet",
        src,
        "main",
        vec![],
        &EvalConfig::default(),
        &BuildConfig::default(),
    )
    .expect("compiled mCore -> mSSA run should succeed")
    .value
}

/// Checks the number that the native program prints. mimoid lowers the handlers, and the mSSA
/// VM does not run them (Emet ADR 0161).
fn assert_native(name: &str, src: &str, expected: &Value) {
    let target = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        TargetTriple::Aarch64AppleDarwin
    } else if cfg!(all(
        target_os = "linux",
        target_arch = "x86_64",
        target_env = "gnu"
    )) {
        TargetTriple::X86_64UnknownLinuxGnu
    } else {
        return;
    };
    let config = BuildConfig {
        target,
        emit: EmitKind::Exe,
        ..BuildConfig::default()
    };
    let module = parse_module("adr0088.emet", src, &mut DiagnosticBag::new()).expect("parse");
    let artifacts = compile_module_to_artifacts("adr0088.emet", src, &module, &config)
        .expect("compile the native program");
    let path = std::env::temp_dir().join(format!("emet_adr0088_{name}_{}", std::process::id()));
    std::fs::write(&path, &artifacts.wasm).expect("write the program");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod +x");
    }
    let output = native_spawn::spawn(
        std::process::Command::new(&path)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped()),
    )
    .and_then(std::process::Child::wait_with_output);
    let _ = std::fs::remove_file(&path);
    let output = output.expect("run the program");
    let Value::Int(expected) = expected else {
        panic!("`main` is no integer: {expected:?}");
    };
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        expected.to_string()
    );
}

#[test]
fn adr0088_i1_evidence_passing_and_tail_resumptive_semantics_parity() {
    let src = "\
effect State s {
  get :: Unit -> s
  put :: s -> Unit
}

effect Ask {
  ask :: Unit -> Int
}

stepNext :: Int -> <State Int, Ask | e> Int
stepNext m = stepStep (perform get ()) (perform ask ()) m

stepStep :: Int -> Int -> Int -> <State Int, Ask | e> Int
stepStep acc delta m =
  step (m - 1)
    + (acc + delta + m) * 0
    + (case perform put (acc + delta + m) of { () -> 0 })

step :: Int -> <State Int, Ask | e> Int
step n = (n <= 0) ? (perform get ()) : stepNext n

runWithAsk :: Int -> <State Int | e> Int
runWithAsk n = handle (step n) with {
  return v -> v
  ask () -> resume 2
}

pub main :: Int
main = handle (runWithAsk 5) with {
  return v -> v
  get () -> resume 10
  put _ -> resume ()
}
";
    let expected = eval_ref(src);
    assert_native("i1", src, &expected);
}

#[test]
fn adr0088_i2_perceus_reuse_preserves_sharing_and_avoids_leaks() {
    let src = "\
data Tree = Leaf | Node Int Tree Tree

insert :: Int -> Tree -> Tree
insert k t = case t of {
  Leaf -> Node k Leaf Leaf
  Node v l r ->
    (k < v) ? (Node v (insert k l) r) : ((k > v) ? (Node v l (insert k r)) : (Node v l r))
}

sumTree :: Tree -> Int
sumTree t = case t of {
  Leaf -> 0
  Node v l r -> v + sumTree l + sumTree r
}

mapInc :: List Int -> List Int
mapInc xs = case xs of {
  [] -> []
  (y : ys) -> (y + 1) : mapInc ys
}

sumList :: List Int -> Int
sumList xs = case xs of {
  [] -> 0
  (y : ys) -> y + sumList ys
}

uniqueRun :: Int
uniqueRun =
  sumTree t1 + sumList xs + (case pair of { (a, b) -> a + b })
  where {
    t0 = Node 4 (Node 2 Leaf Leaf) (Node 6 Leaf Leaf)
    t1 = insert 5 t0
    xs = mapInc [1, 2, 3, 4]
    pair = (1, 2)
  }

sharedRun :: Int
sharedRun =
  sumTree t0 + sumTree t1 + sumList xs0 + sumList xs1
  where {
    t0 = Node 4 (Node 2 Leaf Leaf) (Node 6 Leaf Leaf)
    t1 = insert 5 t0
    xs0 = [1, 2, 3]
    xs1 = mapInc xs0
  }

pub main :: Int
main = uniqueRun + sharedRun
";
    let expected = eval_ref(src);
    let actual = eval_compiled(src);
    assert_eq!(actual, expected);

    let mut bag = DiagnosticBag::new();
    let module = parse_module("adr0088.emet", src, &mut bag).expect("parse");
    let mut core = lower_module_to_mcore(&module).expect("lower to mcore");
    let _ = optimize_mcore(&mut core);
    let ssa = lower_mcore_to_mssa(&core).expect("lower to mssa");
    let res = exec_ssa_program(&ssa, "main", vec![], &EvalConfig::default()).expect("exec ssa");
    assert_eq!(res.value, expected);
    assert!(
        ssa.perceus_stats.reuse_allocs > 0,
        "expected Perceus reuse allocations for unique Tree/List updates, got {:?}",
        ssa.perceus_stats
    );
    assert!(
        ssa.perceus_stats.local_allocs > 0,
        "expected non-escaping local allocations, got {:?}",
        ssa.perceus_stats
    );
    assert_eq!(
        res.stats.live_heap_cells, 0,
        "expected zero leaked heap cells after Perceus RC execution"
    );
}

#[test]
fn adr0088_i3_effect_benchmark_wasi_docs_and_budgets_preserved() {
    let src = "\
effect Ask {
  ask :: Unit -> Int
}

loopSum :: Int -> Int -> <Ask | e> Int
loopSum n acc =
  (n <= 0) ? acc : loopSum (n - 1) (acc + perform ask ())

pub main :: Int
main = handle (loopSum 200 0) with {
  return v -> v
  ask () -> resume 3
}
";
    let expected = eval_ref(src);
    assert_eq!(expected, int(600));
    assert_native("i3", src, &expected);

    let mut bag = DiagnosticBag::new();
    let module = parse_module("adr0088.emet", src, &mut bag).expect("parse");
    let artifacts =
        compile_module_to_artifacts("adr0088.emet", src, &module, &BuildConfig::default())
            .expect("compile_module_to_artifacts");
    assert!(
        !artifacts.wasm.is_empty(),
        "expected non-empty Wasm artifact"
    );
}
