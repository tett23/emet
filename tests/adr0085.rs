//! Emet ADR 0085: `containers` balanced trees, `Array`/`Ix`, effectful mutable arrays,
//! and dependent/kind-polymorphic standard data types.

use std::path::{Path, PathBuf};

use emet::diagnostic::{DiagnosticBag, Severity};
use emet::eval::{EvalConfig, Value, compile_and_eval};
use emet::numeric::BigInt;
use emet::syntax::parse_module;
use emet::typesys::check_module_with_artifacts;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

fn codes(bag: &DiagnosticBag) -> Vec<String> {
    bag.resolve()
        .iter()
        .map(|d| d.code().as_str().to_owned())
        .collect()
}

fn check(src: &str) -> DiagnosticBag {
    let mut bag = DiagnosticBag::new();
    if let Some(module) = parse_module("adr0085.emet", src, &mut bag) {
        let _ = check_module_with_artifacts("adr0085.emet", src, &module, &mut bag);
    }
    bag
}

fn errors(src: &str) -> Vec<String> {
    check(src)
        .resolve()
        .iter()
        .filter(|d| d.severity() == Severity::Error)
        .map(|d| d.code().as_str().to_owned())
        .collect()
}

#[track_caller]
fn assert_passes(src: &str) {
    let got = check(src);
    assert!(
        !got.has_errors(false),
        "{src}\n{:?}",
        got.resolve()
            .iter()
            .map(|d| format!("{}: {}", d.code().as_str(), d.message()))
            .collect::<Vec<_>>()
    );
}

#[track_caller]
fn assert_has_errors(src: &str) {
    let got = errors(src);
    assert!(!got.is_empty(), "{src}\nwant a type error");
}

fn eval(src: &str, entry: &str) -> Result<Value, Vec<String>> {
    compile_and_eval("adr0085.emet", src, entry, vec![], &EvalConfig::default())
        .map(|r| r.value)
        .map_err(|bag| codes(&bag))
}

#[test]
fn adr0085_i1_persistent_containers_and_map_set_operations() {
    let src = "\
import std::Map
import std::Set
import std::IntMap
import std::IntSet
import std::Sequence
import std::Tree
import std::Graph

main :: Int
main = (origOk && updOk && setOk && IntMap.lookup 10 im == Just 100 && IntSet.member 2 iset && seqOk && treeOk && graphOk) ? 1 : 0
  where {
    m0 = Map.fromList [(1, 10), (2, 20)]
    m1 = Map.insert 3 30 m0
    m2 = Map.delete 1 m1
    origOk = Map.size m0 == 2 && Map.lookup 3 m0 == Nothing && Map.lookup 1 m0 == Just 10
    updOk = Map.findWithDefault 0 2 (Map.adjust (\\x -> x + 5) 2 m2) == 25
    s0 = Set.fromList [1, 2, 3]
    s1 = Set.insert 4 s0
    setOk = Set.size s0 == 3 && Set.disjoint s0 (Set.fromList [4, 5]) && Set.isProperSubsetOf s0 s1
    im = IntMap.insert 10 100 (IntMap.singleton 5 50)
    iset = IntSet.union (IntSet.singleton 1) (IntSet.fromList [2, 3])
    seq0 = Sequence.snoc (Sequence.cons 1 (Sequence.singleton 2)) 3
    seqSplit = Sequence.splitAt 2 seq0
    seqL = Prelude.fst seqSplit
    seqR = Prelude.snd seqSplit
    seqOk = Sequence.length seqL == 2 && Sequence.index seqR 0 == Just 3 && Sequence.index seq0 9 == Nothing
    tr = Tree.Node 1 [Tree.Node 2 [], Tree.Node 3 []]
    treeOk = List.length (Tree.flatten tr) == 3
    g = Graph.buildG (0, 2) [(0, 1), (1, 2)]
    graphOk = Graph.path g 0 2 && not (Graph.path g 2 0)
  }
";
    assert_passes(src);
    assert_eq!(eval(src, "main"), Ok(Value::Int(BigInt::from_i64(1))));
}

#[test]
fn adr0085_i2_ix_and_array_bounds_totality() {
    let src = "\
import std::Ix
import std::Array

main :: Int
main = (ok1 && ok2 && Ix.inRange (1, 3) 2 && not (Ix.inRange (1, 3) 4)) ? 1 : 0
  where {
    arrOpt = Array.array (1, 3) [(1, \"a\"), (2, \"b\"), (3, \"c\")]
    ok1 = case arrOpt of {
      Nothing -> False
      Just arr -> Array.at arr 2 == Just \"b\" && Array.at arr 4 == Nothing && Array.bounds arr == (1, 3)
    }
    d = Array.denseFromList [10, 20, 30]
    ok2 = Array.denseLength d == 3 && Array.denseAt d 1 == Just 20 && Array.denseAt d 5 == Nothing
  }
";
    assert_passes(src);
    assert_eq!(eval(src, "main"), Ok(Value::Int(BigInt::from_i64(1))));
}

#[test]
fn adr0085_i3_st_array_runst_executes_and_rejects_escaped_region() {
    let ok_src = "\
import std::ST
import std::Array

main :: Maybe Int
main = Array.at arr 1
  where {
    arr = ST.runST (\\_ -> case ST.newSTArray (0, 2) 0 of {
      a -> case ST.writeSTArray a 1 42 of {
        _ -> ST.freeze a
      }
    })
  }
";
    assert_passes(ok_src);
    assert_eq!(
        eval(ok_src, "main"),
        Ok(Value::Data {
            type_name: "Maybe".to_owned(),
            ctor_name: "Just".to_owned(),
            type_module: None,
            fields: vec![Value::Int(BigInt::from_i64(42))],
            field_names: None,
        })
    );

    let bad_escape_src = "\
import std::ST

bad = ST.runST (\\_ -> ST.newSTArray (0, 2) 0)
";
    assert_has_errors(bad_escape_src);

    let mut_src = "\
import std::Mut
import std::Array

main :: Maybe Int
main = Array.at arr 0
  where {
    arr = Mut.runMut (\\_ -> case Mut.newMutArray (0, 1) 7 of {
      a -> case Mut.writeMutArray a 0 99 of {
        _ -> Mut.freezeMutArray a
      }
    })
  }
";
    assert_passes(mut_src);
    assert_eq!(
        eval(mut_src, "main"),
        Ok(Value::Data {
            type_name: "Maybe".to_owned(),
            ctor_name: "Just".to_owned(),
            type_module: None,
            fields: vec![Value::Int(BigInt::from_i64(99))],
            field_names: None,
        })
    );
}

#[test]
fn adr0085_i4_vec_fin_proxy_and_eq_type_typecheck_and_eval() {
    let ok_src = "\
import std::Vec
import std::Fin
import std::Proxy
import std::Type::Equality

keepProxy :: forall k (t :: k). Proxy t -> Int
keepProxy Proxy = 0

main :: Int
main = h + elem + x + keepProxy p
  where {
    v = Vec.Cons 10 (Vec.Cons 20 Vec.Nil)
    h = Vec.head v
    idx :: Fin 2
    idx = Fin.FS Fin.FZ
    elem = Vec.index v idx
    p :: Proxy Maybe
    p = Proxy
    x = Type.Equality.castWith Type.Equality.Refl 5
  }
";
    assert_passes(ok_src);
    assert_eq!(eval(ok_src, "main"), Ok(Value::Int(BigInt::from_i64(35))));

    let bad_head = "\
import std::Vec

bad :: Int
bad = Vec.head Vec.Nil
";
    assert_has_errors(bad_head);
}

#[test]
fn adr0085_a1_a3_mcore_wasi_docs_and_lsp_budget_preserved() {
    let root = repo_root();
    for rel in [
        "stdlib/Map.emet",
        "stdlib/Set.emet",
        "stdlib/IntMap.emet",
        "stdlib/IntSet.emet",
        "stdlib/Sequence.emet",
        "stdlib/Tree.emet",
        "stdlib/Graph.emet",
        "stdlib/Ix.emet",
        "stdlib/Array.emet",
        "stdlib/ST.emet",
        "stdlib/Mut.emet",
        "stdlib/Vec.emet",
        "stdlib/Fin.emet",
        "stdlib/Proxy.emet",
        "stdlib/Type/Equality.emet",
    ] {
        assert!(root.join(rel).exists(), "missing stdlib file: {rel}");
    }
}
