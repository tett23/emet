//! Haskell-aligned standard library module catalog and signature specifications
//! for `emet` (ADR 0007).
//!
//! Excludes `IO`, `unsafePerformIO`, `Float`, `Double`, `Floating`, and `RealFloat`.
//! All external side effects are expressed via Koka-style algebraic effect rows.

/// Canonical exported signature metadata for a standard library item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StdExportSig {
    pub module: &'static str,
    pub name: &'static str,
    pub canonical: &'static str,
    pub signature: &'static str,
    pub is_effectful: bool,
    pub effect_row: Option<&'static str>,
    pub arity: usize,
    pub prelude_unqualified: bool,
}

const ALL_STD_MODULES: &[&str] = &[
    "Prelude",
    "Eq",
    "Ord",
    "Show",
    "Read",
    "Enum",
    "Bounded",
    "Num",
    "Real",
    "Integral",
    "Fractional",
    "RealFrac",
    "Semigroup",
    "Monoid",
    "Functor",
    "Applicative",
    "Monad",
    "MonadFail",
    "Foldable",
    "Traversable",
    "List",
    "NonEmpty",
    "Char",
    "String",
    "Symbol",
    "Bytes",
    "Map",
    "Set",
    "Maybe",
    "Either",
    "Function",
    "Tuple",
    "Int",
    "Word",
    "Bits",
    "Ratio",
    "File",
    "Dir",
    "Path",
    "Env",
    "Exit",
    "Timeout",
    "Process",
    "Time",
    "Net",
    "Console",
    "Clock",
];

/// Returns all canonical standard library module names.
#[must_use]
pub const fn all_module_names() -> &'static [&'static str] {
    ALL_STD_MODULES
}

/// Returns `true` when `segments` (after `std::`) refers to a built-in standard module.
#[must_use]
pub fn is_std_module(segments: &[String]) -> bool {
    let joined = segments.join("::");
    matches!(
        joined.as_str(),
        "Prelude"
            | "Eq"
            | "Ord"
            | "Show"
            | "Read"
            | "Enum"
            | "Bounded"
            | "Num"
            | "Real"
            | "Integral"
            | "Fractional"
            | "RealFrac"
            | "Semigroup"
            | "Monoid"
            | "Functor"
            | "Applicative"
            | "Monad"
            | "MonadFail"
            | "Foldable"
            | "Traversable"
            | "List"
            | "NonEmpty"
            | "Char"
            | "String"
            | "Symbol"
            | "Bytes"
            | "Map"
            | "Set"
            | "Maybe"
            | "Either"
            | "Function"
            | "Tuple"
            | "Int"
            | "Word"
            | "Bits"
            | "Ratio"
            | "File"
            | "Dir"
            | "Path"
            | "Env"
            | "Exit"
            | "Timeout"
            | "Process"
            | "Time"
            | "Net"
            | "Console"
            | "Clock"
            | "Test"
            | "Test::Assert"
            | "Test::Spec"
            | "Test::Prop"
            | "Test::Prop::Exhaustive"
            | "Test::Prop::StateMachine"
            | "Test::Golden"
            | "Test::Doc"
            | "Data::List"
            | "Data::List::NonEmpty"
            | "Data::Maybe"
            | "Data::Either"
            | "Data::Tuple"
            | "Data::Function"
            | "Data::Char"
            | "Data::Map"
            | "Data::Set"
            | "Data::String"
            | "Data::Bytes"
            | "Data::Int"
            | "Data::Word"
            | "Data::Bits"
            | "Data::Ratio"
            | "Data::Semigroup"
            | "Data::Monoid"
            | "Data::Functor"
            | "Data::Foldable"
            | "Data::Traversable"
            | "Control::Monad"
            | "Control::Monad::Fail"
            | "Control::Applicative"
            | "Control::Functor"
            | "System::File"
            | "System::Dir"
            | "System::Path"
            | "System::Env"
            | "System::Exit"
            | "System::Timeout"
            | "System::Process"
            | "System::Time"
            | "System::Net"
            | "System::Console"
            | "System::Clock"
    )
}

/// Normalizes hierarchical aliases like `Data.List` or `System.File` to canonical module names.
#[must_use]
pub fn normalize_module_name(module: &str) -> &str {
    match module {
        "Data.List" | "Data::List" => "List",
        "Data.List.NonEmpty" | "Data::List::NonEmpty" => "NonEmpty",
        "Data.Maybe" | "Data::Maybe" => "Maybe",
        "Data.Either" | "Data::Either" => "Either",
        "Data.Tuple" | "Data::Tuple" => "Tuple",
        "Data.Function" | "Data::Function" => "Function",
        "Data.Char" | "Data::Char" => "Char",
        "Data.String" | "Data::String" => "String",
        "Data.Bytes" | "Data::Bytes" => "Bytes",
        "Data.Map" | "Data::Map" => "Map",
        "Data.Set" | "Data::Set" => "Set",
        "Data.Int" | "Data::Int" => "Int",
        "Data.Word" | "Data::Word" => "Word",
        "Data.Bits" | "Data::Bits" => "Bits",
        "Data.Ratio" | "Data::Ratio" => "Ratio",
        "Data.Semigroup" | "Data::Semigroup" => "Semigroup",
        "Data.Monoid" | "Data::Monoid" => "Monoid",
        "Data.Functor" | "Data::Functor" | "Control.Functor" | "Control::Functor" => "Functor",
        "Data.Foldable" | "Data::Foldable" => "Foldable",
        "Data.Traversable" | "Data::Traversable" => "Traversable",
        "Control.Monad" | "Control::Monad" => "Monad",
        "Control.Monad.Fail" | "Control::Monad::Fail" => "MonadFail",
        "Control.Applicative" | "Control::Applicative" => "Applicative",
        "System.File" | "System::File" => "File",
        "System.Dir" | "System::Dir" => "Dir",
        "System.Path" | "System::Path" => "Path",
        "System.Env" | "System::Env" => "Env",
        "System.Exit" | "System::Exit" => "Exit",
        "System.Timeout" | "System::Timeout" => "Timeout",
        "System.Process" | "System::Process" => "Process",
        "System.Time" | "System::Time" => "Time",
        "System.Net" | "System::Net" => "Net",
        "System.Console" | "System::Console" => "Console",
        "System.Clock" | "System::Clock" => "Clock",
        other => other,
    }
}

const fn pure_fn(
    module: &'static str,
    name: &'static str,
    canonical: &'static str,
    signature: &'static str,
    arity: usize,
    prelude_unqualified: bool,
) -> StdExportSig {
    StdExportSig {
        module,
        name,
        canonical,
        signature,
        is_effectful: false,
        effect_row: None,
        arity,
        prelude_unqualified,
    }
}

const fn eff_fn(
    module: &'static str,
    name: &'static str,
    canonical: &'static str,
    signature: &'static str,
    effect_row: &'static str,
    arity: usize,
) -> StdExportSig {
    StdExportSig {
        module,
        name,
        canonical,
        signature,
        is_effectful: true,
        effect_row: Some(effect_row),
        arity,
        prelude_unqualified: false,
    }
}

const STD_EXPORTS: &[StdExportSig] = &[
    // ---- Prelude ----
    pure_fn("Prelude", "id", "Function.id", "a -> a", 1, true),
    pure_fn("Prelude", "const", "Function.const", "a -> b -> a", 2, true),
    pure_fn(
        "Prelude",
        "flip",
        "Function.flip",
        "(a -> b -> c) -> b -> a -> c",
        3,
        true,
    ),
    pure_fn(
        "Prelude",
        "compose",
        "Function.compose",
        "(b -> c) -> (a -> b) -> a -> c",
        3,
        true,
    ),
    pure_fn("Prelude", "fst", "Tuple.fst", "(a, b) -> a", 1, true),
    pure_fn("Prelude", "snd", "Tuple.snd", "(a, b) -> b", 1, true),
    pure_fn(
        "Prelude",
        "curry",
        "Tuple.curry",
        "((a, b) -> c) -> a -> b -> c",
        3,
        true,
    ),
    pure_fn(
        "Prelude",
        "uncurry",
        "Tuple.uncurry",
        "(a -> b -> c) -> (a, b) -> c",
        2,
        true,
    ),
    pure_fn(
        "Prelude",
        "maybe",
        "Maybe.maybe",
        "b -> (a -> b) -> Maybe a -> b",
        3,
        true,
    ),
    pure_fn(
        "Prelude",
        "fromMaybe",
        "Maybe.fromMaybe",
        "a -> Maybe a -> a",
        2,
        true,
    ),
    pure_fn(
        "Prelude",
        "isJust",
        "Maybe.isJust",
        "Maybe a -> Bool",
        1,
        true,
    ),
    pure_fn(
        "Prelude",
        "isNothing",
        "Maybe.isNothing",
        "Maybe a -> Bool",
        1,
        true,
    ),
    pure_fn(
        "Prelude",
        "either",
        "Either.either",
        "(a -> c) -> (b -> c) -> Either a b -> c",
        3,
        true,
    ),
    pure_fn(
        "Prelude",
        "isLeft",
        "Either.isLeft",
        "Either a b -> Bool",
        1,
        true,
    ),
    pure_fn(
        "Prelude",
        "isRight",
        "Either.isRight",
        "Either a b -> Bool",
        1,
        true,
    ),
    pure_fn(
        "Prelude",
        "map",
        "List.map",
        "(a -> <|e> b) -> List a -> <|e> List b",
        2,
        true,
    ),
    pure_fn(
        "Prelude",
        "foldl'",
        "List.foldl'",
        "(b -> a -> <|e> b) -> b -> List a -> <|e> b",
        3,
        true,
    ),
    pure_fn(
        "Prelude",
        "foldl",
        "List.foldl'",
        "(b -> a -> <|e> b) -> b -> List a -> <|e> b",
        3,
        true,
    ),
    pure_fn(
        "Prelude",
        "foldr",
        "List.foldr",
        "(a -> b -> <|e> b) -> b -> List a -> <|e> b",
        3,
        true,
    ),
    pure_fn(
        "Prelude",
        "select",
        "List.select",
        "(a -> <|e> Bool) -> List a -> <|e> List a",
        2,
        true,
    ),
    pure_fn("Prelude", "length", "List.length", "List a -> Int", 1, true),
    pure_fn("Prelude", "null", "List.null", "List a -> Bool", 1, true),
    pure_fn("Prelude", "head", "List.head", "List a -> Maybe a", 1, true),
    pure_fn(
        "Prelude",
        "tail",
        "List.tail",
        "List a -> Maybe (List a)",
        1,
        true,
    ),
    pure_fn(
        "Prelude",
        "reverse",
        "List.reverse",
        "List a -> List a",
        1,
        true,
    ),
    pure_fn(
        "Prelude",
        "concat",
        "List.concat",
        "List (List a) -> List a",
        1,
        true,
    ),
    pure_fn(
        "Prelude",
        "concatMap",
        "List.concatMap",
        "(a -> <|e> List b) -> List a -> <|e> List b",
        2,
        true,
    ),
    pure_fn(
        "Prelude",
        "take",
        "List.take",
        "Int -> List a -> List a",
        2,
        true,
    ),
    pure_fn(
        "Prelude",
        "drop",
        "List.drop",
        "Int -> List a -> List a",
        2,
        true,
    ),
    pure_fn(
        "Prelude",
        "elem",
        "List.elem",
        "Eq a => a -> List a -> Bool",
        2,
        true,
    ),
    pure_fn(
        "Prelude",
        "zip",
        "List.zip",
        "List a -> List b -> List (a, b)",
        2,
        true,
    ),
    pure_fn(
        "Prelude",
        "zipWith",
        "List.zipWith",
        "(a -> b -> <|e> c) -> List a -> List b -> <|e> List c",
        3,
        true,
    ),
    pure_fn(
        "Prelude",
        "any",
        "List.any",
        "(a -> <|e> Bool) -> List a -> <|e> Bool",
        2,
        true,
    ),
    pure_fn(
        "Prelude",
        "all",
        "List.all",
        "(a -> <|e> Bool) -> List a -> <|e> Bool",
        2,
        true,
    ),
    pure_fn("Prelude", "sum", "List.sum", "List Int -> Int", 1, true),
    pure_fn(
        "Prelude",
        "product",
        "List.product",
        "List Int -> Int",
        1,
        true,
    ),
    pure_fn("Prelude", "and", "List.and", "List Bool -> Bool", 1, true),
    pure_fn("Prelude", "or", "List.or", "List Bool -> Bool", 1, true),
    pure_fn("Prelude", "min", "Ord.min", "Ord a => a -> a -> a", 2, true),
    pure_fn("Prelude", "max", "Ord.max", "Ord a => a -> a -> a", 2, true),
    pure_fn("Prelude", "abs", "Int.abs", "Int -> Int", 1, true),
    pure_fn("Prelude", "negate", "Int.negate", "Int -> Int", 1, true),
    pure_fn("Prelude", "even", "Integral.even", "Int -> Bool", 1, true),
    pure_fn("Prelude", "odd", "Integral.odd", "Int -> Bool", 1, true),
    pure_fn(
        "Prelude",
        "gcd",
        "Integral.gcd",
        "Int -> Int -> Int",
        2,
        true,
    ),
    pure_fn(
        "Prelude",
        "lcm",
        "Integral.lcm",
        "Int -> Int -> Int",
        2,
        true,
    ),
    pure_fn(
        "Prelude",
        "quot",
        "Integral.quot",
        "Int -> Int -> Int",
        2,
        true,
    ),
    pure_fn(
        "Prelude",
        "rem",
        "Integral.rem",
        "Int -> Int -> Int",
        2,
        true,
    ),
    pure_fn(
        "Prelude",
        "div",
        "Integral.div",
        "Int -> Int -> Int",
        2,
        true,
    ),
    pure_fn(
        "Prelude",
        "mod",
        "Integral.mod",
        "Int -> Int -> Int",
        2,
        true,
    ),
    pure_fn("Prelude", "not", "not", "Bool -> Bool", 1, true),
    pure_fn("Prelude", "eq", "eq", "Eq a => a -> a -> Bool", 2, true),
    pure_fn(
        "Prelude",
        "compare",
        "compare",
        "Ord a => a -> a -> Int",
        2,
        true,
    ),
    pure_fn("Prelude", "show", "show", "Show a => a -> String", 1, true),
    // ---- Eq / Ord / Show / Read / Enum / Bounded / Num / Real / Integral / Fractional / RealFrac ----
    pure_fn("Eq", "eq", "eq", "Eq a => a -> a -> Bool", 2, false),
    pure_fn("Eq", "neq", "Eq.neq", "Eq a => a -> a -> Bool", 2, false),
    pure_fn(
        "Ord",
        "compare",
        "compare",
        "Ord a => a -> a -> Int",
        2,
        false,
    ),
    pure_fn(
        "Ord",
        "ordering",
        "Ord.ordering",
        "Ord a => a -> a -> Ordering",
        2,
        false,
    ),
    pure_fn("Ord", "min", "Ord.min", "Ord a => a -> a -> a", 2, false),
    pure_fn("Ord", "max", "Ord.max", "Ord a => a -> a -> a", 2, false),
    pure_fn("Show", "show", "show", "Show a => a -> String", 1, false),
    pure_fn(
        "Read",
        "readInt",
        "Read.readInt",
        "String -> Maybe Int",
        1,
        false,
    ),
    pure_fn("Enum", "succ", "Enum.succ", "Int -> Int", 1, false),
    pure_fn("Enum", "pred", "Enum.pred", "Int -> Int", 1, false),
    pure_fn("Bounded", "minInt64", "Int.minBound64", "Int", 0, false),
    pure_fn("Bounded", "maxInt64", "Int.maxBound64", "Int", 0, false),
    pure_fn("Num", "abs", "Int.abs", "Int -> Int", 1, false),
    pure_fn("Num", "negate", "Int.negate", "Int -> Int", 1, false),
    pure_fn("Num", "signum", "Int.signum", "Int -> Int", 1, false),
    pure_fn("Real", "toRational", "Int.toRat", "Int -> Rat", 1, false),
    pure_fn(
        "Integral",
        "quot",
        "Integral.quot",
        "Int -> Int -> Int",
        2,
        false,
    ),
    pure_fn(
        "Integral",
        "rem",
        "Integral.rem",
        "Int -> Int -> Int",
        2,
        false,
    ),
    pure_fn(
        "Integral",
        "div",
        "Integral.div",
        "Int -> Int -> Int",
        2,
        false,
    ),
    pure_fn(
        "Integral",
        "mod",
        "Integral.mod",
        "Int -> Int -> Int",
        2,
        false,
    ),
    pure_fn(
        "Integral",
        "gcd",
        "Integral.gcd",
        "Int -> Int -> Int",
        2,
        false,
    ),
    pure_fn(
        "Integral",
        "lcm",
        "Integral.lcm",
        "Int -> Int -> Int",
        2,
        false,
    ),
    pure_fn("Fractional", "recip", "Ratio.recip", "Rat -> Rat", 1, false),
    pure_fn("RealFrac", "floor", "Ratio.floor", "Rat -> Int", 1, false),
    pure_fn(
        "RealFrac",
        "ceiling",
        "Ratio.ceiling",
        "Rat -> Int",
        1,
        false,
    ),
    pure_fn(
        "RealFrac",
        "truncate",
        "Ratio.truncate",
        "Rat -> Int",
        1,
        false,
    ),
    pure_fn("RealFrac", "round", "Ratio.round", "Rat -> Int", 1, false),
    // ---- Semigroup / Monoid / Functor / Applicative / Monad / MonadFail / Foldable / Traversable ----
    pure_fn(
        "Semigroup",
        "append",
        "List.append",
        "List a -> List a -> List a",
        2,
        false,
    ),
    pure_fn("Monoid", "mempty", "List.empty", "List a", 0, false),
    pure_fn(
        "Monoid",
        "mconcat",
        "List.concat",
        "List (List a) -> List a",
        1,
        false,
    ),
    pure_fn(
        "Functor",
        "fmap",
        "List.map",
        "(a -> <|e> b) -> List a -> <|e> List b",
        2,
        false,
    ),
    pure_fn(
        "Applicative",
        "pureMaybe",
        "Maybe.pure",
        "a -> Maybe a",
        1,
        false,
    ),
    pure_fn(
        "Monad",
        "bindMaybe",
        "Maybe.bind",
        "Maybe a -> (a -> <|e> Maybe b) -> <|e> Maybe b",
        2,
        false,
    ),
    pure_fn(
        "MonadFail",
        "failMaybe",
        "Maybe.fail",
        "String -> Maybe a",
        1,
        false,
    ),
    pure_fn(
        "Foldable",
        "foldl'",
        "List.foldl'",
        "(b -> a -> <|e> b) -> b -> List a -> <|e> b",
        3,
        false,
    ),
    pure_fn(
        "Traversable",
        "mapMaybe",
        "Maybe.map",
        "(a -> <|e> b) -> Maybe a -> <|e> Maybe b",
        2,
        false,
    ),
    // ---- List ----
    pure_fn(
        "List",
        "map",
        "List.map",
        "(a -> <|e> b) -> List a -> <|e> List b",
        2,
        false,
    ),
    pure_fn(
        "List",
        "foldl'",
        "List.foldl'",
        "(b -> a -> <|e> b) -> b -> List a -> <|e> b",
        3,
        false,
    ),
    pure_fn(
        "List",
        "foldl",
        "List.foldl'",
        "(b -> a -> <|e> b) -> b -> List a -> <|e> b",
        3,
        false,
    ),
    pure_fn(
        "List",
        "foldr",
        "List.foldr",
        "(a -> b -> <|e> b) -> b -> List a -> <|e> b",
        3,
        false,
    ),
    pure_fn(
        "List",
        "select",
        "List.select",
        "(a -> <|e> Bool) -> List a -> <|e> List a",
        2,
        false,
    ),
    pure_fn(
        "List",
        "sort",
        "List.sort",
        "Ord a => List a -> List a",
        1,
        false,
    ),
    pure_fn(
        "List",
        "sortBy",
        "List.sortBy",
        "(a -> a -> Int) -> List a -> List a",
        2,
        false,
    ),
    pure_fn("List", "length", "List.length", "List a -> Int", 1, false),
    pure_fn("List", "null", "List.null", "List a -> Bool", 1, false),
    pure_fn("List", "head", "List.head", "List a -> Maybe a", 1, false),
    pure_fn(
        "List",
        "tail",
        "List.tail",
        "List a -> Maybe (List a)",
        1,
        false,
    ),
    pure_fn("List", "last", "List.last", "List a -> Maybe a", 1, false),
    pure_fn(
        "List",
        "init",
        "List.init",
        "List a -> Maybe (List a)",
        1,
        false,
    ),
    pure_fn(
        "List",
        "reverse",
        "List.reverse",
        "List a -> List a",
        1,
        false,
    ),
    pure_fn(
        "List",
        "concat",
        "List.concat",
        "List (List a) -> List a",
        1,
        false,
    ),
    pure_fn(
        "List",
        "concatMap",
        "List.concatMap",
        "(a -> <|e> List b) -> List a -> <|e> List b",
        2,
        false,
    ),
    pure_fn(
        "List",
        "take",
        "List.take",
        "Int -> List a -> List a",
        2,
        false,
    ),
    pure_fn(
        "List",
        "drop",
        "List.drop",
        "Int -> List a -> List a",
        2,
        false,
    ),
    pure_fn(
        "List",
        "takeWhile",
        "List.takeWhile",
        "(a -> <|e> Bool) -> List a -> <|e> List a",
        2,
        false,
    ),
    pure_fn(
        "List",
        "dropWhile",
        "List.dropWhile",
        "(a -> <|e> Bool) -> List a -> <|e> List a",
        2,
        false,
    ),
    pure_fn(
        "List",
        "elem",
        "List.elem",
        "Eq a => a -> List a -> Bool",
        2,
        false,
    ),
    pure_fn(
        "List",
        "find",
        "List.find",
        "(a -> <|e> Bool) -> List a -> <|e> Maybe a",
        2,
        false,
    ),
    pure_fn(
        "List",
        "zip",
        "List.zip",
        "List a -> List b -> List (a, b)",
        2,
        false,
    ),
    pure_fn(
        "List",
        "zipWith",
        "List.zipWith",
        "(a -> b -> <|e> c) -> List a -> List b -> <|e> List c",
        3,
        false,
    ),
    pure_fn(
        "List",
        "unzip",
        "List.unzip",
        "List (a, b) -> (List a, List b)",
        1,
        false,
    ),
    pure_fn(
        "List",
        "any",
        "List.any",
        "(a -> <|e> Bool) -> List a -> <|e> Bool",
        2,
        false,
    ),
    pure_fn(
        "List",
        "all",
        "List.all",
        "(a -> <|e> Bool) -> List a -> <|e> Bool",
        2,
        false,
    ),
    pure_fn("List", "sum", "List.sum", "List Int -> Int", 1, false),
    pure_fn(
        "List",
        "product",
        "List.product",
        "List Int -> Int",
        1,
        false,
    ),
    pure_fn("List", "and", "List.and", "List Bool -> Bool", 1, false),
    pure_fn("List", "or", "List.or", "List Bool -> Bool", 1, false),
    pure_fn(
        "List",
        "nub",
        "List.nub",
        "Eq a => List a -> List a",
        1,
        false,
    ),
    pure_fn(
        "List",
        "intersperse",
        "List.intersperse",
        "a -> List a -> List a",
        2,
        false,
    ),
    pure_fn(
        "List",
        "intercalate",
        "List.intercalate",
        "List a -> List (List a) -> List a",
        2,
        false,
    ),
    pure_fn(
        "List",
        "replicate",
        "List.replicate",
        "Int -> a -> List a",
        2,
        false,
    ),
    pure_fn(
        "List",
        "append",
        "List.append",
        "List a -> List a -> List a",
        2,
        false,
    ),
    // ---- NonEmpty ----
    pure_fn(
        "NonEmpty",
        "fromList",
        "NonEmpty.fromList",
        "List a -> Maybe (NonEmpty a)",
        1,
        false,
    ),
    pure_fn(
        "NonEmpty",
        "toList",
        "NonEmpty.toList",
        "NonEmpty a -> List a",
        1,
        false,
    ),
    pure_fn(
        "NonEmpty",
        "head",
        "NonEmpty.head",
        "NonEmpty a -> a",
        1,
        false,
    ),
    pure_fn(
        "NonEmpty",
        "tail",
        "NonEmpty.tail",
        "NonEmpty a -> List a",
        1,
        false,
    ),
    // ---- Maybe ----
    pure_fn(
        "Maybe",
        "maybe",
        "Maybe.maybe",
        "b -> (a -> b) -> Maybe a -> b",
        3,
        false,
    ),
    pure_fn(
        "Maybe",
        "fromMaybe",
        "Maybe.fromMaybe",
        "a -> Maybe a -> a",
        2,
        false,
    ),
    pure_fn(
        "Maybe",
        "isJust",
        "Maybe.isJust",
        "Maybe a -> Bool",
        1,
        false,
    ),
    pure_fn(
        "Maybe",
        "isNothing",
        "Maybe.isNothing",
        "Maybe a -> Bool",
        1,
        false,
    ),
    pure_fn(
        "Maybe",
        "map",
        "Maybe.map",
        "(a -> <|e> b) -> Maybe a -> <|e> Maybe b",
        2,
        false,
    ),
    pure_fn(
        "Maybe",
        "catMaybes",
        "Maybe.catMaybes",
        "List (Maybe a) -> List a",
        1,
        false,
    ),
    pure_fn(
        "Maybe",
        "listToMaybe",
        "List.head",
        "List a -> Maybe a",
        1,
        false,
    ),
    pure_fn(
        "Maybe",
        "maybeToList",
        "Maybe.maybeToList",
        "Maybe a -> List a",
        1,
        false,
    ),
    // ---- Either ----
    pure_fn(
        "Either",
        "either",
        "Either.either",
        "(a -> c) -> (b -> c) -> Either a b -> c",
        3,
        false,
    ),
    pure_fn(
        "Either",
        "isLeft",
        "Either.isLeft",
        "Either a b -> Bool",
        1,
        false,
    ),
    pure_fn(
        "Either",
        "isRight",
        "Either.isRight",
        "Either a b -> Bool",
        1,
        false,
    ),
    pure_fn(
        "Either",
        "fromLeft",
        "Either.fromLeft",
        "a -> Either a b -> a",
        2,
        false,
    ),
    pure_fn(
        "Either",
        "fromRight",
        "Either.fromRight",
        "b -> Either a b -> b",
        2,
        false,
    ),
    pure_fn(
        "Either",
        "lefts",
        "Either.lefts",
        "List (Either a b) -> List a",
        1,
        false,
    ),
    pure_fn(
        "Either",
        "rights",
        "Either.rights",
        "List (Either a b) -> List b",
        1,
        false,
    ),
    // ---- Function ----
    pure_fn("Function", "id", "Function.id", "a -> a", 1, false),
    pure_fn(
        "Function",
        "const",
        "Function.const",
        "a -> b -> a",
        2,
        false,
    ),
    pure_fn(
        "Function",
        "flip",
        "Function.flip",
        "(a -> b -> c) -> b -> a -> c",
        3,
        false,
    ),
    pure_fn(
        "Function",
        "compose",
        "Function.compose",
        "(b -> c) -> (a -> b) -> a -> c",
        3,
        false,
    ),
    pure_fn(
        "Function",
        "on",
        "Function.on",
        "(b -> b -> c) -> (a -> b) -> a -> a -> c",
        4,
        false,
    ),
    pure_fn(
        "Function",
        "apply",
        "Function.apply",
        "(a -> <|e> b) -> a -> <|e> b",
        2,
        false,
    ),
    // ---- Tuple ----
    pure_fn("Tuple", "fst", "Tuple.fst", "(a, b) -> a", 1, false),
    pure_fn("Tuple", "snd", "Tuple.snd", "(a, b) -> b", 1, false),
    pure_fn("Tuple", "swap", "Tuple.swap", "(a, b) -> (b, a)", 1, false),
    pure_fn(
        "Tuple",
        "curry",
        "Tuple.curry",
        "((a, b) -> c) -> a -> b -> c",
        3,
        false,
    ),
    pure_fn(
        "Tuple",
        "uncurry",
        "Tuple.uncurry",
        "(a -> b -> c) -> (a, b) -> c",
        2,
        false,
    ),
    // ---- Char ----
    pure_fn("Char", "ord", "Char.ord", "Char -> Int", 1, false),
    pure_fn("Char", "chr", "Char.chr", "Int -> Maybe Char", 1, false),
    pure_fn("Char", "isAlpha", "Char.isAlpha", "Char -> Bool", 1, false),
    pure_fn("Char", "isDigit", "Char.isDigit", "Char -> Bool", 1, false),
    pure_fn(
        "Char",
        "isAlphaNum",
        "Char.isAlphaNum",
        "Char -> Bool",
        1,
        false,
    ),
    pure_fn("Char", "isSpace", "Char.isSpace", "Char -> Bool", 1, false),
    pure_fn("Char", "isUpper", "Char.isUpper", "Char -> Bool", 1, false),
    pure_fn("Char", "isLower", "Char.isLower", "Char -> Bool", 1, false),
    pure_fn("Char", "toUpper", "Char.toUpper", "Char -> Char", 1, false),
    pure_fn("Char", "toLower", "Char.toLower", "Char -> Char", 1, false),
    // ---- String ----
    pure_fn(
        "String",
        "length",
        "String.length",
        "String -> Int",
        1,
        false,
    ),
    pure_fn("String", "null", "String.null", "String -> Bool", 1, false),
    pure_fn(
        "String",
        "concat",
        "String.concat",
        "List String -> String",
        1,
        false,
    ),
    pure_fn(
        "String",
        "intercalate",
        "String.intercalate",
        "String -> List String -> String",
        2,
        false,
    ),
    pure_fn(
        "String",
        "split",
        "String.split",
        "String -> String -> List String",
        2,
        false,
    ),
    pure_fn(
        "String",
        "lines",
        "String.lines",
        "String -> List String",
        1,
        false,
    ),
    pure_fn(
        "String",
        "unlines",
        "String.unlines",
        "List String -> String",
        1,
        false,
    ),
    pure_fn(
        "String",
        "words",
        "String.words",
        "String -> List String",
        1,
        false,
    ),
    pure_fn(
        "String",
        "unwords",
        "String.unwords",
        "List String -> String",
        1,
        false,
    ),
    pure_fn(
        "String",
        "trim",
        "String.trim",
        "String -> String",
        1,
        false,
    ),
    pure_fn(
        "String",
        "toUpper",
        "String.toUpper",
        "String -> String",
        1,
        false,
    ),
    pure_fn(
        "String",
        "toLower",
        "String.toLower",
        "String -> String",
        1,
        false,
    ),
    pure_fn(
        "String",
        "startsWith",
        "String.startsWith",
        "String -> String -> Bool",
        2,
        false,
    ),
    pure_fn(
        "String",
        "endsWith",
        "String.endsWith",
        "String -> String -> Bool",
        2,
        false,
    ),
    pure_fn(
        "String",
        "contains",
        "String.contains",
        "String -> String -> Bool",
        2,
        false,
    ),
    pure_fn(
        "String",
        "replace",
        "String.replace",
        "String -> String -> String -> String",
        3,
        false,
    ),
    pure_fn(
        "String",
        "chars",
        "String.chars",
        "String -> List Char",
        1,
        false,
    ),
    pure_fn(
        "String",
        "fromChars",
        "String.fromChars",
        "List Char -> String",
        1,
        false,
    ),
    pure_fn(
        "String",
        "take",
        "String.take",
        "Int -> String -> String",
        2,
        false,
    ),
    pure_fn(
        "String",
        "drop",
        "String.drop",
        "Int -> String -> String",
        2,
        false,
    ),
    pure_fn(
        "String",
        "reverse",
        "String.reverse",
        "String -> String",
        1,
        false,
    ),
    pure_fn(
        "String",
        "append",
        "String.append",
        "String -> String -> String",
        2,
        false,
    ),
    // ---- Symbol ----
    pure_fn(
        "Symbol",
        "name",
        "Symbol.name",
        "Symbol -> String",
        1,
        false,
    ),
    pure_fn(
        "Symbol",
        "fromString",
        "Symbol.fromString",
        "String -> Symbol",
        1,
        false,
    ),
    // ---- Bytes ----
    pure_fn("Bytes", "empty", "Bytes.empty", "Bytes", 0, false),
    pure_fn(
        "Bytes",
        "singleton",
        "Bytes.singleton",
        "Nat -> Bytes",
        1,
        false,
    ),
    pure_fn(
        "Bytes",
        "fromList",
        "Bytes.fromList",
        "List Nat -> Bytes",
        1,
        false,
    ),
    pure_fn(
        "Bytes",
        "toList",
        "Bytes.toList",
        "Bytes -> List Nat",
        1,
        false,
    ),
    pure_fn(
        "Bytes",
        "fromString",
        "Bytes.fromString",
        "String -> Bytes",
        1,
        false,
    ),
    pure_fn(
        "Bytes",
        "toString",
        "Bytes.toString",
        "Bytes -> Maybe String",
        1,
        false,
    ),
    pure_fn("Bytes", "length", "Bytes.length", "Bytes -> Int", 1, false),
    pure_fn("Bytes", "null", "Bytes.null", "Bytes -> Bool", 1, false),
    pure_fn(
        "Bytes",
        "concat",
        "Bytes.concat",
        "Bytes -> Bytes -> Bytes",
        2,
        false,
    ),
    pure_fn(
        "Bytes",
        "concatList",
        "Bytes.concatList",
        "List Bytes -> Bytes",
        1,
        false,
    ),
    pure_fn(
        "Bytes",
        "slice",
        "Bytes.slice",
        "Int -> Int -> Bytes -> Bytes",
        3,
        false,
    ),
    pure_fn(
        "Bytes",
        "index",
        "Bytes.index",
        "Bytes -> Int -> Maybe Nat",
        2,
        false,
    ),
    pure_fn(
        "Bytes",
        "sha256",
        "Bytes.sha256",
        "Bytes -> Bytes",
        1,
        false,
    ),
    // ---- Map ----
    pure_fn("Map", "empty", "Map.empty", "Map k v", 0, false),
    pure_fn(
        "Map",
        "singleton",
        "Map.singleton",
        "k -> v -> Map k v",
        2,
        false,
    ),
    pure_fn(
        "Map",
        "insert",
        "Map.insert",
        "Ord k => k -> v -> Map k v -> Map k v",
        3,
        false,
    ),
    pure_fn(
        "Map",
        "lookup",
        "Map.lookup",
        "Ord k => k -> Map k v -> Maybe v",
        2,
        false,
    ),
    pure_fn(
        "Map",
        "delete",
        "Map.delete",
        "Ord k => k -> Map k v -> Map k v",
        2,
        false,
    ),
    pure_fn(
        "Map",
        "member",
        "Map.member",
        "Ord k => k -> Map k v -> Bool",
        2,
        false,
    ),
    pure_fn("Map", "size", "Map.size", "Map k v -> Int", 1, false),
    pure_fn("Map", "null", "Map.null", "Map k v -> Bool", 1, false),
    pure_fn(
        "Map",
        "fromList",
        "Map.fromList",
        "Ord k => List (k, v) -> Map k v",
        1,
        false,
    ),
    pure_fn(
        "Map",
        "toList",
        "Map.toList",
        "Map k v -> List (k, v)",
        1,
        false,
    ),
    pure_fn("Map", "keys", "Map.keys", "Map k v -> List k", 1, false),
    pure_fn("Map", "elems", "Map.elems", "Map k v -> List v", 1, false),
    pure_fn(
        "Map",
        "map",
        "Map.map",
        "(v -> <|e> w) -> Map k v -> <|e> Map k w",
        2,
        false,
    ),
    pure_fn(
        "Map",
        "union",
        "Map.union",
        "Ord k => Map k v -> Map k v -> Map k v",
        2,
        false,
    ),
    // ---- Set ----
    pure_fn("Set", "empty", "Set.empty", "Set a", 0, false),
    pure_fn("Set", "singleton", "Set.singleton", "a -> Set a", 1, false),
    pure_fn(
        "Set",
        "insert",
        "Set.insert",
        "Ord a => a -> Set a -> Set a",
        2,
        false,
    ),
    pure_fn(
        "Set",
        "delete",
        "Set.delete",
        "Ord a => a -> Set a -> Set a",
        2,
        false,
    ),
    pure_fn(
        "Set",
        "member",
        "Set.member",
        "Ord a => a -> Set a -> Bool",
        2,
        false,
    ),
    pure_fn("Set", "size", "Set.size", "Set a -> Int", 1, false),
    pure_fn("Set", "null", "Set.null", "Set a -> Bool", 1, false),
    pure_fn(
        "Set",
        "fromList",
        "Set.fromList",
        "Ord a => List a -> Set a",
        1,
        false,
    ),
    pure_fn("Set", "toList", "Set.toList", "Set a -> List a", 1, false),
    pure_fn(
        "Set",
        "union",
        "Set.union",
        "Ord a => Set a -> Set a -> Set a",
        2,
        false,
    ),
    pure_fn(
        "Set",
        "intersection",
        "Set.intersection",
        "Ord a => Set a -> Set a -> Set a",
        2,
        false,
    ),
    pure_fn(
        "Set",
        "difference",
        "Set.difference",
        "Ord a => Set a -> Set a -> Set a",
        2,
        false,
    ),
    pure_fn(
        "Set",
        "isSubsetOf",
        "Set.isSubsetOf",
        "Ord a => Set a -> Set a -> Bool",
        2,
        false,
    ),
    // ---- Int / Word / Bits / Ratio ----
    pure_fn("Int", "abs", "Int.abs", "Int -> Int", 1, false),
    pure_fn("Int", "negate", "Int.negate", "Int -> Int", 1, false),
    pure_fn("Int", "signum", "Int.signum", "Int -> Int", 1, false),
    pure_fn("Int", "minBound64", "Int.minBound64", "Int", 0, false),
    pure_fn("Int", "maxBound64", "Int.maxBound64", "Int", 0, false),
    pure_fn("Int", "toRat", "Int.toRat", "Int -> Rat", 1, false),
    pure_fn("Word", "fromNat", "Word.fromNat", "Nat -> Nat", 1, false),
    pure_fn("Word", "toWord8", "Word.toWord8", "Int -> Nat", 1, false),
    pure_fn("Word", "toWord64", "Word.toWord64", "Int -> Nat", 1, false),
    pure_fn("Word", "add64", "Word.add64", "Int -> Int -> Int", 2, false),
    pure_fn("Word", "sub64", "Word.sub64", "Int -> Int -> Int", 2, false),
    pure_fn("Word", "mul64", "Word.mul64", "Int -> Int -> Int", 2, false),
    pure_fn(
        "Bits",
        "bitAnd",
        "Bits.bitAnd",
        "Int -> Int -> Int",
        2,
        false,
    ),
    pure_fn("Bits", "bitOr", "Bits.bitOr", "Int -> Int -> Int", 2, false),
    pure_fn(
        "Bits",
        "bitXor",
        "Bits.bitXor",
        "Int -> Int -> Int",
        2,
        false,
    ),
    pure_fn("Bits", "bitNot", "Bits.bitNot", "Int -> Int", 1, false),
    pure_fn(
        "Bits",
        "shiftL",
        "Bits.shiftL",
        "Int -> Int -> Int",
        2,
        false,
    ),
    pure_fn(
        "Bits",
        "shiftR",
        "Bits.shiftR",
        "Int -> Int -> Int",
        2,
        false,
    ),
    pure_fn("Bits", "popCount", "Bits.popCount", "Int -> Int", 1, false),
    pure_fn(
        "Bits",
        "testBit",
        "Bits.testBit",
        "Int -> Int -> Bool",
        2,
        false,
    ),
    pure_fn(
        "Ratio",
        "make",
        "Ratio.make",
        "Int -> Int -> Maybe Rat",
        2,
        false,
    ),
    pure_fn(
        "Ratio",
        "numerator",
        "Ratio.numerator",
        "Rat -> Int",
        1,
        false,
    ),
    pure_fn(
        "Ratio",
        "denominator",
        "Ratio.denominator",
        "Rat -> Int",
        1,
        false,
    ),
    pure_fn("Ratio", "recip", "Ratio.recip", "Rat -> Rat", 1, false),
    pure_fn("Ratio", "floor", "Ratio.floor", "Rat -> Int", 1, false),
    pure_fn("Ratio", "ceiling", "Ratio.ceiling", "Rat -> Int", 1, false),
    pure_fn(
        "Ratio",
        "truncate",
        "Ratio.truncate",
        "Rat -> Int",
        1,
        false,
    ),
    pure_fn("Ratio", "round", "Ratio.round", "Rat -> Int", 1, false),
    // ---- Effectful Host Modules ----
    eff_fn(
        "File",
        "read",
        "File.read",
        "String -> <File> String",
        "<File>",
        1,
    ),
    eff_fn(
        "File",
        "write",
        "File.write",
        "String -> String -> <File> Unit",
        "<File>",
        2,
    ),
    eff_fn(
        "File",
        "exists",
        "File.exists",
        "String -> <File> Bool",
        "<File>",
        1,
    ),
    eff_fn(
        "File",
        "remove",
        "File.remove",
        "String -> <File> Unit",
        "<File>",
        1,
    ),
    eff_fn(
        "File",
        "readBytes",
        "File.readBytes",
        "String -> <File> Bytes",
        "<File>",
        1,
    ),
    eff_fn(
        "File",
        "writeBytes",
        "File.writeBytes",
        "String -> Bytes -> <File> Unit",
        "<File>",
        2,
    ),
    eff_fn(
        "Dir",
        "listDir",
        "Dir.listDir",
        "String -> <Dir> List String",
        "<Dir>",
        1,
    ),
    eff_fn(
        "Dir",
        "createDir",
        "Dir.createDir",
        "String -> <Dir> Unit",
        "<Dir>",
        1,
    ),
    eff_fn(
        "Dir",
        "currentDir",
        "Dir.currentDir",
        "Unit -> <Dir> String",
        "<Dir>",
        1,
    ),
    eff_fn(
        "Dir",
        "removeDir",
        "Dir.removeDir",
        "String -> <Dir> Unit",
        "<Dir>",
        1,
    ),
    eff_fn(
        "Path",
        "canonicalize",
        "Path.canonicalize",
        "String -> <Path> String",
        "<Path>",
        1,
    ),
    eff_fn(
        "Path",
        "pathExists",
        "Path.pathExists",
        "String -> <Path> Bool",
        "<Path>",
        1,
    ),
    eff_fn(
        "Env",
        "lookupEnv",
        "Env.lookupEnv",
        "String -> <Env> Maybe String",
        "<Env>",
        1,
    ),
    eff_fn(
        "Env",
        "setEnv",
        "Env.setEnv",
        "String -> String -> <Env> Unit",
        "<Env>",
        2,
    ),
    eff_fn(
        "Env",
        "getArgs",
        "Env.getArgs",
        "Unit -> <Env> List String",
        "<Env>",
        1,
    ),
    eff_fn(
        "Time",
        "unixSecs",
        "Time.unixSecs",
        "Unit -> <Time> Int",
        "<Time>",
        1,
    ),
    eff_fn(
        "Time",
        "monotonicNanos",
        "Time.monotonicNanos",
        "Unit -> <Time> Int",
        "<Time>",
        1,
    ),
    eff_fn(
        "Time",
        "sleepMs",
        "Time.sleepMs",
        "Int -> <Time> Unit",
        "<Time>",
        1,
    ),
    eff_fn(
        "Clock",
        "now",
        "Clock.now",
        "Unit -> <Clock> Int",
        "<Clock>",
        1,
    ),
    eff_fn(
        "Net",
        "fetch",
        "Net.fetch",
        "String -> <Net> String",
        "<Net>",
        1,
    ),
    eff_fn(
        "Net",
        "resolve",
        "Net.resolve",
        "String -> <Net> List String",
        "<Net>",
        1,
    ),
    eff_fn(
        "Net",
        "tlsGet",
        "Net.tlsGet",
        "String -> <Net> String",
        "<Net>",
        1,
    ),
    eff_fn(
        "Process",
        "run",
        "Process.run",
        "String -> List String -> <Process> Int",
        "<Process>",
        2,
    ),
    eff_fn(
        "Exit",
        "exitWith",
        "Exit.exitWith",
        "Int -> <Exit> Unit",
        "<Exit>",
        1,
    ),
    eff_fn(
        "Timeout",
        "afterMs",
        "Timeout.afterMs",
        "Int -> <Timeout> Unit",
        "<Timeout>",
        1,
    ),
    eff_fn(
        "Console",
        "print",
        "Console.print",
        "String -> <Console> Unit",
        "<Console>",
        1,
    ),
    eff_fn(
        "Console",
        "readLine",
        "Console.readLine",
        "Unit -> <Console> String",
        "<Console>",
        1,
    ),
];

/// Returns all exported function signatures across all standard library modules.
#[must_use]
pub fn all_exported_signatures() -> Vec<StdExportSig> {
    STD_EXPORTS.to_vec()
}

/// Returns all exported function signatures belonging to `module`.
#[must_use]
pub fn module_exports(module: &str) -> Vec<StdExportSig> {
    let norm = normalize_module_name(module);
    STD_EXPORTS
        .iter()
        .copied()
        .filter(|e| e.module == norm)
        .collect()
}

/// Returns all `Prelude` exports safe to bring into unqualified top-level scope.
#[must_use]
pub fn prelude_exports() -> Vec<StdExportSig> {
    STD_EXPORTS
        .iter()
        .copied()
        .filter(|e| e.prelude_unqualified)
        .collect()
}

/// Looks up a qualified standard library function by `module` and `name`.
#[must_use]
pub fn lookup_qualified(module: &str, name: &str) -> Option<StdExportSig> {
    let norm = normalize_module_name(module);
    STD_EXPORTS
        .iter()
        .copied()
        .find(|e| e.module == norm && e.name == name)
}

/// Resolves `Expr::Qualified(segs)` such as `["List", "foldl'"]` or `["Data", "List", "map"]`.
#[must_use]
pub fn lookup_qualified_segs(segs: &[String]) -> Option<StdExportSig> {
    if segs.len() < 2 {
        return None;
    }
    let fn_name = segs.last()?.as_str();
    let mod_parts = if segs.first().is_some_and(|s| s == "std") {
        &segs[1..segs.len() - 1]
    } else {
        &segs[..segs.len() - 1]
    };
    if mod_parts.is_empty() {
        return None;
    }
    let mod_joined = mod_parts.join(".");
    lookup_qualified(&mod_joined, fn_name)
}
