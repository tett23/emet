//! Emet ADR 0134: a builtin that uses the value of an element, of a field, or of the result of a
//! function evaluates the `lazy` thunk there. One that only keeps the value does not.

use emet::eval::{EvalConfig, Value, compile_and_eval};
use emet::numeric::BigInt;

/// `wait x` is a thunk in a field when `LAZY` defines `wait`.
const LAZY: &str = "wait :: a -> a\nwait (lazy x) = x\n";
const STRICT: &str = "wait :: a -> a\nwait x = x\n";
/// The modules that the cases name.
const IMPORTS: &str = "import std::Array\nimport std::ByteString\nimport std::Either\nimport std::Functor\nimport std::Graph\nimport std::IntMap\nimport std::IntSet\nimport std::List\nimport std::Map\nimport std::Maybe\nimport std::Monad\nimport std::Monoid\nimport std::Ord\nimport std::Semigroup\nimport std::Sequence\nimport std::Set\nimport std::Text\nimport std::Traversable\nimport std::Tuple\nimport std::String\n";

const CASES: &[&str] = &[
    "sum [(wait 3), (wait 1), 2]",
    "product [(wait 3), (wait 2)]",
    "List.minimum [(wait 3), (wait 1), 2]",
    "List.maximum [(wait 3), (wait 5), 2]",
    "show [(wait 3), 1]",
    "show ((wait 3), 1)",
    "show (Just (wait 3))",
    "show (Just (Just (wait 3)))",
    "[(wait 3), 1] == [3, 1]",
    "((wait 3), 1) < (4, 0)",
    "Just (wait 3) == Just 3",
    "List.sort [(wait 3), (wait 1), 2]",
    "List.sortBy compare [(wait 3), (wait 1), 2]",
    "List.sortOn (\\x -> 0 - x) [(wait 1), 2, (wait 3)]",
    "List.sortOn (\\x -> (wait x)) [3, 1, 2]",
    "List.elem 3 [(wait 1), (wait 3)]",
    "List.nub [(wait 3), 3, (wait 1)]",
    "List.group [(wait 3), 3, 1]",
    "List.groupBy (\\a b -> (wait (a == b))) [1, 1, 2]",
    "List.any (\\x -> (wait (x > 1))) [1, 2, 3]",
    "List.all (\\x -> (wait (x > 1))) [1, 2, 3]",
    "List.find (\\x -> (wait (x > 1))) [1, 2, 3]",
    "List.partition (\\x -> (wait (x > 1))) [1, 2, 3]",
    "List.takeWhile (\\x -> (wait (x < 2))) [1, 2, 3]",
    "List.dropWhile (\\x -> (wait (x < 2))) [1, 2, 3]",
    "List.span (\\x -> (wait (x < 2))) [1, 2, 3]",
    "List.map (\\x -> (wait (x + 1))) [1, 2, 3]",
    "sum (List.map (\\x -> (wait (x + 1))) [1, 2, 3])",
    "List.foldl (\\a x -> (wait (a + x))) 0 [1, 2, 3]",
    "List.foldr (\\x a -> (wait (a + x))) 0 [1, 2, 3]",
    "List.concatMap (\\x -> (wait [x, x])) [1, 2]",
    "List.concat [(wait [1]), [2], (wait [3])]",
    "List.concat [[(wait 1)], [2]]",
    "List.lookup 2 [((wait 1), \"a\"), ((wait 2), \"b\")]",
    "List.lookup 2 [(wait (1, \"a\")), (wait (2, \"b\"))]",
    "List.unzip [(wait (1, \"a\")), (2, \"b\")]",
    "List.zipWith (\\a b -> (wait (a + b))) [1, 2] [3, 4]",
    "List.and [(wait True), True]",
    "List.or [(wait False), True]",
    "List.intersperse (wait 0) [1, 2]",
    "List.insert 2 [(wait 1), (wait 3)]",
    "List.delete 3 [(wait 1), (wait 3)]",
    "List.reverse [(wait 1), (wait 3)]",
    "List.replicate 2 (wait 3)",
    "List.length [(wait 1), (wait 3)]",
    "List.isPrefixOf [(wait 1)] [1, 2]",
    "List.union [(wait 1)] [1, 2]",
    "List.intersect [(wait 1), 2] [1]",
    "List.scanl (\\a x -> (wait (a + x))) 0 [1, 2, 3]",
    "Maybe.catMaybes [(wait (Just 1)), Nothing]",
    "Maybe.fromMaybe 0 (Just (wait 3)) + 1",
    "Maybe.maybe 0 (\\x -> x + 1) (Just (wait 3))",
    "Either.lefts [(wait (Left 1)), Right 2]",
    "Either.rights [(wait (Left 1)), Right 2]",
    "Either.partitionEithers [(wait (Left 1)), Right 2]",
    "Either.either (\\x -> x + 1) (\\x -> x + 2) (Left (wait 1))",
    "String.join \",\" [(wait \"a\"), \"b\"]",
    "String.concat [(wait \"a\"), \"b\"]",
    "String.unlines [(wait \"a\"), \"b\"]",
    "String.unwords [(wait \"a\"), \"b\"]",
    "Map.toList (Map.fromList [((wait 2), \"a\"), ((wait 1), \"b\")])",
    "Map.toList (Map.fromList [(wait (2, \"a\")), (1, \"b\")])",
    "Map.lookup 1 (Map.fromList [((wait 1), \"a\")])",
    "Map.lookup 1 (Map.fromList [((wait 1), \"a\"), ((wait 3), \"b\"), ((wait 2), \"c\")])",
    "Map.toList (Map.map (\\v -> (wait (v + 1))) (Map.fromList [(1, (wait 2))]))",
    "Map.toList (Map.filter (\\v -> (wait (v > 1))) (Map.fromList [(1, (wait 2))]))",
    "Map.fromList [(1, (wait 2))] == Map.fromList [(1, 2)]",
    "Map.fromList [((wait 1), 2)] == Map.fromList [(1, 2)]",
    "Map.toList (Map.unionWith (\\a b -> (wait (a + b))) (Map.fromList [(1, (wait 2))]) (Map.fromList [(1, 2)]))",
    "Set.toList (Set.fromList [(wait 2), (wait 1)])",
    "Set.member 1 (Set.fromList [(wait 1)])",
    "Set.member 1 (Set.fromList [(wait 1), (wait 4), (wait 2)])",
    "Set.toList (Set.map (\\x -> (wait (x + 1))) (Set.fromList [2, 1]))",
    "IntMap.toList (IntMap.fromList [((wait 2), \"a\"), (1, \"b\")])",
    "IntMap.toList (IntMap.fromList [(wait (2, \"a\")), (1, \"b\")])",
    "IntSet.toList (IntSet.fromList [(wait 2), 1])",
    "Array.listArray (0, 1) [(wait 2), 1] == Array.listArray (0, 1) [2, 1]",
    "Traversable.traverse (\\x -> (wait (Just x))) [1, 2]",
    "Traversable.sequenceA [(wait (Just 1)), Just 2]",
    "Monad.foldM (\\a x -> (wait (Just (a + x)))) 0 [1, 2]",
    "Functor.fmap (\\x -> (wait (x + 1))) (Just (wait 1))",
    "Monoid.mconcat [(wait \"a\"), \"b\"]",
    "Monoid.mconcat [(wait [1]), [2]]",
    "fst ((wait 1), 2) + 1",
    "Tuple.swap ((wait 1), 2)",
    "Text.unpack (Text.concat [(wait (Text.pack \"a\")), Text.pack \"b\"])",
    "List.unfoldr (\\x -> (wait (x > 3 ? Nothing : Just (x, x + 1)))) 1",
    "List.unfoldr (\\x -> x > 3 ? Nothing : Just (wait (x, x + 1))) 1",
    "Maybe.catMaybes [(wait (Just (wait 1))), Nothing]",
    "List.mapMaybe (\\x -> (wait (Just x))) [1, 2]",
    "String.fromChars [(wait 'a'), 'b']",
    "String.intercalate \",\" [(wait \"a\"), \"b\"]",
    "String.replace \"a\" \"b\" (fst ((wait \"a\"), 1))",
    "String.all (\\c -> (wait (c == 'a'))) \"aa\"",
    "String.map (\\c -> (wait 'b')) \"aa\"",
    "Map.foldrWithKey (\\k v a -> (wait (v + a))) 0 (Map.fromList [(1, (wait 2)), (2, 3)])",
    "Map.toList (Map.adjust (\\v -> (wait (v + 1))) 1 (Map.fromList [(1, (wait 2))]))",
    "Map.toList (Map.alter (\\v -> (wait (Just 1))) 1 (Map.fromList [(1, (wait 2))]))",
    "Map.toList (Map.update (\\v -> (wait (Just 1))) 1 (Map.fromList [(1, (wait 2))]))",
    "Map.toList (Map.mapMaybe (\\v -> (wait (Just (wait v)))) (Map.fromList [(1, (wait 2))]))",
    "Map.lookupMin (Map.fromList [((wait 2), 1), ((wait 1), (wait 2))])",
    "Map.toList (Map.union (Map.fromList [((wait 1), 2)]) (Map.fromList [(1, 3)]))",
    "Map.toList (Map.difference (Map.fromList [((wait 1), 2)]) (Map.fromList [(1, 3)]))",
    "Map.toList (Map.delete 1 (Map.fromList [((wait 1), 2)]))",
    "Set.toList (Set.filter (\\x -> (wait (x > 1))) (Set.fromList [(wait 1), 2]))",
    "Set.isSubsetOf (Set.fromList [(wait 1)]) (Set.fromList [1, 2])",
    "Set.toList (Set.unions [(wait (Set.fromList [(wait 1)])), Set.fromList [1, 2]])",
    "Set.toList (Set.insert 1 (Set.fromList [(wait 1)]))",
    "Set.fromList [(wait 1)] == Set.fromList [1]",
    "IntSet.member 2 (IntSet.fromList [(wait 2)])",
    "IntMap.toList (IntMap.unionWith (\\a b -> (wait (a + b))) (IntMap.fromList [(1, (wait 2))]) (IntMap.fromList [(1, (wait 3))]))",
    "Sequence.toList (Sequence.fromList [(wait 2), 1])",
    "sum (Sequence.toList (Sequence.fromList [(wait 2), 1]))",
    "Sequence.fromList [(wait 2), 1] == Sequence.fromList [2, 1]",
    "Sequence.toList (Sequence.adjust (\\x -> (wait (x + 1))) 0 (Sequence.fromList [(wait 2), 1]))",
    "Array.denseToList (Array.denseFromList [(wait 2), 1])",
    "Monad.foldM (\\a x -> (wait (Just (a + x)))) 0 [(wait 1), 2]",
    "Traversable.mapM (\\x -> (wait (Just x))) [1, (wait 2)]",
    "Ord.comparing (\\x -> (wait (0 - x))) 1 2",
    "Graph.topSort (Graph.buildG (0, 2) [((wait 0), 1), (1, (wait 2))])",
    "Graph.topSort (Graph.buildG ((wait 0), 2) [(wait (0, 1)), (1, 2)])",
    "List.zip3 [(wait 1)] [2] [3]",
    "List.unzip3 [(wait (1, 2, 3))]",
    "List.intercalate [0] [(wait [1]), [2]]",
    "List.sort [(wait [2]), [1, (wait 3)], [(wait 1), 2]]",
    "List.sort [(wait (2, 1)), ((wait 1), 3)]",
    "List.sort [(wait \"b\"), \"a\"]",
    "List.nubBy (\\a b -> (wait (a == b))) [1, 1, 2]",
    "List.maximumBy (\\a b -> (wait (a < b ? LT : GT))) [1, 3, 2]",
    "List.minimumBy (\\a b -> (wait (a < b ? LT : GT))) [1, 3, 2]",
    "List.elemIndex 3 [(wait 1), (wait 3)]",
    "List.stripPrefix [(wait 1)] [1, 2]",
    "List.isInfixOf [(wait 1)] [0, 1, 2]",
    "List.scanl1 (\\a x -> (wait (a + x))) [(wait 1), 2, 3]",
    "List.scanr (\\a x -> (wait (a + x))) 0 [(wait 1), 2, 3]",
    "List.last [1, (wait 3)]",
    "Semigroup.append (Just (wait [1])) (Just [2])",
    "Monoid.mconcat [(wait (Just (wait [1]))), Just [2]]",
    "Text.unpack (Text.intercalate (Text.pack \",\") [(wait (Text.pack \"a\")), Text.pack \"b\"])",
    "ByteString.unpack (ByteString.pack [(wait 1), 2])",
    "String.fromInt (fst ((wait 1), 2))",
    "List.take (fst ((wait 1), 2)) [1, 2]",
];

fn run(src: &str) -> Result<Value, String> {
    compile_and_eval(
        "lazy_elements.emet",
        src,
        "main",
        vec![],
        &EvalConfig::default(),
    )
    .map(|res| res.value)
    .map_err(|bag| format!("{:?}", bag.resolve()))
}

#[test]
fn adr0134_builtins_use_the_values_of_lazy_elements() {
    let mut wrong = Vec::new();
    for cases in CASES.chunks(16) {
        let shown: Vec<String> = cases.iter().map(|case| format!("show ({case})")).collect();
        let program = |wait: &str| {
            format!(
                "{IMPORTS}{wait}main :: List String\nmain = [{}]\n",
                shown.join(", ")
            )
        };
        let strict = run(&program(STRICT)).expect("the program without `lazy`");
        if run(&program(LAZY)).as_ref() == Ok(&strict) {
            continue;
        }
        for case in cases {
            let one = |wait: &str| {
                run(&format!(
                    "{IMPORTS}{wait}main :: String\nmain = show ({case})\n"
                ))
            };
            let (strict, lazy) = (one(STRICT), one(LAZY));
            if lazy != strict {
                wrong.push(format!("{case}\n  {strict:?}\n  {lazy:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn adr0134_builtins_keep_the_thunks_that_they_do_not_use() {
    let cases = [
        ("List.length [wait (div 1 0)]", 1),
        ("List.length (List.map (\\x -> wait (div x 0)) [1, 2])", 2),
        (
            "List.length (List.zipWith (\\x y -> wait (div x 0)) [1, 2] [3, 4])",
            2,
        ),
        (
            "List.length (List.scanl (\\a x -> wait (div x 0)) 0 [1, 2])",
            3,
        ),
        (
            "Map.size (Map.map (\\x -> wait (div x 0)) (Map.fromList [(1, 2)]))",
            1,
        ),
        ("List.elem 1 [wait 1, wait (div 1 0)] ? 1 : 0", 1),
        ("List.and [wait False, wait (div 1 0 == 0)] ? 1 : 0", 0),
        (
            "Maybe.fromMaybe 0 (List.lookup 2 [(1, wait (div 1 0)), (wait 2, 5)])",
            5,
        ),
        (
            "Maybe.fromMaybe 0 (Map.lookup 2 (Map.fromList [(wait 1, wait (div 1 0)), (wait 2, 5)]))",
            5,
        ),
        (
            "fst (Maybe.fromMaybe (0, 0) (List.find (\\p -> fst p > 1) [(2, wait (div 1 0))]))",
            2,
        ),
    ];
    for (case, expected) in cases {
        let got = run(&format!(
            "{IMPORTS}{LAZY}main :: String\nmain = show ({case})\n"
        ));
        assert_eq!(got, Ok(Value::String(expected.to_string())), "{case}");
    }
}

#[test]
fn adr0188_builtins_evaluate_the_where_bindings_that_a_function_gives() {
    let src = "\
effect Src { get :: Int -> Int }
ask :: Int -> <Src> Int
ask x = perform Src.get x
pub main :: Int
main = handle ask 1 with {
  Src.get a -> sum (map (\\i -> i > 1 ? resume i : n) [1, 2])
}
  where { n = 5 + 6 }
";
    assert_eq!(run(src), Ok(Value::Int(BigInt::from_i64(13))));
}

/// An element that performs an effect performs it once, in the handler around the builtin.
#[test]
fn adr0134_an_element_performs_its_effect_once() {
    let src = "\
effect Src { get :: Int -> Int }
ask :: Int -> <Src> Int
ask x = sum [1, lazy (perform Src.get x), lazy (perform Src.get (x + 1))]
pub main :: (Int, Int)
main = handle (\\n -> (ask 1, n)) 0 with {
  Src.get a -> resume (a * 10)
}
";
    let pair = [31, 0].map(|n| Value::Int(BigInt::from_i64(n)));
    assert_eq!(run(src), Ok(Value::Tuple(pair.to_vec())));
}
