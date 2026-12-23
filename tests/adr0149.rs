//! Emet ADR 0149: a structural record has the same value on every backend, an
//! update is checked against the type of the field, and the type checker
//! rejects the projections and the extensions that have no single meaning.

mod backends;
#[path = "support/wasmtime.rs"]
mod wasmtime;

use std::path::Path;

use emet::compiler::BuildConfig;
use emet::compiler::mcore_ir::{
    FrontendCoreModule, MCORE_IR_SCHEMA_VERSION_V2, compile_source_to_mcore_ir,
};
use emet::diagnostic::DiagnosticBag;
use emet::syntax::parse_module;
use emet::typesys::check_module_with_artifacts;

use backends::{FILE, Workspace, assert_rows, failures, render, results, tree_eval, vm_eval};

/// A `data` type that has the fields of the records below at other positions.
const OTHER: &str = "pub data R = R { a :: Int, x :: Int, y :: Int }\n";

/// Reads both fields, so that the result shows which value each one has.
const G: &str = "\
g :: { x :: Int, y :: Int } -> Int
g q = 10 * q.x + q.y

";

const SWAP: &str = "\
s :: { x :: Int, y :: Int } -> { x :: Int, y :: Int }
s r = { r | x := r.y, y := r.x }

";

const EXTEND: &str = "\
f :: { x :: Int | r } -> { x :: Int, y :: Bool | r }
f r = { r | y = True }

";

fn program(decls: &str, main: &str) -> String {
    format!("{decls}\npub main :: Int\nmain = {main}\n")
}

/// The errors of the type checker, as `line:column code: message`.
fn check(src: &str) -> Vec<String> {
    let mut bag = DiagnosticBag::new();
    if let Some(module) = parse_module(FILE, src, &mut bag) {
        let _ = check_module_with_artifacts(FILE, src, &module, &mut bag);
    }
    bag.resolve()
        .iter()
        .filter(|d| d.severity() == emet::diagnostic::Severity::Error)
        .map(|d| {
            let at = d.span();
            format!(
                "{}:{} {}: {}",
                at.line,
                at.column,
                d.code().as_str(),
                d.message()
            )
        })
        .collect()
}

#[track_caller]
fn assert_checks(src: &str) {
    assert_eq!(check(src), Vec::<String>::new(), "{src}");
}

/// The checker reports only the error `want` at the first place of `at` in `src`.
#[track_caller]
fn assert_rejected(src: &str, at: &str, want: &str) {
    let start = src.find(at).expect("the place of the error");
    let line = src[..start].matches('\n').count() + 1;
    let column = start - src[..start].rfind('\n').map_or(0, |n| n + 1) + 1;
    assert_eq!(check(src), [format!("{line}:{column} {want}")], "{src}");
}

#[test]
fn adr0149_i1_structural_records_agree_on_all_paths() {
    let both = |decls: &str, main: &str| program(&format!("{G}{decls}"), main);
    assert_rows(&[
        ("project", both("", "g { x = 1, y = 2 }"), 12),
        ("project_unsorted", both("", "g { y = 2, x = 1 }"), 12),
        (
            "row_polymorphic",
            program(
                "gy :: { y :: Int | r } -> Int\ngy r = r.y\n",
                "10 * gy { x = 1, y = 2 } + gy { y = 3, z = 4 }",
            ),
            23,
        ),
        ("swap", both(SWAP, "g (s { x = 1, y = 2 })"), 21),
        (
            "extend",
            program(
                "e :: { x :: Int, y :: Int } -> { x :: Int, y :: Int, z :: Int }\n\
                 e r = { r | z = 3 }\n\n\
                 h :: { x :: Int, y :: Int, z :: Int } -> Int\n\
                 h r = 100 * r.x + 10 * r.y + r.z\n",
                "h (e { x = 1, y = 2 })",
            ),
            123,
        ),
        (
            "update_literal",
            both(
                "s :: { x :: Int, y :: Int } -> { x :: Int, y :: Int }\ns r = { r | x := 5 }\n",
                "g (s { x = 1, y = 2 })",
            ),
            52,
        ),
        (
            "update_function",
            program(
                "s :: { f :: Int -> Int } -> { f :: Int -> Int }\n\
                 s r = { r | f := \\n -> n + 1 }\n\n\
                 same :: Int -> Int\nsame n = n\n",
                "(s { f = same }).f 6",
            ),
            7,
        ),
        (
            "nested",
            program("", "{ a = { x = 4, y = 5 }, b = 6 }.a.y"),
            5,
        ),
        (
            "value_kinds",
            program(
                "f :: { b :: Bool, s :: String, r :: { x :: Int }, n :: Int } -> Int\n\
                 f v = (v.b ? 1 : 2) * 100 + len v.s * 10 + v.r.x + (v.n - 9223372036854775800)\n\n\
                 len :: String -> Int\nlen \"hi\" = 2\nlen _ = 0\n",
                "f { b = True, s = \"hi\", r = { x = 1 }, n = 9223372036854775807 }",
            ),
            128,
        ),
        (
            "late_target",
            program(
                "ap :: a -> (a -> b) -> b\nap v f = f v\n",
                "ap { x = 3, q = 4 } (\\r -> r.x)",
            ),
            3,
        ),
        (
            "annotated_where",
            program(
                "pub data R = R { a :: Int, x :: Int }\n\n\
                 use :: Int -> Int\n\
                 use _ = h { x = 7, y = 1 }\n  where {\n    \
                 h :: { x :: Int | q } -> Int\n    h r = r.x\n  }\n",
                "use 0",
            ),
            7,
        ),
        (
            "two_data",
            program(
                "data P = P { a :: Int, x :: Int }\ndata Q = Q { x :: Int, b :: Int }\n\n\
                 px :: P -> Int\npx p = p.x\n\nqx :: Q -> Int\nqx q = q.x\n",
                "10 * px (P { a = 1, x = 2 }) + qx (Q { x = 3, b = 4 })",
            ),
            23,
        ),
        (
            "adr0086",
            program(
                "getX :: { x :: Int | r } -> Int\ngetX r = r.x\n\n\
                 setY :: { y :: String | r } -> { y :: String | r }\n\
                 setY r = { r | y := \"new\" }\n\n\
                 addZ :: { x :: Int | r } -> { x :: Int, z :: Bool | r }\n\
                 addZ r = { r | z = True }\n\n\
                 splitXY :: { x :: Int, y :: String | r } -> (Int, String, Record r)\n\
                 splitXY { x, y | rest } = (x, y, rest)\n\n\
                 len :: String -> Int\nlen \"new\" = 3\nlen \"hi\" = 2\nlen _ = 0\n\n\
                 all :: Int -> Int\n\
                 all _ = case splitXY { x = 10, y = \"hi\", w = 99 } of {\n  \
                 (px, py, rest) -> (getX r0 + 10 * len r0.y + 100 * len (setY r0).y \
                 + 1000 * (if (addZ r0).z then 4 else 5)) + 10000 * (px + rest.w) \
                 + 10000000 * len py\n}\n  where {\n    r0 = { x = 1, y = \"ok\" }\n  }\n",
                "all 0",
            )
            .replace("(if (addZ r0).z then 4 else 5)", "((addZ r0).z ? 4 : 5)"),
            21_094_301,
        ),
    ]);
}

#[test]
fn adr0149_i1_patterns_agree_on_all_paths() {
    assert_rows(&[
        (
            "variables",
            program(
                "g :: { x :: Int, y :: Int } -> Int\ng { x = a, y = b } = 10 * a + b\n",
                "g { x = 1, y = 2 }",
            ),
            12,
        ),
        (
            "literals",
            program(
                "g :: { x :: Int, y :: Int } -> Int\ng { x = 1, y = 2 } = 7\ng _ = 8\n",
                "100 * g { x = 1, y = 2 } + 10 * g { x = 3, y = 2 } + g { x = 1, y = 3 }",
            ),
            788,
        ),
        (
            "in_tuple",
            program(
                "f :: (Int, { x :: Int, y :: Int }) -> Int\n\
                 f (n, { x = a, y = b }) = 100 * n + 10 * a + b\n",
                "f (3, { x = 1, y = 2 })",
            ),
            312,
        ),
        (
            "literals_in_tuple",
            program(
                "f :: (Int, { x :: Int, y :: Int }) -> Int\n\
                 f (1, { x = 1, y = b }) = b\nf (n, { x = a, y = 2 }) = 10 * n + a\nf _ = 9\n",
                "1000 * f (1, { x = 1, y = 7 }) + 10 * f (1, { x = 3, y = 2 }) \
                 + f (1, { x = 3, y = 3 })",
            ),
            7139,
        ),
        (
            "case",
            program(
                "f :: { x :: Int, y :: Int } -> Int\n\
                 f r = case r of {\n  { x = 1 | rest } -> rest.y;\n  { x = a, y = b } -> a * b\n}\n",
                "10 * f { x = 1, y = 5 } + f { x = 3, y = 2 }",
            ),
            56,
        ),
        (
            "lambda",
            program(
                "ap :: { x :: Int, y :: Int } -> ({ x :: Int, y :: Int } -> Int) -> Int\n\
                 ap r h = h r\n",
                "ap { x = 4, y = 2 } (\\{ x = a, y = b } -> 10 * a + b)",
            ),
            42,
        ),
        (
            "rest",
            program(
                "f :: { x :: Int, w :: Int } -> Int\nf { x = a | rest } = 10 * a + rest.w\n",
                "f { x = 1, w = 2 }",
            ),
            12,
        ),
        (
            "rest_extended",
            program(
                "f :: { x :: Int, w :: Int } -> Int\n\
                 f { x = _ | rest } = 10 * { rest | x = 7 }.x + { rest | x = 7 }.w\n",
                "f { x = 1, w = 2 }",
            ),
            72,
        ),
    ]);
}

#[test]
fn adr0149_i1_lazy_records_agree_on_all_paths() {
    let lazy = |decl: &str| {
        program(
            &format!("g :: lazy {{ x :: Int }} -> Int\n{decl}\n"),
            "g (lazy { x = 7 })",
        )
    };
    assert_rows(&[
        ("lazy_project", lazy("g r = r.x"), 7),
        ("lazy_update", lazy("g r = { r | x := r.x }.x"), 7),
        ("lazy_extend", lazy("g r = { r | y = 3 }.x"), 7),
        ("lazy_pattern", lazy("g { x = a } = a"), 7),
        (
            "lazy_rest",
            lazy("g { x = a | rest } = { rest | x = a }.x"),
            7,
        ),
        (
            "lazy_argument",
            program(
                "g :: lazy { x :: Int, y :: Int } -> Int\ng r = 10 * r.x + r.y\n\n\
                 mk :: Int -> { x :: Int, y :: Int }\nmk n = { x = n, y = n + 1 }\n",
                "g (mk 4)",
            ),
            45,
        ),
    ]);
}

#[test]
fn adr0149_i2_unrelated_data_declarations_do_not_matter() {
    let sources = [
        (
            "swap",
            program(&format!("{SWAP}{G}"), "g (s { x = 1, y = 2 })"),
            21,
        ),
        ("project", program(G, "g { x = 1, y = 2 }"), 12),
        ("sum", program(G, "100 * 3 + g { x = 1, y = 2 }"), 312),
        (
            "pattern",
            program(
                "f :: { x :: Int, y :: Int } -> Int\nf { y = 2 | r } = r.x\nf { x = a, y = b } = a * b\n",
                "10 * f { x = 1, y = 2 } + f { x = 3, y = 3 }",
            ),
            19,
        ),
    ];
    let rows: Vec<(&str, String, i64)> = sources
        .into_iter()
        .flat_map(|(name, src, want)| [(name, format!("{OTHER}\n{src}"), want), (name, src, want)])
        .collect();
    assert_rows(&rows);
}

#[test]
fn adr0149_i3_updates_keep_the_original_record() {
    assert_rows(&[
        (
            "update",
            program(
                "f :: { x :: Int, y :: Int } -> Int\n\
                 f r = case { r | x := 5 } of {\n  n -> 1000 * r.x + 100 * n.x + 10 * r.x + r.y\n}\n",
                "f { x = 1, y = 2 }",
            ),
            1512,
        ),
        (
            "extend",
            program(
                "f :: { x :: Int, y :: Int } -> Int\n\
                 f r = case { r | a = 5 } of {\n  n -> 1000 * n.x + 100 * n.a + 10 * r.x + r.y\n}\n",
                "f { x = 1, y = 2 }",
            ),
            1512,
        ),
        (
            "unique",
            program(
                "f :: { x :: Int, y :: Int } -> { x :: Int, y :: Int }\n\
                 f r = { { r | x := r.x + 1 } | y := r.x }\n",
                "10 * (f (f { x = 1, y = 9 })).x + (f (f { x = 1, y = 9 })).y",
            ),
            32,
        ),
    ]);
}

#[test]
fn adr0149_i4_update_values_are_checked_against_the_field() {
    let update = |field: &str, value: &str| {
        format!("s :: {{ x :: {field} }} -> {{ x :: {field} }}\ns r = {{ r | x := {value} }}\n")
    };
    for (field, value) in [
        ("Int", "5"),
        ("Rat", "5"),
        ("Int8", "5"),
        ("Maybe Int", "Just 5"),
        ("Int -> Int", "\\n -> n + 1"),
        ("Nat", "5"),
    ] {
        let import = if field == "Int8" {
            "import std::Int::{Int8}\n\n"
        } else {
            ""
        };
        assert_checks(&format!("{import}{}", update(field, value)));
    }
    assert_checks("s :: { x :: Int | r } -> { x :: Int | r }\ns r = { r | x := 5 }\n");
    assert_rejected(
        "s :: { x :: Nat } -> Int -> { x :: Nat }\ns r n = { r | x := n }\n",
        "n }\n",
        "E02101: type mismatch: expected `Nat`, found `Int`",
    );
    assert_rejected(
        &update("Nat", "0 - 5"),
        "0 - 5",
        "E02101: type mismatch: expected `Nat`, found `Int`",
    );
    assert_rejected(
        &update("Int", "True"),
        "True",
        "E02101: type mismatch: expected `Int`, found `Bool`",
    );
}

/// Named records, their patterns and projections, a tuple, a list and a closure.
const NAMED: &str = "\
pub data P = P { a :: Int, x :: Int } | Q { x :: Int }

px :: P -> Int
px p = p.x

f :: P -> Int
f P { a = 1, x = n } = n
f P { a = n } = n
f Q { x = 0 } = 9
f q = q.x

both :: (Int, List Int) -> Int
both (n, [m]) = n + m
both (n, _) = n

ap :: (Int -> Int) -> Int
ap h = h 3

pub main :: Int
main = px (P { a = 1, x = 2 }) + f (Q { x = 4 }) + both (1, [2]) + ap (\\n -> n + f (P { x = n, a = 5 }))
";

fn mcore_ir(src: &str) -> FrontendCoreModule {
    let bytes = compile_source_to_mcore_ir(FILE, src, &BuildConfig::default())
        .unwrap_or_else(|bag| panic!("{}", render(&bag, src)));
    FrontendCoreModule::from_binary_bytes(&bytes).expect("decode mcore-ir")
}

#[test]
fn adr0149_i5_programs_without_structural_records_are_unchanged() {
    let actual = format!("{:#?}\n", mcore_ir(NAMED));
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/adr0149/named.mcore-ir.txt");
    let expected = std::fs::read_to_string(&fixture)
        .expect("read the saved mcore-ir")
        .replace("\r\n", "\n");
    assert!(actual == expected, "mcore-ir changed:\n{actual}");
}

#[test]
fn adr0149_i5_structural_records_use_schema_v2() {
    let src = program(&format!("{SWAP}{G}"), "g (s { x = 1, y = 2 })");
    let module = mcore_ir(&src);
    assert_eq!(module.schema_version, MCORE_IR_SCHEMA_VERSION_V2);
    let bytes = module.to_binary_bytes().expect("encode mcore-ir");
    assert_eq!(FrontendCoreModule::from_binary_bytes(&bytes), Ok(module));
}

#[test]
fn adr0149_i1_undetermined_projections_are_rejected() {
    let undetermined = |field: &str| {
        format!(
            "E02108: cannot determine the record type for field `{field}`; add a type annotation"
        )
    };
    let with_h = |h: &str, main: &str| {
        format!(
            "data R = R {{ a :: Int, x :: Int }}\n\n\
             use :: Int -> Int\nuse _ = {main}\n  where {{\n    {h}\n  }}\n"
        )
    };
    assert_rejected(
        &with_h("h r = r.x", "h { x = 7, y = 1 }"),
        "r.x",
        &undetermined("x"),
    );
    assert_rejected(
        &with_h("h r = r.nofield", "h { x = 7, y = 1 }"),
        "r.nofield",
        &undetermined("nofield"),
    );
    assert!(check("h r = r.x\n").contains(&format!("1:7 {}", undetermined("x"))));
    assert_rejected(
        "h :: Int -> Int\nh n = n.x\n",
        "n.x",
        "E02108: unknown field `x` on type `Int`",
    );
    assert_rejected(
        "data R = R { a :: Int }\n\nh :: R -> Int\nh n = n.x\n",
        "n.x",
        "E02108: unknown field `x` on type `R`",
    );
    assert_rejected(
        "h :: a -> Int\nh n = n.x\n",
        "n.x",
        "E02108: unknown field `x` on type `a`",
    );
    // The type of a projection that is known later is the type of the field.
    assert_rejected(
        "ap :: (a -> b) -> a -> b\nap f v = f v\n\n\
         m :: String\nm = ap (\\r -> r.x) { x = 3, q = 4 }\n",
        "ap (\\r",
        "E02101: type mismatch: expected `String`, found `Nat`",
    );
    // An error that another error causes is not reported.
    assert_eq!(check("h :: Int\nh = nothere.x\n").len(), 1);
}

#[test]
fn adr0149_i1_i2_projections_in_default_methods() {
    let src = program(
        "pub data R = R { a :: Int, x :: Int }\n\n\
         class Size a where {\n  size :: a -> Int\n  \
         at :: a -> { x :: Int, y :: Int } -> Int\n  \
         at v r = 100 * size v + 10 * r.x + { r | y := size v }.y\n  \
         un :: a -> { x :: Int, y :: Int } -> Int\n  \
         un v { x = 1 | rest } = rest.y\n  un v { x = n, y = _ } = n\n  \
         nm :: a -> R -> Int\n  nm v r = r.x\n}\n\n\
         instance Size Int where {\n  size n = n\n}\n\n\
         three :: Int\nthree = 3\n",
        "10000 * at three { x = 2, y = 9 } + 1000 * un three { x = 1, y = 4 } \
         + 100 * un three { x = 5, y = 4 } + nm three (R { a = 1, x = 6 })",
    );
    assert_rows(&[("default_methods", src, 3_234_506)]);
}

/// The effects of the calls of `tick`, the first one in the lowest digit.
fn traced(body: &str) -> String {
    program(
        &format!(
            "effect Tick {{\n  tick :: Int -> Int\n}}\n\nzero :: {{ x :: Int, y :: Int }}\n\
             zero = {{ x = 0, y = 0 }}\n\n\
             trace :: Unit -> Int\n\
             trace _ = handle {body} with {{\n  return _ -> 0;\n  tick n -> n + 10 * resume n\n}}\n"
        ),
        "trace ()",
    )
}

/// Records with values in an order that is not that of the labels.
const ORDERED: [(&str, &str, i64); 3] = [
    ("make", "{ y = FIRST, x = SECOND }.x", 21),
    ("update", "{ zero | y := FIRST, x := SECOND }.x", 21),
    ("extend", "{ zero | w = FIRST, a = SECOND }.x", 21),
];

#[test]
fn adr0149_i6_fields_are_evaluated_and_matched_in_source_order() {
    let mut failed = Vec::new();
    for (name, record, want) in ORDERED {
        let src = traced(
            &record
                .replace("FIRST", "perform tick 1")
                .replace("SECOND", "perform tick 2"),
        );
        // The VM does not run handlers.
        let got = results(name, &src)
            .into_iter()
            .filter(|(backend, _)| *backend != "vm")
            .collect();
        failed.extend(failures(name, want, got));

        // The first value stops the program before the second one, which has no end.
        let src = program(
            &format!(
                "zero :: {{ x :: Rat, y :: Rat }}\nzero = {{ x = 0, y = 0 }}\n\n\
                 divide :: Rat -> Rat\ndivide n = 1 / n\n\n\
                 loop :: Rat -> Rat\nloop n = loop (n + 1)\n\n\
                 stop :: Rat -> Rat\nstop n = {}\n\n\
                 big :: Rat -> Int\nbig n = n > 0 ? 1 : 0\n",
                record
                    .replace("FIRST", "divide n")
                    .replace("SECOND", "loop n")
            ),
            "big (stop 0)",
        );
        for (backend, res) in [("tree", tree_eval(&src)), ("vm", vm_eval(&src))] {
            if !matches!(&res, Err(e) if e.contains("E04103")) {
                failed.push(format!("{name} on {backend} does not stop at `y`: {res:?}"));
            }
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));

    let lazy = |decl: &str| {
        program(
            &format!(
                "loop :: Int -> Int\nloop n = loop (n + 1)\n\n\
                 f :: {{ x :: lazy Int, y :: lazy Int }} -> Int\n{decl}\n"
            ),
            "f { x = lazy (loop 0), y = lazy 3 }",
        )
    };
    assert_rows(&[("match", lazy("f { y = 1, x = 2 } = 7\nf _ = 8"), 8)]);
}

#[test]
fn adr0149_i7_extensions_never_shadow_a_field() {
    assert_rows(&[
        (
            "without_the_label",
            program(EXTEND, "(f { x = 1, z = 5 }).x"),
            1,
        ),
        (
            "where_without_the_label",
            program(
                "use :: Int -> Int\nuse _ = h { x = 1 }\n  where {\n    h r = { r | y = 3 }.y\n  }\n",
                "use 0",
            ),
            3,
        ),
    ]);
    let duplicate = "E02108: duplicate field `y`: the rest of this record must not have `y`; \
                     pass a record without it, or update it with `:=`";
    assert_rejected(
        &format!("{EXTEND}m :: Int\nm = (f {{ x = 1, y = 5 }}).x\n"),
        "{ x = 1, y = 5 }",
        duplicate,
    );
    let errors = check(
        "use :: Int -> Int\nuse _ = h { x = 1, y = 5 }\n  where {\n    h r = { r | y = 3 }.y\n  }\n",
    );
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].starts_with("2:"), "{errors:?}");
    assert!(errors[0].ends_with(duplicate), "{errors:?}");
    assert_rejected(
        "f :: { x :: Int | r } -> Bool\nf r = { r | y = True }.y\n",
        "{ r | y = True }",
        "E02108: the row variable `r` may have the field `y`; \
         write `y` before `| r` in the type signature",
    );
    // A constructor says what the rows of its type lack.
    assert_checks(
        "data T r = T { get :: { x :: Int | r }, set :: { x :: Int, y :: Bool | r } }\n\n\
         m :: T r -> { x :: Int, y :: Bool | r }\nm (T a b) = b\n",
    );
}

/// `emet check` and `emet test` reject what the checker rejects.
#[test]
fn adr0149_i1_commands_reject_undetermined_projections() {
    let ws = Workspace::new("commands");
    let file = ws.write(
        "main.emet",
        "-- >>> use 0\n-- 7\n\
         pub use :: Int -> Int\nuse _ = h { x = 7 }\n  where {\n    h r = r.x\n  }\n",
    );
    let path = file.to_str().expect("UTF-8 path").to_owned();
    for command in ["check", "test"] {
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let args = [command.to_owned(), path.clone()];
        let code = emet::run_cli(&args, &mut stdout, &mut stderr);
        stdout.append(&mut stderr);
        let output = String::from_utf8_lossy(&stdout);
        assert_ne!(code, 0, "{command}: {output}");
        assert!(
            output.contains("cannot determine the record type for field `x`"),
            "{command}: {output}"
        );
    }
}
