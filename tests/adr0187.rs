//! Emet ADR 0187: a branch that is never chosen, and a variable that one group of patterns
//! binds twice, are errors.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;

use emet::check::check_module;
use emet::diagnostic::{Diagnostic, DiagnosticBag, Severity};
use emet::embed::EmbedEngine;
use emet::eval::{EvalConfig, Value, compile_and_eval};
use emet::syntax::parse_module;

const FILE: &str = "adr0187.emet";
const UNREACHABLE: &str = "E07100";
const REPEATED: &str = "E02104";

fn diagnostics(file: &str, source: &str) -> Vec<Diagnostic> {
    let mut bag = DiagnosticBag::new();
    if let Some(module) = parse_module(file, source, &mut bag) {
        check_module(file, source, &module, &mut bag);
    }
    bag.resolve()
}

/// The lines of the diagnostics with `code`. Every other error fails the test.
#[track_caller]
fn lines_of(code: &str, source: &str) -> Vec<usize> {
    diagnostics(FILE, source)
        .iter()
        .filter(|d| d.severity() == Severity::Error || d.code().as_str() == code)
        .map(|d| {
            assert_eq!(d.code().as_str(), code, "{d:#?}\n{source}");
            assert_eq!(d.severity(), Severity::Error, "{source}");
            d.span().line
        })
        .collect()
}

/// Programs with unreachable branches, and the number of these.
const UNREACHABLE_BRANCHES: [(&str, usize); 10] = [
    ("f :: Nat -> Nat\nf _ = 1\nf _ = 2\n", 1),
    ("f :: Nat -> Nat\nf _ = 1\nf 1 = 2\nf 2 = 3\n", 2),
    (
        "f :: Int -> Int\nf x\n  | x > 0 = 1\n  | otherwise = 2\n  | x < 0 = 3\n",
        1,
    ),
    (
        "f :: Bool -> Int\nf b = case b of {\n  True -> 1\n  False -> 2\n  True -> 3\n}\n",
        1,
    ),
    (
        "f :: Nat -> Nat\nf x = g x\n  where {\n    g 0 = 1\n    g _ = 2\n    g 1 = 3\n  }\n",
        1,
    ),
    // A constructor of another type.
    (
        "data T = X | Y\nf :: Maybe Int -> Int\nf X = 1\nf (Just n) = n\nf Nothing = 0\n",
        1,
    ),
    // A constructor with another index of a GADT.
    (
        "data E a where {\n  I :: Int -> E Int\n  B :: Bool -> E Bool\n}\nf :: E Int -> Int\nf (I n) = n\nf (B _) = 0\n",
        1,
    ),
    // Two impossible constructors in one equation.
    (
        "data E a where {\n  I :: Int -> E Int\n  B :: Bool -> E Bool\n}\nf :: E Int -> E Int -> Int\nf (I m) (I n) = m + n\nf (B _) (B _) = 0\n",
        1,
    ),
    // An impossible constructor after the equation that receives every argument.
    (
        "data E a where {\n  I :: Int -> E Int\n  B :: Bool -> E Bool\n}\nf :: E Int -> Int\nf _ = 1\nf (B _) = 0\n",
        1,
    ),
    // An impossible constructor in a `case`.
    (
        "data E a where {\n  I :: Int -> E Int\n  B :: Bool -> E Bool\n}\nf :: E Int -> Int\nf e = case e of {\n  I n -> n\n  B _ -> 0\n}\n",
        1,
    ),
];

struct Workspace(PathBuf);

impl Workspace {
    fn new(label: &str, source: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("emet-adr0187-{label}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create a directory");
        std::fs::write(dir.join("main.emet"), source).expect("write the source");
        Self(dir)
    }

    /// The exit code and the output of `emet <command> main.emet`.
    fn emet(&self, command: &str) -> (Option<i32>, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_emet"))
            .arg(command)
            .arg(self.0.join("main.emet"))
            .output()
            .expect("run emet");
        let text = [out.stdout, out.stderr].concat();
        (
            out.status.code(),
            String::from_utf8_lossy(&text).into_owned(),
        )
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn load_as_host(source: &str) -> Result<(), DiagnosticBag> {
    let files = BTreeMap::from([
        (
            "emet.toml".to_owned(),
            "[package]\nname = \"p\"\nversion = \"0.1.0\"\n".to_owned(),
        ),
        ("src/main.emet".to_owned(), source.to_owned()),
    ]);
    EmbedEngine::default().load_memory_project(&files).map(drop)
}

#[test]
fn adr0187_i1_unreachable_branches_stop_every_entry_point() {
    for (i, (program, _)) in UNREACHABLE_BRANCHES.iter().enumerate() {
        let source = format!("{program}\npub main :: Int\nmain = 0\n");
        // The commands share the check, so an equation after `_` and a constructor of another
        // type stand for the others.
        let commands: &[_] = match i {
            0 | 5 => &["check", "lint", "build", "test"],
            _ => &[],
        };
        let workspace = Workspace::new(&format!("i1-{i}"), &source);
        for command in commands {
            let (code, text) = workspace.emet(command);
            assert_eq!(code, Some(1), "{command}: {text}\n{source}");
            assert!(
                text.contains("error[E07100]"),
                "{command}: {text}\n{source}"
            );
        }
        let evaluated = compile_and_eval(FILE, &source, "main", vec![], &EvalConfig::default());
        for (entry, stopped) in [
            ("the evaluator", evaluated.map(drop)),
            ("the host", load_as_host(&source)),
        ] {
            let bag = stopped.expect_err(entry);
            assert!(
                bag.resolve()
                    .iter()
                    .any(|d| d.code().as_str() == UNREACHABLE),
                "{entry}: {bag:?}\n{source}"
            );
        }
    }
}

/// A pattern and the arguments that it matches.
type Row = (&'static str, &'static [usize]);

/// Every sequence of one to three patterns of `rows`.
fn sequences(rows: &[Row]) -> Vec<Vec<Row>> {
    let mut all = Vec::new();
    let mut last: Vec<Vec<Row>> = vec![Vec::new()];
    for _ in 0..3 {
        last = last
            .iter()
            .flat_map(|head| {
                rows.iter()
                    .map(move |row| [head.as_slice(), &[*row]].concat())
            })
            .collect();
        all.extend(last.iter().cloned());
    }
    all
}

/// The first row that matches the argument `value`.
fn chosen(rows: &[Row], value: usize) -> Option<usize> {
    rows.iter()
        .position(|(_, matched)| matched.contains(&value))
}

#[test]
fn adr0187_i2_i3_small_matches_agree_with_enumeration() {
    const BOOLS: [Row; 3] = [("True", &[0]), ("False", &[1]), ("_", &[0, 1])];
    const MAYBES: [Row; 5] = [
        ("Nothing", &[0]),
        ("(Just True)", &[1]),
        ("(Just False)", &[2]),
        ("(Just _)", &[1, 2]),
        ("_", &[0, 1, 2]),
    ];
    let types: [(&str, &[Row], &[&str]); 2] = [
        ("Bool", &BOOLS, &["True", "False"]),
        (
            "(Maybe Bool)",
            &MAYBES,
            &["Nothing", "(Just True)", "(Just False)"],
        ),
    ];
    let mut kept_program = String::new();
    let mut calls = Vec::new();
    let mut expected = Vec::new();
    for (ty, patterns, arguments) in types {
        for rows in sequences(patterns) {
            let values = 0..arguments.len();
            let choices: Vec<_> = values.clone().map(|v| chosen(&rows, v)).collect();
            let unreachable: Vec<usize> = (0..rows.len())
                .filter(|row| !choices.contains(&Some(*row)))
                .collect();
            let is_total = choices.iter().all(Option::is_some);

            let equations: String = rows
                .iter()
                .enumerate()
                .map(|(i, (pattern, _))| format!("f {pattern} = {i}\n"))
                .collect();
            let branches: String = rows
                .iter()
                .enumerate()
                .map(|(i, (pattern, _))| format!("  {pattern} -> {i}\n"))
                .collect();
            for (source, first_line) in [
                (format!("f :: {ty} -> Nat\n{equations}"), 2),
                (
                    format!("f :: {ty} -> Nat\nf v = case v of {{\n{branches}}}\n"),
                    3,
                ),
            ] {
                let found = diagnostics(FILE, &source);
                let lines: Vec<usize> = found
                    .iter()
                    .filter(|d| d.code().as_str() == UNREACHABLE)
                    .map(|d| d.span().line)
                    .collect();
                let want: Vec<usize> = unreachable.iter().map(|row| row + first_line).collect();
                assert_eq!(lines, want, "{found:#?}\n{source}");
                let is_missing = found.iter().any(|d| d.code().as_str() == "E02103");
                assert_eq!(is_missing, !is_total, "{found:#?}\n{source}");
            }

            // The program without these branches chooses the same ones.
            if !is_total {
                continue;
            }
            let name = format!("f{}", calls.len());
            kept_program.push_str(&format!("{name} :: {ty} -> Nat\n"));
            for (i, (pattern, _)) in rows.iter().enumerate() {
                if !unreachable.contains(&i) {
                    kept_program.push_str(&format!("{name} {pattern} = {i}\n"));
                }
            }
            for (value, argument) in arguments.iter().enumerate() {
                calls.push(format!("{name} {argument}"));
                expected.push(choices[value].expect("a chosen row").to_string());
            }
        }
    }
    let source = format!(
        "{kept_program}\nmain :: List Nat\nmain = [{}]\n",
        calls.join(", ")
    );
    assert_eq!(lines_of(UNREACHABLE, &source), [0_usize; 0]);
    let run = compile_and_eval(FILE, &source, "main", vec![], &EvalConfig::default())
        .unwrap_or_else(|bag| panic!("{:#?}", bag.resolve()));
    let Value::List(values) = run.value else {
        panic!("no list");
    };
    let values: Vec<String> = values
        .iter()
        .map(|value| match value {
            Value::Nat(n) => n.to_string(),
            other => panic!("{other:?} is no Nat"),
        })
        .collect();
    assert_eq!(values, expected);
}

#[test]
fn adr0187_i3_a_branch_has_one_diagnostic() {
    for (source, count) in UNREACHABLE_BRANCHES {
        assert_eq!(lines_of(UNREACHABLE, source).len(), count, "{source}");
    }
    // The reason of the type stays.
    for (source, _) in &UNREACHABLE_BRANCHES[5..] {
        let found = diagnostics(FILE, source);
        assert!(
            found.iter().any(|d| d
                .message()
                .starts_with("pattern branch is unreachable for type")),
            "{found:#?}\n{source}"
        );
    }
}

/// The groups of three patterns, with `{0}`, `{1}`, and `{2}` for these.
const GROUPS: [&str; 7] = [
    "f :: Int -> Int -> Int -> Int\nf {0} {1} {2} = 1\n",
    "f :: Int -> Maybe (Int, Int) -> Int\nf {0} (Just ({1}, {2})) = 1\nf _ Nothing = 2\n",
    "f :: (Int, Int, Int) -> Int\nf v = case v of { ({0}, {1}, {2}) -> 1 }\n",
    "f :: Int -> Int -> Int -> Int\nf = \\{0} {1} {2} -> 1\n",
    "effect Put {\n  put :: Int -> Int -> Int -> Unit\n}\nf :: (Unit -> <Put> Int) -> Int\nf run = handle run () with {\n  return _ -> 0\n  put {0} {1} {2} -> resume ()\n}\n",
    "f :: Int -> Int\nf n = g n n n\n  where {\n    g :: Int -> Int -> Int -> Int\n    g {0} {1} {2} = 1\n  }\n",
    "data P = P { a :: Int, b :: List Int }\nf :: P -> Int\nf (P { a = {0}, b = ({1} : {2} : _) }) = 1\nf _ = 2\n",
];

#[test]
fn adr0187_i4_repeated_variables() {
    let names = ["x", "y", "_x", "_"];
    for group in GROUPS {
        for a in names {
            for b in names {
                for c in names {
                    let bound = [a, b, c];
                    let source = group.replace("{0}", a).replace("{1}", b).replace("{2}", c);
                    let repeated = (1..3)
                        .filter(|&i| bound[i] != "_" && bound[..i].contains(&bound[i]))
                        .count();
                    let found = lines_of(REPEATED, &source);
                    assert_eq!(found.len(), repeated, "{source}");
                }
            }
        }
    }

    // The place of the diagnostic is the later variable.
    let columns = |source: &str| -> Vec<(usize, usize)> {
        diagnostics(FILE, source)
            .iter()
            .filter(|d| d.code().as_str() == REPEATED)
            .map(|d| (d.span().line, d.span().column))
            .collect()
    };
    assert_eq!(
        columns("g :: Int -> Maybe (Int, Int) -> Int\ng x (Just (x, x)) = x\ng _ Nothing = 0\n"),
        [(2, 12), (2, 15)]
    );

    for (source, count) in [
        ("g :: (Nat, Nat) -> Nat\ng (x, x) = x\n", 1),
        ("g :: Nat -> Nat -> Nat\ng x x = x\n", 1),
        ("g :: Nat -> Nat -> Nat\ng = \\x x -> x\n", 1),
        ("g :: Nat -> Nat -> Nat\ng _x _x = 1\n", 1),
        ("g :: (Nat, Nat) -> Nat\ng (x, y) = x\n", 0),
        ("g :: Nat -> Nat -> Nat\ng _ _ = 1\n", 0),
        ("f :: Nat -> Nat\nf x = case x of { x -> x }\n", 0),
        ("f :: Nat -> Nat\nf x = (\\x -> x) x\n", 0),
        (
            "data D = A Nat | B Nat\nf :: D -> Nat\nf (A x | B x) = x\n",
            0,
        ),
        // `x` before the alternatives, and `x` after these.
        (
            "data D = A Nat | B Nat\nf :: Nat -> D -> Nat\nf x (A x | B x) = x\n",
            2,
        ),
        (
            "data D = A Nat | B Nat\nf :: D -> Nat -> Nat\nf (A x | B x) x = x\n",
            1,
        ),
        // The equations of an instance.
        (
            "data D = D\nclass Pick a where {\n  pick :: a -> Nat -> Nat -> Nat\n}\ninstance Pick D where {\n  pick _ x x = x\n}\n",
            1,
        ),
    ] {
        assert_eq!(lines_of(REPEATED, source).len(), count, "{source}");
    }
}

#[test]
fn adr0187_i5_uninhabited_types_need_no_branch() {
    for body in [
        "absurd x = case x of {}\n",
        "absurd x = case x of {}\nabsurd y = case y of {}\n",
        "absurd _ = 1\n",
        "absurd v = case v of { x -> 1 }\n",
    ] {
        let ty = if body.contains('1') { "Nat" } else { "a" };
        let source = format!("import std::Void\nabsurd :: Void -> {ty}\n{body}");
        assert_eq!(lines_of(UNREACHABLE, &source), [0_usize; 0], "{source}");
    }
    for source in [
        "f :: Nat -> Nat\nf _ = 1\n",
        "f :: Nat -> Nat\nf 0 = 1\nf _ = 2\n",
        "f :: Int -> Int\nf x\n  | x > 0 = 1\n  | otherwise = 2\n",
        // The check does not look at the values of conditions.
        "f :: Int -> Int\nf x\n  | True = 1\n  | x > 0 = 2\n  | otherwise = 3\n",
    ] {
        assert_eq!(lines_of(UNREACHABLE, source), [0_usize; 0], "{source}");
    }
    // A pattern that looks at another argument is still an unreachable branch.
    let source = "import std::Void\nf :: Void -> Bool -> Nat\nf _ True = 1\nf _ _ = 2\n";
    assert_eq!(lines_of(UNREACHABLE, source), [3]);
}

#[test]
fn adr0187_a1_the_programs_of_the_table_stop_the_check() {
    for (i, source) in [
        "f :: Nat -> Nat\nf _ = 1\nf _ = 2\n",
        "f :: Int -> Int\nf x\n  | otherwise = 1\n  | x > 0 = 2\n",
        "f :: Bool -> Int\nf b = case b of { True -> 1; False -> 2; True -> 3 }\n",
        "data T = X | Y\nf :: Maybe Int -> Int\nf X = 1\nf _ = 2\n",
        "g :: (Nat, Nat) -> Nat\ng (x, x) = x\n",
        "g :: Nat -> Nat -> Nat\ng x x = x\n",
        "g :: Nat -> Nat -> Nat\ng = \\x x -> x\n",
    ]
    .iter()
    .enumerate()
    {
        let (code, text) = Workspace::new(&format!("a1-{i}"), source).emet("check");
        assert_eq!(code, Some(1), "{text}\n{source}");
    }
}

/// The files of golem are checked in the repository of golem.
#[test]
fn adr0187_a2_stdlib_and_golem_sources_are_clean() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("stdlib");
    let mut directories = vec![root];
    let mut count = 0;
    while let Some(directory) = directories.pop() {
        for entry in std::fs::read_dir(directory).expect("read stdlib") {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                directories.push(path);
                continue;
            }
            let source = std::fs::read_to_string(&path).expect("read a module");
            let found: Vec<_> = diagnostics(&path.to_string_lossy(), &source)
                .into_iter()
                // Read as a file of its own, `NonEmpty` has a duplicate constructor.
                .filter(|d| {
                    d.code().as_str() == UNREACHABLE || d.message().contains("duplicate variable")
                })
                .collect();
            assert!(found.is_empty(), "{found:#?}");
            count += 1;
        }
    }
    assert!(count > 80, "{count} modules");
}
