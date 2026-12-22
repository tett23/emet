//! Emet ADR 0145: `emet test` resolves the imports of project modules.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::json::{JsonValue, parse_json};
use emet::module::resolve_project_from_dir;
use emet::testing::{EmetTestRunOutcome, TestConfig, TestOutputFormat, run_emet_tests};

struct Workspace(PathBuf);

impl Workspace {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("emet-adr0145-{}-{id}-{label}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn write(&self, path: &str, source: &str) -> &Self {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, source).unwrap();
        self
    }

    /// A project named `p` with the given files.
    fn project(label: &str, files: &[(&str, &str)]) -> Self {
        let ws = Self::new(label);
        ws.write("emet.toml", MANIFEST);
        for (path, source) in files {
            ws.write(path, source);
        }
        ws
    }

    fn run(&self, paths: &[&str]) -> Run {
        self.run_with(paths, json_config())
    }

    fn run_with(&self, paths: &[&str], config: TestConfig) -> Run {
        let paths: Vec<PathBuf> = paths.iter().map(|p| self.0.join(p)).collect();
        Run::new(run_emet_tests(&paths, &config))
    }

    fn check_errors(&self) -> Vec<String> {
        emet::check::check_project_dir(&self.0)
            .resolve()
            .iter()
            .map(|d| format!("{}: {}: {:?}", d.code(), d.message(), d.span()))
            .collect()
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const MANIFEST: &str = "[package]\nname = \"p\"\nversion = \"0.1.0\"\n";

fn json_config() -> TestConfig {
    TestConfig {
        jobs: 1,
        seed: 7,
        no_history: true,
        format: TestOutputFormat::Json,
        ..TestConfig::default()
    }
}

struct Run(EmetTestRunOutcome);

impl Run {
    fn new(outcome: EmetTestRunOutcome) -> Self {
        Self(outcome)
    }

    /// The id, outcome, and message of each test, in report order.
    fn results(&self) -> Vec<(String, String, String)> {
        let Some(report) = &self.0.report else {
            panic!("the tests did not run: {}", self.0.stderr);
        };
        report
            .results
            .iter()
            .map(|r| {
                (
                    r.test_id.clone(),
                    r.outcome.as_str().to_owned(),
                    r.message.clone().unwrap_or_default(),
                )
            })
            .collect()
    }

    fn ids(&self) -> Vec<String> {
        self.results().into_iter().map(|(id, _, _)| id).collect()
    }

    #[track_caller]
    fn passes(&self, count: usize) {
        let results = self.results();
        assert_eq!(results.len(), count, "{results:?}");
        assert!(
            results.iter().all(|(_, outcome, _)| outcome == "pass"),
            "{results:?}"
        );
        assert_eq!(self.0.exit_code, 0);
    }

    /// The run stopped before the tests with a diagnostic of each of `codes`.
    #[track_caller]
    fn stops_with(&self, codes: &[&str]) {
        assert_eq!(self.0.exit_code, 1, "{}{}", self.0.stdout, self.0.stderr);
        assert!(self.0.report.is_none(), "{}", self.0.stdout);
        assert_eq!(self.0.stdout, "");
        for code in codes {
            assert!(self.0.stderr.contains(code), "{code}: {}", self.0.stderr);
        }
    }
}

const UTIL: &str = "pub inc :: Nat -> Nat\ninc n = n + 1\n\nhidden :: Nat\nhidden = 9\n";

#[test]
fn adr0145_i1_project_imports_resolve_as_in_check() {
    for (label, main) in [
        (
            "named",
            "import package::util::{inc}\n\n-- >>> inc 2\n-- 3\nuse :: Nat\nuse = inc 1\n",
        ),
        (
            "relative",
            "import \"./util.emet\"\n\n-- >>> inc 2\n-- 3\nuse :: Nat\nuse = inc 1\n",
        ),
        (
            "qualified",
            "import package::util\n\n-- >>> util::inc 2\n-- 3\nuse :: Nat\nuse = util::inc 1\n",
        ),
        (
            "field-qualified",
            "import package::util\n\n-- >>> util.inc 2\n-- 3\nuse :: Nat\nuse = util.inc 1\n",
        ),
        (
            "module-unqualified",
            "import package::util\n\n-- >>> inc 2\n-- 3\nuse :: Nat\nuse = inc 1\n",
        ),
    ] {
        let ws = Workspace::project(label, &[("src/main.emet", main), ("src/util.emet", UTIL)]);
        assert_eq!(ws.check_errors(), Vec::<String>::new(), "{label}");
        ws.run(&["src/main.emet"]).passes(1);
    }

    let two_steps = Workspace::project(
        "two-steps",
        &[
            (
                "src/main.emet",
                "import package::a::{four}\n\n-- >>> four + 1\n-- 5\nuse :: Nat\nuse = four\n",
            ),
            (
                "src/a.emet",
                "import package::b\n\npub four :: Nat\nfour = b::two + two\n",
            ),
            ("src/b.emet", "pub two :: Nat\ntwo = 2\n"),
        ],
    );
    two_steps.run(&["src/main.emet"]).passes(1);

    let dep = Workspace::new("dependency");
    dep.write(
        "app/emet.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nlib = { path = \"../lib\" }\nunused = { path = \"../missing\" }\n",
    )
    .write(
        "app/src/main.emet",
        "import lib::num::{inc}\n\n-- >>> inc 2\n-- 3\nuse :: Nat\nuse = inc 1\n",
    )
    .write(
        "lib/emet.toml",
        "[package]\nname = \"lib\"\nversion = \"0.1.0\"\n",
    )
    .write("lib/src/lib.emet", "pub one :: Nat\none = 1\n")
    .write("lib/src/num.emet", UTIL);
    dep.run(&["app/src/main.emet"]).passes(1);

    // The Haskell sources of a dependency may import the entry of the package.
    let callback = Workspace::new("haskell-callback");
    callback
        .write("emet.toml", HASKELL_MANIFEST)
        .write(
            "src/main.emet",
            "import std::Haskell\nimport package::util\n\npub evenEm :: hs::Prelude::Int -> hs::Prelude::Bool\nevenEm n = Haskell.fromBool (Haskell.toInt n == 0 ? True : util::odd2 (Haskell.toInt n - 1))\n\npub main :: Int\nmain = 0\n",
        )
        .write(
            "src/util.emet",
            "import std::Haskell\nimport h::{oddHs}\n\npub odd2 :: Int -> Bool\nodd2 n = Haskell.toBool (oddHs (Haskell.fromInt n))\n\n-- >>> plain 1\n-- 2\nplain :: Int -> Int\nplain n = n + 1\n",
        )
        .write(
            "hs/Parity.hs",
            "module Parity (oddHs) where\nimport Main (evenEm)\n\noddHs :: Int -> Bool\noddHs n = if n == 0 then False else evenEm (n - 1)\n",
        );
    assert_eq!(callback.check_errors(), Vec::<String>::new());
    callback.run(&["src/util.emet"]).passes(1);
}

/// Definitions that exercise what an imported module can hold: private helpers, a
/// private type, a class with instances, deriving, an effect, and closures.
const SHARED: &str = r#"
pub data Color = Red | Green | Blue deriving (Eq, Ord)

pub data Box a = Box a deriving (Functor)

data Step = Skip | Take Nat

pub class Describe a where {
  describeIt :: a -> String
}

instance Describe Color where {
  describeIt c = case c of {
    Red -> "red"
    _ -> "other"
  }
}

instance Show Color where {
  show c = describeIt c
}

step :: Nat -> Step
step n = n == 0 ? Skip : Take n

helper :: Nat -> Nat
helper n = case step n of {
  Skip -> 100
  Take k -> k + 10
}

pub total :: Nat -> Nat
total n = helper n

pub label :: Color -> String
label c = describeIt c ++ "!" ++ show c

pub flipped :: List Nat -> List Nat
flipped xs = reverse xs

pub adder :: Nat -> (Nat -> Nat)
adder n = \m -> helper n + m

pub unbox :: Box Nat -> Nat
unbox b = case fmap (\x -> helper x) b of {
  Box n -> n
}

pub checkTotal :: Unit -> <Fail> Unit
checkTotal () = assertEqual "total" 13 (total 3)

pub bigger :: Nat -> Bool
bigger n = total (n + 1) == n + 11
"#;

/// The definitions of the root file. `helper` is also a private name of `SHARED`, so the
/// split program has two different functions of that name.
const ROOT: &str = r#"
-- >>> total 3
-- 13
-- >>> label Red
-- "red!red"
-- >>> label Blue
-- "other!other"
-- >>> show Green
-- "other"
-- >>> Red < Blue
-- True
-- >>> flipped [1, 2, 3]
-- [3, 2, 1]
-- >>> adder 1 5
-- 16
-- >>> unbox (Box 4)
-- 14
-- >>> total 3 + 1
-- 14
tests :: TestTree
tests = describe "shared" [
  it "imported body" checkTotal,
  it "local body" (\u -> assertEqual "local" 16 (adder 1 5)),
  it "failing" (\u -> assertEqual "failing" 1 (total 3)),
  prop "property" (element [0, 1, 7, 20]) (\n -> assertEqual "prop" True (bigger n)),
  prop "mapped" (mapGen (adder 1) (element [0, 1, 3])) (\n -> assertEqual "mapped" True (n >= 11))
]
"#;

const TEST_IMPORTS: &str =
    "import std::Test::Spec\nimport std::Test::Assert\nimport std::Test::Prop\n";

#[test]
fn adr0145_i2_imported_definitions_behave_as_local() {
    let std_shared = "import std::List::{reverse}\nimport std::Test::Assert\n";
    let one = Workspace::project(
        "one-file",
        &[(
            "src/main.emet",
            &format!("import std::List::{{reverse}}\n{TEST_IMPORTS}{SHARED}{ROOT}"),
        )],
    );
    let split = Workspace::project(
        "split",
        &[
            (
                "src/main.emet",
                &format!(
                    "import package::shared\n{TEST_IMPORTS}\nhelper :: Nat -> Nat\nhelper n = 0\n{ROOT}"
                ),
            ),
            ("src/shared.emet", &format!("{std_shared}{SHARED}")),
        ],
    );
    let summary = |run: &Run| -> Vec<(String, String)> {
        run.results()
            .into_iter()
            .map(|(id, outcome, message)| {
                let id = id.split("line_").next().unwrap().to_owned();
                (format!("{id}={outcome}"), message)
            })
            .collect()
    };
    let expected_one = summary(&one.run(&["src/main.emet"]));
    let actual = summary(&split.run(&["src/main.emet"]));
    assert_eq!(actual, expected_one);
    let outcomes: Vec<&str> = actual.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(
        &outcomes[..5],
        [
            "main/shared/imported body=pass",
            "main/shared/local body=pass",
            "main/shared/failing=fail",
            "main/shared/property=pass",
            "main/shared/mapped=pass",
        ]
    );
    assert_eq!(outcomes[5..], ["main/doctest/=pass"; 9]);

    // Two modules own a private function of the same name.
    let same_name = Workspace::project(
        "same-name",
        &[
            (
                "src/main.emet",
                "import package::a::{fromA}\nimport package::b::{fromB}\n\n-- >>> (own, fromA, fromB)\n-- (1, 2, 3)\nown :: Nat\nown = secret\n\nsecret :: Nat\nsecret = 1\n",
            ),
            (
                "src/a.emet",
                "pub fromA :: Nat\nfromA = secret\n\nsecret :: Nat\nsecret = 2\n",
            ),
            (
                "src/b.emet",
                "pub fromB :: Nat\nfromB = secret\n\nsecret :: Nat\nsecret = 3\n",
            ),
        ],
    );
    same_name.run(&["src/main.emet"]).passes(1);

    // Two modules own a type and a class method of the same names, but not the same ones.
    let module = |ctors: &str, function: &str, name: &str| {
        format!(
            "data Pair = {ctors} deriving (Eq, Ord)\n\nclass Named a where {{\n  nameOf :: a -> String\n}}\n\ninstance Named Pair where {{\n  nameOf p = \"{name}\"\n}}\n\npub {function} :: Unit -> (Bool, String)\n{function} () = (First < Second, nameOf First)\n"
        )
    };
    let same_types = Workspace::project(
        "same-types",
        &[
            (
                "src/main.emet",
                "import package::a\nimport package::b\n\n-- >>> (inA (), b::inB (), a::same 1 1)\n-- ((True, \"a\"), (False, \"b\"), True)\nuse :: Nat\nuse = 1\n",
            ),
            (
                "src/a.emet",
                &format!(
                    "{}\npub same :: Eq a => a -> a -> Bool\nsame x y = x == y\n",
                    module("First | Second", "inA", "a")
                ),
            ),
            ("src/b.emet", &module("Second | First", "inB", "b")),
        ],
    );
    same_types.run(&["src/main.emet"]).passes(1);

    // Files outside the source directory, an entry at the package root, and no entry.
    let outside = "import package::util::{inc}\n\n-- >>> inc 2\n-- 3\nuse :: Nat\nuse = inc 1\n";
    let tests_dir = Workspace::project(
        "tests-dir",
        &[
            ("src/main.emet", "pub main :: Nat\nmain = 0\n"),
            ("src/util.emet", UTIL),
            ("tests/Foo.emet", outside),
        ],
    );
    tests_dir.run(&["tests/Foo.emet"]).passes(1);
    let root_entry = Workspace::project(
        "root-entry",
        &[
            ("main.emet", "pub main :: Nat\nmain = 0\n"),
            ("util.emet", UTIL),
            ("tests/Foo.emet", outside),
        ],
    );
    root_entry.write(
        "emet.toml",
        "[package]\nname = \"p\"\nversion = \"0.1.0\"\nentry = \"main.emet\"\n",
    );
    root_entry.run(&["tests/Foo.emet"]).passes(1);
    let no_entry = Workspace::project(
        "no-entry",
        &[("src/a.emet", outside), ("src/util.emet", UTIL)],
    );
    no_entry.run(&["src/a.emet"]).passes(1);
    no_entry.write("src/c.emet", "import package\n\nuse :: Nat\nuse = 1\n");
    no_entry.run(&["src/c.emet"]).stops_with(&["E03006"]);

    // Names that a top-level expression of the file cannot use.
    let private = Workspace::project(
        "private",
        &[
            (
                "src/main.emet",
                "import package::util::{inc}\n\n-- >>> hidden\n-- 9\n-- >>> util::hidden\n-- 9\n-- >>> deep\n-- 4\n-- >>> Deep\n-- Deep\nuse :: Nat\nuse = inc 1\n",
            ),
            (
                "src/util.emet",
                "import package::deep::{deep}\n\npub inc :: Nat -> Nat\ninc n = n + deep\n\nhidden :: Nat\nhidden = 9\n",
            ),
            (
                "src/deep.emet",
                "pub data Deep = Deep\n\npub deep :: Nat\ndeep = 4\n",
            ),
        ],
    );
    let results = private.run(&["src/main.emet"]).results();
    assert_eq!(results.len(), 4);
    for (id, outcome, message) in &results {
        assert_eq!(outcome, "fail", "{id}");
        assert!(message.contains("E02102"), "{id}: {message}");
    }
}

#[test]
fn adr0145_i3_unreachable_broken_module_is_ignored() {
    let ws = Workspace::project(
        "broken",
        &[
            (
                "src/main.emet",
                "import package::util::{inc}\n\n-- >>> inc 2\n-- 3\nuse :: Nat\nuse = inc 1\n",
            ),
            ("src/util.emet", UTIL),
            ("src/broken.emet", "pub oops ::\noops = = 1\n"),
        ],
    );
    ws.run(&["src/main.emet"]).passes(1);
    ws.run(&[""]).stops_with(&["broken.emet"]);

    // The entry is not read when nothing reaches it.
    ws.write("src/main.emet", "pub oops ::\noops = = 1\n");
    ws.write("src/a.emet", "-- >>> 1 + 1\n-- 2\nuse :: Nat\nuse = 1\n");
    ws.run(&["src/a.emet"]).passes(1);
}

#[test]
fn adr0145_i4_each_file_runs_once() {
    let ws = Workspace::project(
        "once",
        &[
            (
                "src/main.emet",
                "import package::util::{inc}\n\n-- >>> inc 2\n-- 3\nuse :: Nat\nuse = inc 1\n",
            ),
            (
                "src/util.emet",
                "-- >>> inc 7\n-- 8\npub inc :: Nat -> Nat\ninc n = n + 1\n",
            ),
        ],
    );
    ws.run(&[""]).passes(2);
    ws.run(&["", "src/util.emet", "src/../src/main.emet"])
        .passes(2);
    let main_only = ws.run(&["src/main.emet"]);
    main_only.passes(1);
    assert_eq!(main_only.ids(), ["doctest/line_3"]);
}

const HASKELL_MANIFEST: &str = "[package]\nname = \"p\"\nversion = \"0.1.0\"\n\n[dependencies]\nh = { path = \"hs\", lang = \"haskell\" }\n";

const HASKELL_INC: &str = "module Inc (inc, Wrap(..)) where\n\ndata Wrap = Wrap Int\n\ninc :: Int -> Int\ninc x = x + 1\n";

#[test]
fn adr0145_i5_only_tests_that_evaluate_haskell_fail() {
    let ws = Workspace::new("haskell");
    ws.write("emet.toml", HASKELL_MANIFEST)
        .write("hs/Inc.hs", HASKELL_INC)
        .write(
            "src/main.emet",
            r#"import h::{inc, Wrap}
import std::Haskell
import std::Test::Spec
import std::Test::Assert
import std::Test::Prop

-- >>> plain 1
-- 2
-- >>> Haskell.toInt (inc (Haskell.fromInt 1))
-- 2
-- >>> Haskell.toInt (h::inc (Haskell.fromInt 1))
-- 2
-- >>> shadow 5
-- 6
-- >>> viaHaskell 1
-- 2
-- >>> isWrap (Wrap one)
-- True
plain :: Int -> Int
plain n = n + 1

shadow :: Int -> Int
shadow inc = inc + 1

viaHaskell :: Int -> Int
viaHaskell n = Haskell.toInt (inc (Haskell.fromInt n))

isWrap :: h::Inc::Wrap -> Bool
isWrap _ = True

one :: hs::Prelude::Int
one = Haskell.fromInt 1

tests :: TestTree
tests = describe "t" [
  it "plain" (\u -> assertEqual "plain" (plain 1) 2),
  it "haskell" (\u -> assertEqual "haskell" (viaHaskell 1) 2),
  prop "generator" (mapGen (\n -> viaHaskell n) (int (linear 0 3))) (\n -> assertEqual "any" True True)
]
"#,
        );
    assert_eq!(ws.check_errors(), Vec::<String>::new());
    let run = ws.run(&["src/main.emet"]);
    let results = run.results();
    let outcomes: Vec<&str> = results.iter().map(|(_, o, _)| o.as_str()).collect();
    assert_eq!(
        outcomes,
        [
            "pass", "fail", "fail", "pass", "fail", "fail", "pass", "fail", "fail"
        ],
        "{results:?}"
    );
    for (index, (id, outcome, message)) in results.iter().enumerate() {
        if outcome == "fail" {
            let subject = if index == 8 {
                "Haskell constructor `h::Wrap`"
            } else {
                "Haskell function `h::inc`"
            };
            assert!(message.contains("E08007"), "{id}: {message}");
            assert!(
                message.contains(&format!("{subject} cannot run in `emet test`")),
                "{id}: {message}"
            );
            assert!(
                message.contains("help: `emet test` uses the Emet evaluator, which cannot run Haskell code; test this function through a program built with `emet build`"),
                "{id}: {message}"
            );
        }
    }

    // Only the module that wrote the expression decides whether the name is Haskell.
    let other = Workspace::new("haskell-elsewhere");
    other
        .write("emet.toml", HASKELL_MANIFEST)
        .write("hs/Inc.hs", HASKELL_INC)
        .write(
            "src/main.emet",
            "import package::util::{twice}\n\n-- >>> inc 1\n-- 2\n-- >>> twice 1\n-- 3\nuse :: Int\nuse = 1\n",
        )
        .write(
            "src/util.emet",
            "import std::Haskell\nimport h::{inc}\n\npub twice :: Int -> Int\ntwice n = Haskell.toInt (inc (inc (Haskell.fromInt n)))\n",
        );
    let results = other.run(&["src/main.emet"]).results();
    assert!(results[0].2.contains("E02102"), "{results:?}");
    assert!(!results[0].2.contains("E08007"), "{results:?}");
    assert!(results[1].2.contains("E08007"), "{results:?}");

    // A Haskell function hides the function of the same name in the standard library.
    let hiding = Workspace::new("haskell-hiding");
    hiding
        .write("emet.toml", HASKELL_MANIFEST)
        .write(
            "hs/Same.hs",
            "module Same (id) where\nimport Prelude hiding (id)\n\nid :: Int -> Int\nid x = x + 100\n",
        )
        .write(
            "src/main.emet",
            "import std::Haskell\nimport h::{id}\n\n-- >>> use 1\n-- 1\nuse :: Int -> Int\nuse n = Haskell.toInt (id (Haskell.fromInt n))\n",
        );
    let results = hiding.run(&["src/main.emet"]).results();
    assert!(results[0].2.contains("E08007"), "{results:?}");

    // A `TestTree` that needs Haskell to be built has no list of tests.
    let tree = Workspace::new("haskell-tree");
    tree.write("emet.toml", HASKELL_MANIFEST)
        .write("hs/Inc.hs", HASKELL_INC)
        .write(
            "src/main.emet",
            "import std::Haskell\nimport h::{inc}\nimport std::Test::Spec\nimport std::Test::Assert\n\nname :: Int -> String\nname n = show (Haskell.toInt (inc (Haskell.fromInt n)))\n\ntests :: TestTree\ntests = it (name 1) (\\u -> assertEqual \"x\" 1 1)\n",
        );
    let run = tree.run_with(
        &["src/main.emet"],
        TestConfig {
            format: TestOutputFormat::Human,
            ..json_config()
        },
    );
    run.stops_with(&["E08007", "src/main.emet:10:1"]);
}

#[test]
fn adr0145_i6_standalone_files_are_unchanged() {
    let examples = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/tests");
    let mut ids = Vec::new();
    for file in ["Append.emet", "Double.emet", "Reverse.emet"] {
        let run = Run::new(run_emet_tests(&[examples.join(file)], &json_config()));
        assert_eq!(run.0.exit_code, 0, "{}", run.0.stderr);
        ids.extend(run.ids());
    }
    assert_eq!(
        ids,
        [
            "doctest/line_7",
            "double/zero",
            "double/pair",
            "reverse-twice"
        ]
    );

    let ws = Workspace::new("standalone");
    ws.write(
        "a.emet",
        "import std::Test::Doc\n\n-- >>> missing\n-- 1\n-- >>> other::missing\n-- 1\nx :: Nat\nx = 1\n\ntests :: TestTree\ntests = doctestFile \"virtual.emet\"\n",
    );
    let results = ws.run(&["a.emet"]).results();
    let doc_file =
        "[E08004] doctestFile cannot read host path `virtual.emet` in PureDeterministic mode";
    assert_eq!(results[0].0, "a/doctest:virtual.emet");
    assert_eq!(results[0].2, doc_file);
    assert_eq!(results[1].0, "a/doctest/line_3");
    assert!(
        results[1].2.contains("E02102") && results[1].2.contains("unbound identifier `missing`"),
        "{results:?}"
    );
    assert_eq!(results[2].0, "a/doctest/line_5");
    assert!(
        results[2].2.contains("E02101")
            && results[2]
                .2
                .contains("unsupported qualified symbol `other.missing`"),
        "{results:?}"
    );

    ws.write(
        "b.emet",
        "import \"./a.emet\"\n\n-- >>> x\n-- 1\ny :: Nat\ny = x\n",
    );
    ws.run(&["b.emet"]).stops_with(&["E02102"]);
}

#[test]
fn adr0145_i7_results_do_not_depend_on_jobs() {
    let mut main = String::from("import package::util::{inc}\n\n");
    for n in 0..12 {
        let expected = if n % 5 == 0 { 0 } else { n + 1 };
        main.push_str(&format!("-- >>> inc {n}\n-- {expected}\n"));
    }
    main.push_str("use :: Nat\nuse = inc 1\n");
    let ws = Workspace::project(
        "jobs",
        &[
            ("src/main.emet", main.as_str()),
            (
                "src/util.emet",
                "-- >>> inc 7\n-- 8\npub inc :: Nat -> Nat\ninc n = n + 1\n",
            ),
        ],
    );
    let run = |jobs, timeout_ms| {
        ws.run_with(
            &[""],
            TestConfig {
                jobs,
                timeout_ms,
                ..json_config()
            },
        )
        .results()
    };
    let serial = run(1, None);
    assert_eq!(serial.len(), 13);
    assert_eq!(
        serial.iter().filter(|(_, o, _)| o == "fail").count(),
        3,
        "{serial:?}"
    );
    assert_eq!(run(4, None), serial);
    assert_eq!(run(4, Some(600_000)), serial);
}

#[test]
fn adr0145_i8_reachable_errors_stop_the_run() {
    let cycle = Workspace::project(
        "cycle",
        &[
            (
                "src/main.emet",
                "import package::a::{x}\n\nuse :: Nat\nuse = x\n",
            ),
            (
                "src/a.emet",
                "import package::b::{y}\n\npub x :: Nat\nx = y\n",
            ),
            (
                "src/b.emet",
                "import package::a::{x}\n\npub y :: Nat\ny = x\n",
            ),
        ],
    );
    cycle.run(&["src/main.emet"]).stops_with(&["E03001"]);
    assert!(cycle.check_errors().iter().any(|e| e.starts_with("E03001")));

    let project = Workspace::project(
        "errors",
        &[
            ("src/main.emet", "pub main :: Nat\nmain = 0\n"),
            ("src/util.emet", UTIL),
            (
                "tests/Foo.emet",
                "import package::util::{inc}\n\nuse :: String\nuse = inc 1\n",
            ),
            (
                "tests/Private.emet",
                "import package::util::{hidden}\n\nuse :: Nat\nuse = hidden\n",
            ),
            (
                "tests/Missing.emet",
                "import package::nowhere::{x}\n\nuse :: Nat\nuse = x\n",
            ),
        ],
    );
    assert_eq!(project.check_errors(), Vec::<String>::new());
    let foo = project.run(&["tests/Foo.emet"]);
    foo.stops_with(&["E0"]);
    assert!(foo.0.stderr.contains("tests/Foo.emet"), "{}", foo.0.stderr);
    project.run(&["tests/Private.emet"]).stops_with(&["E03002"]);
    project.run(&["tests/Missing.emet"]).stops_with(&["E03006"]);

    let manifest = Workspace::project("manifest", &[("src/a.emet", "x :: Nat\nx = 1\n")]);
    manifest.write("emet.toml", "[package\nname = \"p\"\n");
    let resolved = resolve_project_from_dir(&manifest.0).diagnostics.resolve();
    let code = resolved[0].code().to_string();
    manifest.run(&["src/a.emet"]).stops_with(&[&code]);

    // Two projects: one error stops both, and equal paths stay apart.
    let main = "import package::util::{inc}\n\n-- >>> inc 2\n-- 3\nuse :: Nat\nuse = inc 1\n";
    let two = Workspace::new("two");
    for name in ["one", "two"] {
        two.write(&format!("{name}/emet.toml"), MANIFEST)
            .write(&format!("{name}/src/main.emet"), main)
            .write(&format!("{name}/src/util.emet"), UTIL);
    }
    let paths = ["one/src/main.emet", "two/src/main.emet"];
    two.run(&paths).passes(2);
    let human = || TestConfig {
        format: TestOutputFormat::Human,
        ..json_config()
    };
    two.write(
        "two/src/util.emet",
        "pub inc :: Nat -> Nat\ninc n = \"second\"\n",
    );
    let run = two.run_with(&paths, human());
    run.stops_with(&["two/src/util.emet", "inc n = \"second\""]);
    assert!(!run.0.stderr.contains("one/src"), "{}", run.0.stderr);
    two.write(
        "one/src/util.emet",
        "pub inc :: Nat -> Nat\ninc n = \"first\"\n",
    );
    two.run_with(&paths, human()).stops_with(&[
        "one/src/util.emet",
        "inc n = \"first\"",
        "two/src/util.emet",
        "inc n = \"second\"",
    ]);
}

#[test]
fn adr0145_a3_modules_are_checked_once() {
    let ws = Workspace::project("profile", &[]);
    for module in 0..10 {
        let mut source = String::new();
        if module > 0 {
            source.push_str(&format!("import package::m{}\n\n", module - 1));
        }
        for case in 0..10 {
            source.push_str(&format!("-- >>> f{module} {case}\n-- {}\n", case + module));
        }
        source.push_str(&format!(
            "pub f{module} :: Nat -> Nat\nf{module} n = n + {module}\n"
        ));
        ws.write(&format!("src/m{module}.emet"), &source);
    }
    let run = ws.run_with(
        &[""],
        TestConfig {
            profile_json: true,
            ..json_config()
        },
    );
    run.passes(100);
    let profile = parse_json(run.0.stderr.trim()).unwrap();
    let count = |value: Option<&JsonValue>| value.and_then(JsonValue::as_u64);
    assert_eq!(count(profile.get("files_count")), Some(10));
    assert_eq!(count(profile.get("parsed_modules")), Some(10));
    let typecheck = profile.get("typecheck").unwrap();
    assert_eq!(count(typecheck.get("checked_modules")), Some(10));
}
