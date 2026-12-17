//! Emet ADR 0091: Haskell `base` standard library parity & Emet type-system optimization.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use emet::diagnostic::{DiagnosticBag, Severity};
use emet::eval::{EvalConfig, Value, compile_and_eval};
use emet::numeric::BigInt;
use emet::stdlib::{
    all_module_names, is_std_module, lookup_qualified, parsed_stdlib_module, prelude_exports,
};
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
    if let Some(module) = parse_module("adr0091.emet", src, &mut bag) {
        let _ = check_module_with_artifacts("adr0091.emet", src, &module, &mut bag);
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
            .map(|d| format!("L{}: {}: {}", d.span().line, d.code().as_str(), d.message()))
            .collect::<Vec<_>>()
    );
}

#[track_caller]
fn assert_has_errors(src: &str) {
    let got = errors(src);
    assert!(!got.is_empty(), "{src}\nwant a type/pattern error");
}

fn eval(src: &str, entry: &str) -> Result<Value, Vec<String>> {
    compile_and_eval("adr0091.emet", src, entry, vec![], &EvalConfig::default())
        .map(|r| r.value)
        .map_err(|bag| codes(&bag))
}

fn eval_detail(src: &str, entry: &str) -> Result<Value, Vec<String>> {
    compile_and_eval("adr0091.emet", src, entry, vec![], &EvalConfig::default())
        .map(|r| r.value)
        .map_err(|bag| {
            bag.resolve()
                .iter()
                .map(|d| format!("{}: {}", d.code().as_str(), d.message()))
                .collect()
        })
}

fn eval_with_limit(src: &str, entry: &str, step_limit: u64) -> Result<Value, Vec<String>> {
    let cfg = EvalConfig {
        step_limit,
        ..EvalConfig::default()
    };
    compile_and_eval("adr0091.emet", src, entry, vec![], &cfg)
        .map(|r| r.value)
        .map_err(|bag| codes(&bag))
}

#[test]
fn adr0091_i1_total_list_nonempty_char_read_and_void_boundaries() {
    // 1. Total List functions (28 new functions), Ord.Down & Ord.comparing, NonEmpty (14 new),
    //    Char, Read.readMaybe, Bool, Either, Function.pipe & Function.fix.
    let src = "\
import std::List
import std::NonEmpty
import std::Ord
import std::Functor
import std::Vec
import std::Fin
import std::Char
import std::Read
import std::Bool
import std::Either
import std::Function

readBadInt :: Maybe Int
readBadInt = Read.readMaybe \"x\"

readGoodInt :: Maybe Int
readGoodInt = Read.readMaybe \"42\"

zeroInt :: Int
zeroInt = 0

fact :: Int -> Int
fact = Function.fix (\\self n -> (n <= (zeroInt + 1)) ? (zeroInt + 1) : (n * self (n - 1)))

emptyInts :: List Int
emptyInts = []

main :: Int
main = (listOk && emptyOk && ordOk && neOk && neSingleOk && vecFinOk && charOk && readOk && boolOk && eitherOk && fnOk) ? 1 : 0
  where {
    part = List.partition (\\x -> x % 2 == 0) [1, 2, 3, 4]
    grp = List.group [1, 1, 2, 3, 3, 3]
    grpBy = List.groupBy (\\a b -> div a 10 == div b 10) [11, 12, 21, 25]
    initsOk = List.inits [1, 2] == [[], [1], [1, 2]] && List.inits emptyInts == [[]]
    tailsOk = List.tails [1, 2] == [[1, 2], [2], []] && List.tails emptyInts == [[]]
    prefixOk = List.isPrefixOf [1, 2] [1, 2, 3]
      && not (List.isPrefixOf [1, 3] [1, 2, 3])
      && List.isSuffixOf [2, 3] [1, 2, 3]
      && List.isInfixOf [2, 3] [1, 2, 3, 4]
      && List.stripPrefix [1, 2] [1, 2, 3] == Just [3]
      && List.stripPrefix [zeroInt + 1] emptyInts == Nothing
    setOk = List.nubBy (\\a b -> a % 3 == b % 3) [1, 4, 2, 5, 3] == [1, 2, 3]
      && List.delete 2 [1, 2, 3, 2] == [1, 3, 2]
      && List.deleteBy (\\a b -> a % 2 == b % 2) 2 [1, 4, 6] == [1, 6]
      && List.union [1, 2] [2, 3, 4] == [1, 2, 3, 4]
      && List.unionBy (\\a b -> a == b) [1, 2] [2, 3] == [1, 2, 3]
      && List.intersect [1, 2, 2, 3] [2, 4] == [2, 2]
      && List.intersectBy (\\a b -> a == b) [1, 2, 3] [2, 3, 4] == [2, 3]
      && List.insert 3 [1, 2, 4, 5] == [1, 2, 3, 4, 5]
      && List.insertBy (\\a b -> Ord.ordering a b) 3 [1, 2, 4] == [1, 2, 3, 4]
      && List.sortOn (\\s -> String.length s) [\"aaa\", \"b\", \"cc\"] == [\"b\", \"cc\", \"aaa\"]
    idxOk = List.findIndex (\\x -> x > 10) [3, 12, 15] == Just 1
      && List.findIndices (\\x -> x > 10) [3, 12, 5, 15] == [1, 3]
      && List.elemIndex 2 [1, 2, 3, 2] == Just 1
      && List.elemIndex (zeroInt + 1) emptyInts == Nothing
      && List.elemIndices 2 [1, 2, 3, 2] == [1, 3]
    unfoldStart :: Int
    unfoldStart = 3
    extOk = List.minimumBy (\\a b -> Ord.ordering a b) [3, 1, 2] == Just 1
      && List.maximumBy (\\a b -> Ord.ordering a b) [3, 1, 2] == Just 3
      && List.unfoldr (\\n -> (n <= 0) ? Nothing : Just (n, n - 1)) unfoldStart == [3, 2, 1]
      && List.iterateN 4 (\\x -> x * 2) 1 == [1, 2, 4, 8]
      && List.iterateN 0 (\\x -> x + 1) 5 == []
      && List.mapMaybe (\\x -> (x > 0) ? Just (x * 10) : Nothing) [-1, 2, 0, 3] == [20, 30]
    listOk = part == ([2, 4], [1, 3])
      && grp == [[1, 1], [2], [3, 3, 3]]
      && grpBy == [[11, 12], [21, 25]]
      && initsOk && tailsOk && prefixOk && setOk && idxOk && extOk
    emptyOk = List.minimumBy (\\a b -> Ord.ordering a b) emptyInts == Nothing
      && List.maximumBy (\\a b -> Ord.ordering a b) emptyInts == Nothing

    downs = [Ord.Down 1, Ord.Down 3, Ord.Down 2]
    sortedDown = List.sort downs
    ordOk = Ord.getDown (Ord.Down 9) == 9
      && Ord.Down 1 > Ord.Down 2
      && Ord.ordering (Ord.Down 1) (Ord.Down 2) == Ord.GT
      && Ord.min (Ord.Down 1) (Ord.Down 2) == Ord.Down 2
      && Ord.max (Ord.Down 1) (Ord.Down 2) == Ord.Down 1
      && List.map Ord.getDown sortedDown == [3, 2, 1]
      && Ord.comparing String.length \"ab\" \"cde\" == Ord.LT
      && Ord.getDown (Functor.fmap (\\x -> x + 1) (Ord.Down 10)) == 11

    ne = NonEmpty.NonEmpty 3 [1, 2, 2]
    neOk = NonEmpty.last ne == 2
      && NonEmpty.init ne == [3, 1, 2]
      && NonEmpty.length ne == 4
      && NonEmpty.toList (NonEmpty.reverse ne) == [2, 2, 1, 3]
      && NonEmpty.toList (NonEmpty.map (\\x -> x * 2) ne) == [6, 2, 4, 4]
      && NonEmpty.foldl1 (\\a b -> a + b) ne == 8
      && NonEmpty.foldr1 (\\a b -> a - b) (NonEmpty.NonEmpty (zeroInt + 10) [3, (-1)]) == 6
      && NonEmpty.minimum ne == 1
      && NonEmpty.maximum ne == 3
      && NonEmpty.toList (NonEmpty.cons 9 ne) == [9, 3, 1, 2, 2]
      && NonEmpty.uncons ne == (3, Just (NonEmpty.NonEmpty 1 [2, 2]))
      && NonEmpty.toList (NonEmpty.append (NonEmpty.NonEmpty 1 [2]) (NonEmpty.NonEmpty 3 [])) == [1, 2, 3]
      && NonEmpty.toList (NonEmpty.sort1 ne) == [1, 2, 2, 3]
      && NonEmpty.length (NonEmpty.group1 ne) == 3

    ne1 = NonEmpty.NonEmpty 42 []
    neSingleOk = NonEmpty.last ne1 == 42
      && NonEmpty.init ne1 == []
      && NonEmpty.toList (NonEmpty.reverse ne1) == [42]
      && NonEmpty.minimum ne1 == 42
      && NonEmpty.maximum ne1 == 42
      && NonEmpty.uncons ne1 == (42, Nothing)
      && NonEmpty.toList (NonEmpty.sort1 ne1) == [42]
      && NonEmpty.length (NonEmpty.group1 ne1) == 1

    v1 = Vec.Cons 10 Vec.Nil
    v0 = Vec.Nil
    vecFinOk = Vec.toList (Vec.init (Vec.Cons 42 Vec.Nil)) == []
      && Vec.last (Vec.Cons 42 Vec.Nil) == 42
      && Vec.safeIndex v1 0 == Just 10
      && Vec.safeIndex v1 1 == Nothing
      && Vec.safeIndex v1 (-1) == Nothing
      && Vec.safeIndex v0 0 == Nothing
      && Fin.fromIntBounded (Fin.SS Fin.SZ) (-1) == Nothing
      && Fin.fromIntBounded (Fin.SS Fin.SZ) 1 == Nothing
      && Fin.fromIntBounded (Fin.SS Fin.SZ) 0 == Just Fin.FZ
      && Fin.toInt (Fin.weaken Fin.FZ) == 0

    charOk = Char.isHexDigit 'f' && Char.isHexDigit 'A' && not (Char.isHexDigit 'g')
      && Char.isOctDigit '7' && not (Char.isOctDigit '8')
      && Char.isControl '\\n' && not (Char.isControl 'a')
      && Char.isPrint 'a' && not (Char.isPrint '\\n')
      && Char.digitToInt 'f' == Just 15
      && Char.digitToInt 'F' == Just 15
      && Char.digitToInt 'g' == Nothing
      && Char.intToDigit 0 == Just '0'
      && Char.intToDigit 15 == Just 'f'
      && Char.intToDigit 16 == Nothing
      && Char.intToDigit (-1) == Nothing

    readOk = readGoodInt == Just 42 && readBadInt == Nothing

    boolOk = Bool.bool \"no\" \"yes\" False == \"no\"
      && Bool.bool \"no\" \"yes\" True == \"yes\"
      && Bool.not True == False

    eithers = [Either.Left 1, Either.Right \"a\", Either.Left 2]
    leftInt :: Either Int String
    leftInt = Either.Left (zeroInt + 7)
    leftFive :: Either Int String
    leftFive = Either.Left (zeroInt + 5)
    expectedFifteen :: Either Int String
    expectedFifteen = Either.Left (zeroInt + 15)
    eitherOk = Either.partitionEithers eithers == ([1, 2], [\"a\"])
      && Either.mapLeft (\\x -> x + 10) leftFive == expectedFifteen
      && Either.fromLeftWith (\\s -> String.length s) (Either.Right \"abc\") == 3
      && Either.fromLeftWith (\\s -> String.length s) leftInt == 7
      && Either.fromRightWith (\\n -> n * 2) (Either.Left 4) == 8

    fnOk = Function.pipe 5 (\\x -> x * 3) == 15 && fact 5 == 120
  }
";
    assert_passes(src);
    assert_eq!(
        eval_detail(src, "main"),
        Ok(Value::Int(BigInt::from_i64(1)))
    );

    // 2. Step limit E04100 on infinite unfoldr & infinite fix.
    let inf_unfold = "\
import std::List
main :: List Int
main = List.unfoldr (\\n -> Just (n, n + 1)) 0
";
    assert_eq!(
        eval_with_limit(inf_unfold, "main", 200),
        Err(vec!["E04100".to_owned()])
    );

    let inf_fix = "\
import std::Function
emptyInts :: List Int
emptyInts = []

main :: Int
main = Function.fix (\\self n -> self (n + 1)) 0
";
    assert_eq!(
        eval_with_limit(inf_fix, "main", 200),
        Err(vec!["E04100".to_owned()])
    );

    // 3. Void exhaustiveness (`case v of {}`, `absurd` pattern `()`, `Void.absurd`, `Void.vacuous`).
    let void_ok = "\
import std::Void
import std::Maybe

fromVoidCase :: Void -> Int
fromVoidCase v = case v of {}

fromVoidAbsurdPat :: Void -> Int
fromVoidAbsurdPat () = 0

useVoid :: Maybe Void -> Maybe Int
useVoid mv = Void.vacuous mv

useAbsurd :: Maybe Void -> Maybe Int
useAbsurd mv = Maybe.map Void.absurd mv

emptyInts :: List Int
emptyInts = []

main :: Int
main = (useVoid Nothing == Nothing && useAbsurd Nothing == Nothing) ? 1 : 0
";
    assert_passes(void_ok);
    assert_eq!(eval(void_ok, "main"), Ok(Value::Int(BigInt::from_i64(1))));

    // Absurd pattern `()` on inhabited type must still fail with E02108.
    let inhabited_absurd = "\
bad :: Int -> Int
bad () = 0
";
    assert!(errors(inhabited_absurd).contains(&"E02108".to_owned()));
}

#[test]
fn adr0091_i2_standard_effects_and_effect_polymorphic_combinators() {
    // 1. Standard effects (Reader, State, Writer, Except) & alias imports, plus `<|e>` combinators.
    let src = "\
import std::Effect
import std::Maybe
import std::Either
import std::Tuple
import std::Functor
import std::Applicative
import std::Monad
import std::Foldable
import std::Traversable
import std::List
import std::NonEmpty
import std::Ord
import std::Vec
import std::Function

emptyStrWriter :: (Int, String)
emptyStrWriter = Effect.runWriter (\\_ -> 99)

tick :: Int -> <State Int> Int
tick x = case perform get () of {
  s -> case perform put (s + 1) of {
    () -> x + s
  }
}

emptyInts :: List Int
emptyInts = []

main :: Int
main = (effOk && combOk && sortOnOk && vecOk && listEffOk) ? 1 : 0
  where {
    zeroInt :: Int
    zeroInt = 0

    rRes = Effect.runReader 10 (\\_ ->
      case Effect.asks (\\r -> r + 5) of {
        a -> case Effect.local (\\r -> r * 2) (\\_ -> perform ask ()) of {
          b -> a + b
        }
      }
    )

    sPair = Effect.runState 1 (\\_ ->
      case Effect.modify (\\s -> s + 4) of {
        () -> case Effect.gets (\\s -> s * 3) of {
          v -> case perform put (v + 1) of {
            () -> v
          }
        }
      }
    )
    sEval = Effect.evalState 5 (\\_ -> perform get ())
    sExec = Effect.execState 5 (\\_ -> Effect.modify (\\s -> s + 2))

    wPair = Effect.runWriter (\\_ ->
      case perform tell [1] of {
        () -> case Effect.listen (\\_ -> case perform tell [2, 3] of { () -> 42 }) of {
          (v, sub) -> case perform tell [4] of {
            () -> v + List.length sub
          }
        }
      }
    )
    wExec :: List Int
    wExec = Effect.execWriter (\\_ -> perform tell [10, 20])

    ex1 :: Either String Int
    ex1 = Effect.runExcept (\\_ ->
      Effect.catchError (\\_ -> perform throwError \"oops\") (\\msg -> String.length msg)
    )
    ex2 :: Either Int String
    ex2 = Effect.runExcept (\\_ -> Effect.rethrowEither (Either.Left (zeroInt + 77)))
    expectedEx2 :: Either Int String
    expectedEx2 = Either.Left (zeroInt + 77)

    effOk = rRes == 35
      && sPair == (15, 16)
      && sEval == 5
      && sExec == 7
      && wPair == (44, [1, 2, 3, 4])
      && wExec == [10, 20]
      && emptyStrWriter == (99, \"\")
      && ex1 == Either.Right 4
      && ex2 == expectedEx2

    combState = Effect.runState zeroInt (\\_ ->
      case Maybe.maybe zeroInt tick (Just 10) of {
        a -> case Either.either tick (\\y -> tick (y * 2)) (Either.Right 5) of {
          b -> case Tuple.curry (\\(x, y) -> tick (x + y)) 3 4 of {
            c -> case Tuple.uncurry (\\x y -> tick (x * y)) (2, 3) of {
              d -> case Monad.foldM (\\acc x -> Just (tick (acc + x))) zeroInt [1, 2] of {
                mAcc -> case Monad.filterM (\\x -> Just (tick x > 10)) [5, 10] of {
                  mFilt -> case Foldable.for_ [1, 2] (\\x -> Just (tick x)) of {
                    _ -> case Traversable.for (Just 7) (\\x -> [tick x]) of {
                      tRes -> (a, b, c, d, mAcc, mFilt, tRes)
                    }
                  }
                }
              }
            }
          }
        }
      }
    )

    pureCombs = Functor.void [1, 2] == [(), ()]
      && Functor.replace 9 (Just \"a\") == Just 9
      && Applicative.when False Nothing == Just ()
      && Applicative.unless True (Either.Left \"x\") == Either.Right ()
      && Monad.join (Just (Just 42)) == Just 42
      && Monad.bindFlip (\\x -> Just (x + 1)) (Just 4) == Just 5
      && Monad.kleisli (\\x -> Just (x + 1)) (\\y -> Just (y * 2)) 3 == Just 8
      && Monad.replicateM 3 (Just 7) == Just [7, 7, 7]
      && Monad.forM [1, 2] (\\x -> Just (x + 10)) == Just [11, 12]
      && Foldable.traverse_ (\\x -> Just x) [1, 2] == Just ()
      && Foldable.sequenceA_ [Just 1, Just 2] == Just ()
      && Either.fromLeftWith (\\r -> r + 1) (Either.Left 5) == 5
      && Either.fromRightWith (\\l -> l + 1) (Either.Left 5) == 6

    combOk = combState == ((10, 11, 9, 9, Just 12, Just [5, 10], [Just 17]), 11) && pureCombs

    -- Schwartzian transform: List.sortOn on length 3 invokes projection exactly 3 times.
    sortOnRes = Effect.runState zeroInt (\\_ ->
      List.sortOn (\\x -> case tick 0 of { _ -> 0 - x }) [1, 3, 2]
    )
    sortOnOk = sortOnRes == ([3, 2, 1], 3)

    vecRes = Effect.runReader 100 (\\_ ->
      Effect.runState zeroInt (\\_ ->
        Vec.map (\\x -> x + perform ask () + tick 0) (Vec.Cons 1 (Vec.Cons 2 Vec.Nil))
      )
    )
    vecOk = case vecRes of {
      (v, st) -> Vec.toList v == [101, 103] && st == 2
    }

    listEffRes = Effect.runState zeroInt (\\_ ->
      case List.mapMaybe (\\x -> (x > 0) ? Just (tick x) : Nothing) [-1, 5, 6] of {
        mm -> case NonEmpty.map tick (NonEmpty.NonEmpty 10 [20]) of {
          neMapped -> case Ord.comparing (\\x -> tick x) 1 2 of {
            o -> (mm, NonEmpty.toList neMapped, o)
          }
        }
      }
    )
    listEffOk = listEffRes == (([5, 7], [12, 23], Ord.LT), 6)
  }
";
    assert_passes(src);
    assert_eq!(
        eval_detail(src, "main"),
        Ok(Value::Int(BigInt::from_i64(1)))
    );

    // Alias import Control.Monad.State works identically to std::Effect.
    let alias_src = "\
import std::Control::Monad::State

main :: (Int, Int)
main = Effect.runState 10 (\\_ -> case Effect.modify (\\s -> s + 5) of { () -> perform get () })
";
    assert_passes(alias_src);
}

#[test]
fn adr0091_i3_dependent_vec_fin_and_effectful_bracket_safety() {
    // 1. Static type rejections on Vec / Fin / SNat mismatches.
    for bad_src in [
        "import std::Vec\nbad = Vec.init Vec.Nil\n",
        "import std::Vec\nbad = Vec.last Vec.Nil\n",
        "import std::Vec\nbad = Vec.zip (Vec.Cons 1 Vec.Nil) Vec.Nil\n",
        "import std::Vec\nimport std::Fin\nbad = Vec.index (Vec.Cons 1 Vec.Nil) (Fin.FS Fin.FZ)\n",
        "import std::Vec\nbad = Vec.withReplicate 2 0 (\\v -> v)\n",
        "import std::Fin\nbad = Fin.absurd0 Fin.FZ\n",
    ] {
        assert_has_errors(bad_src);
    }

    // 2. Positive dependent Vec / Fin / SNat + bracket / bracketEither / bracketExcept.
    let src = "\
import std::Vec
import std::Fin
import std::Function
import std::Effect
import std::Either

logEvent :: String -> <State (List String)> Unit
logEvent msg = Effect.modify (\\xs -> xs ++ [msg])

emptyInts :: List Int
emptyInts = []

main :: Int
main = (vecOk && b1Ok && b2Ok && b3Ok) ? 1 : 0
  where {
    v3 = Vec.replicate (Fin.SS (Fin.SS (Fin.SS Fin.SZ))) 7
    v3b = Vec.snoc (Vec.Cons 1 (Vec.Cons 2 Vec.Nil)) 3
    zipped = Vec.zip v3 v3b
    rev = Vec.reverse v3b
    dynSome = Vec.withReplicate 3 10 (\\v -> Vec.foldl (\\a b -> a + b) 0 v)
    dynNeg = Vec.withReplicate (-1) 10 (\\v -> Vec.length v)
    initZero :: Int
    initZero = 0
    vecOk = Vec.length v3 == 3
      && Vec.toList rev == [3, 2, 1]
      && Vec.toList zipped == [(7, 1), (7, 2), (7, 3)]
      && Vec.foldr (\\a b -> a - b) initZero (Vec.Cons 10 (Vec.Cons 3 Vec.Nil)) == 7
      && dynSome == Just 30
      && dynNeg == Nothing

    b1 = Effect.runState [] (\\_ ->
      Function.bracket
        (\\_ -> case logEvent \"acq\" of { () -> 42 })
        (\\r -> logEvent (\"rel:\" ++ show r))
        (\\r -> case logEvent \"use\" of { () -> r + 1 })
    )
    b1Ok = b1 == (43, [\"acq\", \"use\", \"rel:42\"])

    b2 = Effect.runState [] (\\_ ->
      Function.bracketEither
        (\\_ -> case logEvent \"acq\" of { () -> 10 })
        (\\r -> logEvent (\"rel:\" ++ show r))
        (\\_ -> case logEvent \"fail-left\" of { () -> Either.Left \"bad\" })
    )
    b2Ok = b2 == (Either.Left \"bad\", [\"acq\", \"fail-left\", \"rel:10\"])

    b3 = Effect.runState [] (\\_ ->
      Effect.runExcept (\\_ ->
        Function.bracketExcept
          (\\_ -> case logEvent \"acq\" of { () -> 5 })
          (\\r -> logEvent (\"rel:\" ++ show r))
          (\\_ -> case logEvent \"before-throw\" of { () -> perform throwError \"boom\" })
      )
    )
    b3Ok = b3 == (Either.Left \"boom\", [\"acq\", \"before-throw\", \"rel:5\"])
  }
";
    assert_passes(src);
    assert_eq!(
        eval_detail(src, "main"),
        Ok(Value::Int(BigInt::from_i64(1)))
    );
}

#[test]
fn adr0091_i4_a1_a3_compat_wasi_docs_and_budgets_preserved() {
    let root = repo_root();

    // 1. Unqualified Prelude remains 124 functions; new modules are non-Prelude.
    assert_eq!(prelude_exports().len(), 124);
    for (mod_name, fn_name) in [
        ("Effect", "runState"),
        ("Bool", "bool"),
        ("Void", "absurd"),
        ("Ord", "comparing"),
        ("List", "sortOn"),
        ("NonEmpty", "sort1"),
        ("Vec", "withReplicate"),
        ("Fin", "weaken"),
        ("Function", "bracketExcept"),
        ("Char", "digitToInt"),
        ("Read", "readMaybe"),
    ] {
        let sig = lookup_qualified(mod_name, fn_name)
            .unwrap_or_else(|| panic!("missing {mod_name}.{fn_name}"));
        assert!(
            !sig.prelude_unqualified,
            "{mod_name}.{fn_name} must not leak into unqualified Prelude"
        );
    }

    // 2. New modules registered & embedded stdlib modules parse cleanly.
    let mod_names = all_module_names();
    for m in ["Effect", "Bool", "Void"] {
        assert!(mod_names.contains(&m), "missing std module {m}");
        assert!(is_std_module(&[m.to_owned()]));
        assert!(
            parsed_stdlib_module(m).is_some(),
            "stdlib/{m}.emet failed to parse"
        );
        assert!(root.join(format!("stdlib/{m}.emet")).exists());
    }

    // 3. Local `effect State s` without importing std::Effect does not trigger E02104.
    let local_state_src = "\
effect State s {
  get :: Unit -> s
  put :: s -> Unit
}

emptyInts :: List Int
emptyInts = []

main :: Int
main = handle (case perform get () of { x -> case perform put (x + 1) of { () -> perform get () } }) with {
  return v -> v
  get () -> resume 10
  put _ -> resume ()
}
";
    assert_passes(local_state_src);
    assert_eq!(
        eval(local_state_src, "main"),
        Ok(Value::Int(BigInt::from_i64(10)))
    );

    // 4. wasm32-wasip1 library build check when target is installed.
    let has_wasi = Command::new("rustup")
        .args(["target", "list", "--installed"])
        .output()
        .is_ok_and(|o| {
            o.status.success()
                && String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .any(|l| l.trim() == "wasm32-wasip1")
        });
    if has_wasi {
        let mut cmd = Command::new("cargo");
        cmd.args(["check", "--target", "wasm32-wasip1", "--lib", "--locked"])
            .current_dir(&root);
        let wasi = cmd.output().expect("run cargo check wasm32-wasip1");
        assert!(
            wasi.status.success(),
            "wasm32-wasip1 check failed:\n{}",
            String::from_utf8_lossy(&wasi.stderr)
        );
    }

    // 5. ADR 0091 Status: accepted, docs/specifications.md, README.md, README.ja.md synced.
    let adr0091 =
        fs::read_to_string(root.join("docs/adr/0091-haskell-base-stdlib-parity-for-emet.md"))
            .expect("read ADR 0091");
    assert!(
        adr0091.lines().any(|l| l.trim() == "Status: accepted"),
        "ADR 0091 must have Status: accepted"
    );
    let specs = fs::read_to_string(root.join("docs/specifications.md")).expect("read specs");
    let readme = fs::read_to_string(root.join("README.md")).expect("read README.md");
    let readme_ja = fs::read_to_string(root.join("README.ja.md")).expect("read README.ja.md");
    assert!(specs.contains("0091-haskell-base-stdlib-parity-for-emet.md"));
    assert!(specs.contains("Effect") && specs.contains("Void") && specs.contains("bracketExcept"));
    assert!(readme.contains("0091-haskell-base-stdlib-parity-for-emet.md"));
    assert!(readme_ja.contains("0091-haskell-base-stdlib-parity-for-emet.md"));
}
