//! Emet ADR 0150: nested or-patterns and structural record patterns are
//! checked for exhaustiveness as if each alternative were its own equation.

use std::collections::BTreeMap;

use emet::diagnostic::{ByteRange, DiagnosticBag};
use emet::pattern::{
    NormPat, PatHead, PatternEnv, check_fun_equations, find_missing_witness, is_useful,
};
use emet::syntax::{Decl, FunEq, Module, parse_module};
use emet::typesys::check_module_with_artifacts;

const DATA: &str = "data E = A | B | D
data W = W { b :: Bool }
";

/// The diagnostics that matter here: `E02103` with the missing case, `E07100`
/// of the exhaustiveness check with the row number, and any other error code.
fn check(source: &str, first_row: usize) -> Vec<String> {
    let file = "adr0150.emet";
    let mut bag = DiagnosticBag::new();
    let module = parse_module(file, source, &mut bag)
        .unwrap_or_else(|| panic!("parse: {:?}\n{source}", bag.resolve()));
    let _ = check_module_with_artifacts(file, source, &module, &mut bag);
    let mut out: Vec<String> = bag
        .resolve()
        .iter()
        .filter_map(|d| match d.code().as_str() {
            "E02103" => {
                let case = d
                    .message()
                    .split_once("missing case `")
                    .or_else(|| d.message().split_once("missing pattern `"))
                    .map_or(d.message(), |(_, rest)| rest.trim_end_matches('`'));
                Some(format!("missing {case}"))
            }
            // The type checker has an `E07100` of its own, for an impossible constructor.
            "E07100" if d.message().starts_with("unreachable") => {
                Some(format!("unreachable {}", d.span().line - first_row + 1))
            }
            code if code.starts_with("E07") => None,
            code => Some(code.to_owned()),
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Checks `rows` once as the equations of a function and, when it has a single
/// argument, once more as the branches of a `case`.
fn assert_rows(ty: &str, rows: &[&str], expected: &[&str]) {
    let equations: String = rows.iter().map(|r| format!("f {r} = 1\n")).collect();
    let source = format!("{DATA}\nf :: {ty} -> Int\n{equations}");
    assert_eq!(check(&source, 5), expected, "{source}");
    if ty.contains("->") {
        return;
    }
    let branches: String = rows.iter().map(|r| format!("  {r} -> 1\n")).collect();
    let source = format!("{DATA}\nf :: {ty} -> Int\nf v = case v of {{\n{branches}}}\n");
    assert_eq!(check(&source, 6), expected, "{source}");
}

#[test]
fn adr0150_i1_nested_or_patterns_are_exhaustive() {
    for (ty, rows) in [
        ("Maybe Bool", &["(Just (True | False))", "Nothing"][..]),
        ("(Bool, Int)", &["(True | False, _)"]),
        (
            "Maybe (Bool, Bool)",
            &["(Just (True | False, True | False))", "Nothing"],
        ),
        ("List Bool", &["[]", "((True | False) : xs)"]),
        ("Maybe (List Int)", &["(Just ([] | (y : ys)))", "Nothing"]),
        ("W", &["(W { b = (True | False) })"]),
        (
            "Maybe (Maybe Bool)",
            &["(Just (Nothing | Just (True | False)))", "Nothing"],
        ),
        ("Maybe Bool", &["(Just ((True | False) | True))", "Nothing"]),
        // These were already right.
        ("Bool", &["(True | False)"]),
        ("E", &["(A | (B | D))"]),
        ("Maybe Bool", &["(Just True | Just False)", "Nothing"]),
        ("Maybe E", &["(Just (A | B))", "(Just D)", "Nothing"]),
        ("Maybe Int", &["(Just (1 | 2))", "(Just _)", "Nothing"]),
        ("Maybe Int", &["(Just (1 | _))", "Nothing"]),
    ] {
        assert_rows(ty, rows, &[]);
    }
}

#[test]
fn adr0150_i1_missing_cases_name_the_constructor() {
    assert_rows(
        "Maybe E",
        &["(Just (A | B))", "Nothing"],
        &["missing Just D"],
    );
    assert_rows(
        "Maybe Bool",
        &["(Just (True | True))", "Nothing"],
        &["missing Just False"],
    );
    assert_rows(
        "Maybe Int",
        &["(Just (1 | 2))", "Nothing"],
        &["missing Just _"],
    );
}

#[test]
fn adr0150_i2_covered_branches_are_unreachable() {
    assert_rows(
        "Maybe Bool",
        &["(Just (True | False))", "Nothing", "_"],
        &["unreachable 3"],
    );
    assert_rows(
        "Maybe Bool",
        &["(Just (True | False))", "(Just _)", "Nothing"],
        &["unreachable 2"],
    );
    assert_rows(
        "Maybe Bool",
        &["(Just (True | False))", "(Just True)", "Nothing"],
        &["unreachable 2"],
    );
}

#[test]
fn adr0150_i3_structural_record_patterns_are_checked() {
    let xy = "{ x :: Int, y :: Int }";
    let b = "{ b :: Bool }";
    let bc = "{ b :: Bool, c :: Bool }";
    for (ty, rows, expected) in [
        (xy, &["{ x = 1, y = 2 }"][..], &["missing _"][..]),
        (b, &["{ b = True }"], &["missing { b = False }"]),
        (bc, &["{ b = True | q }"], &["missing { b = False }"]),
        (
            "Maybe { b :: Bool }",
            &["(Just ({ b = True }))", "Nothing"],
            &["missing Just ({ b = False })"],
        ),
        (
            bc,
            &["{ b = True, c = _ }", "{ c = True, b = False }"],
            &["missing { b = False, c = False }"],
        ),
        (bc, &["{ b = True, c = _ }", "{ c = _, b = False }"], &[]),
        (xy, &["{ x = 1, y = 2 }", "_"], &[]),
        (xy, &["{ x, y }"], &[]),
        (
            xy,
            &["{ x = 1, y = 2 }", "{ x = a, y = b }", "_"],
            &["unreachable 3"],
        ),
        (
            bc,
            &["{ b = (True | False), c = True }", "{ b = False, c = _ }"],
            &["missing { b = True, c = False }"],
        ),
        (
            "{ b :: Bool } -> Bool",
            &["_ True", "{ b = True } False"],
            &["missing { b = False } False"],
        ),
        (
            "{ b :: Bool, c :: Maybe Bool }",
            &[
                "({ b = True, c = Nothing } | { b = False, c = _ })",
                "{ b = _, c = Just False }",
            ],
            &["missing { b = True, c = Just True }"],
        ),
        (
            "Maybe { b :: Bool, m :: Maybe Bool }",
            &[
                "Nothing",
                "(Just ({ b = True, m = _ }))",
                "(Just ({ b = False, m = (Nothing | Just True) }))",
            ],
            &["missing Just ({ b = False, m = Just False })"],
        ),
        (
            "{ p :: { b :: Bool }, c :: Bool }",
            &["{ p = { b = True }, c = _ }", "{ p = _, c = True }"],
            &["missing { c = False, p = { b = False } }"],
        ),
    ] {
        assert_rows(ty, rows, expected);
    }
    // An open guard chain stays one error when the record matches anything.
    let source = "f :: { x :: Int } -> Int\nf { x } | x > 1 = 1\n";
    assert_eq!(check(source, 2), ["E02107"]);
}

#[test]
fn adr0150_i5_nested_witnesses_have_parentheses() {
    assert_rows(
        "Maybe (Maybe Bool)",
        &["Nothing", "(Just Nothing)", "(Just (Just True))"],
        &["missing Just (Just False)"],
    );
    // A list or a tuple is already delimited.
    assert_rows(
        "Maybe (List Bool)",
        &["Nothing", "(Just [])", "(Just (True : _))"],
        &["missing Just (False : _)"],
    );
    assert_rows(
        "Maybe (Bool, Bool)",
        &["Nothing", "(Just (True, _))", "(Just (_, True))"],
        &["missing Just (False, False)"],
    );
}

#[test]
fn adr0150_i6_mixed_columns_do_not_panic() {
    let record = "{ b = False }";
    for other in ["True", "(Just _)", "(True, _)", "1", "\"s\""] {
        for rows in [[other, record], [record, other]] {
            let source = format!(
                "f :: {{ b :: Bool }} -> Int\nf {} = 1\nf {} = 2\n",
                rows[0], rows[1]
            );
            let found = check(&source, 2);
            // For a constructor with arguments the type checker only warns.
            assert!(
                other == "(Just _)" || found.contains(&"E02101".to_owned()),
                "{found:?}\n{source}"
            );
            assert!(
                !found.iter().any(|d| d.starts_with("unreachable")),
                "{found:?}\n{source}"
            );
        }
    }
}

/// A generated type. The labels of a record are in order.
enum Ty {
    Bool,
    Maybe(Box<Ty>),
    Pair(Box<Ty>, Box<Ty>),
    Record(Vec<(&'static str, Ty)>),
}

/// A value of a generated type.
#[derive(Clone, Debug, PartialEq)]
enum Val {
    Ctor(&'static str, Vec<Val>),
    Tuple(Vec<Val>),
    Record(BTreeMap<&'static str, Val>),
}

/// xorshift64: the same cases on every run and platform.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

fn gen_type(rng: &mut Rng, depth: u32) -> Ty {
    if depth == 0 {
        return Ty::Bool;
    }
    match rng.below(6) {
        0 => Ty::Bool,
        1 | 2 => Ty::Maybe(Box::new(gen_type(rng, depth - 1))),
        3 => Ty::Pair(
            Box::new(gen_type(rng, depth - 1)),
            Box::new(gen_type(rng, depth - 1)),
        ),
        _ => {
            let len = 1 + usize::from(rng.below(2) == 1);
            Ty::Record(
                ["b", "c"][..len]
                    .iter()
                    .map(|label| (*label, gen_type(rng, depth - 1)))
                    .collect(),
            )
        }
    }
}

fn count(ty: &Ty) -> usize {
    match ty {
        Ty::Bool => 2,
        Ty::Maybe(a) => 1 + count(a),
        Ty::Pair(a, b) => count(a).saturating_mul(count(b)),
        Ty::Record(fields) => fields
            .iter()
            .fold(1, |n, (_, t)| n.saturating_mul(count(t))),
    }
}

fn values(ty: &Ty) -> Vec<Val> {
    match ty {
        Ty::Bool => vec![Val::Ctor("False", vec![]), Val::Ctor("True", vec![])],
        Ty::Maybe(a) => std::iter::once(Val::Ctor("Nothing", vec![]))
            .chain(values(a).into_iter().map(|v| Val::Ctor("Just", vec![v])))
            .collect(),
        Ty::Pair(a, b) => {
            let right = values(b);
            values(a)
                .iter()
                .flat_map(|x| {
                    right
                        .iter()
                        .map(|y| Val::Tuple(vec![x.clone(), y.clone()]))
                        .collect::<Vec<_>>()
                })
                .collect()
        }
        Ty::Record(fields) => fields
            .iter()
            .fold(vec![BTreeMap::new()], |acc, (label, t)| {
                let field = values(t);
                acc.iter()
                    .flat_map(|record| {
                        field
                            .iter()
                            .map(|v| {
                                let mut record = record.clone();
                                record.insert(*label, v.clone());
                                record
                            })
                            .collect::<Vec<_>>()
                    })
                    .collect()
            })
            .into_iter()
            .map(Val::Record)
            .collect(),
    }
}

/// The source of a pattern of type `ty`, delimited so that it can be an argument.
fn gen_pattern(rng: &mut Rng, ty: &Ty, or_depth: u32) -> String {
    if rng.below(5) == 0 {
        return "_".to_owned();
    }
    if or_depth > 0 && rng.below(4) == 0 {
        let left = gen_pattern(rng, ty, or_depth - 1);
        let right = gen_pattern(rng, ty, or_depth - 1);
        return format!("({left} | {right})");
    }
    match ty {
        Ty::Bool => ["True", "False"][usize::from(rng.below(2) == 1)].to_owned(),
        Ty::Maybe(_) if rng.below(3) == 0 => "Nothing".to_owned(),
        Ty::Maybe(a) => format!("(Just {})", gen_pattern(rng, a, or_depth)),
        Ty::Pair(a, b) => {
            let left = gen_pattern(rng, a, or_depth);
            let right = gen_pattern(rng, b, or_depth);
            format!("({left}, {right})")
        }
        Ty::Record(fields) => {
            let mut fields: Vec<_> = fields.iter().collect();
            if rng.below(2) == 0 {
                fields.reverse();
            }
            let rest = if fields.len() > 1 && rng.below(3) == 0 {
                fields.pop();
                " | rest"
            } else {
                ""
            };
            let fields: Vec<String> = fields
                .into_iter()
                .map(|(label, t)| format!("{label} = {}", gen_pattern(rng, t, or_depth)))
                .collect();
            format!("({{ {}{rest} }})", fields.join(", "))
        }
    }
}

/// The reference: does the pattern match the value?
fn matches(pat: &NormPat, value: &Val) -> bool {
    match (pat, value) {
        (NormPat::Wildcard, _) => true,
        (NormPat::Or(alts), v) => alts.iter().any(|p| matches(p, v)),
        (
            NormPat::Ctor {
                head: PatHead::Ctor(name),
                args,
            },
            Val::Ctor(ctor, fields),
        ) => name == ctor && args.iter().zip(fields).all(|(p, v)| matches(p, v)),
        (
            NormPat::Ctor {
                head: PatHead::Tuple(_),
                args,
            },
            Val::Tuple(fields),
        ) => args.iter().zip(fields).all(|(p, v)| matches(p, v)),
        (NormPat::Record(pats), Val::Record(fields)) => pats
            .iter()
            .all(|(label, p)| matches(p, &fields[label.as_str()])),
        _ => panic!("ill-typed case: {pat:?} against {value:?}"),
    }
}

type Equations<'a> = BTreeMap<&'a str, Vec<(&'a FunEq, ByteRange)>>;

fn parse(source: &str) -> Module {
    let mut bag = DiagnosticBag::new();
    parse_module("generated.emet", source, &mut bag)
        .unwrap_or_else(|| panic!("parse: {:?}\n{source}", bag.resolve()))
}

fn equations(module: &Module) -> Equations<'_> {
    let mut out = Equations::new();
    for decl in &module.decls {
        if let Decl::FunEq(eq) = &decl.node {
            out.entry(eq.name.as_str())
                .or_default()
                .push((eq, decl.span));
        }
    }
    out
}

struct Case {
    name: String,
    source: String,
    values: Vec<Val>,
}

/// One type and one to five equations over it.
fn gen_case(rng: &mut Rng, index: usize) -> Case {
    let ty = loop {
        let ty = gen_type(rng, 3);
        if count(&ty) <= 400 {
            break ty;
        }
    };
    let name = format!("f{index}");
    let source = (0..=rng.below(5))
        .map(|_| format!("{name} {} = 1\n", gen_pattern(rng, &ty, 2)))
        .collect();
    Case {
        name,
        source,
        values: values(&ty),
    }
}

/// The witness matches a value, and no equation matches any value it matches.
fn assert_witness(witness: &NormPat, case: &Case, missing: &[&Val], label: &str) {
    let hits: Vec<&Val> = case.values.iter().filter(|v| matches(witness, v)).collect();
    assert!(
        !hits.is_empty() && hits.iter().all(|v| missing.contains(v)),
        "{label}: {witness:?}\n{}",
        case.source
    );
}

#[test]
fn adr0150_i5_generated_patterns_agree_with_enumeration() {
    const BATCHES: usize = 50;
    const BATCH: usize = 200;
    let env = PatternEnv::from_module(&parse("k :: Int\nk = 1\n"));
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let (mut both, mut rest, mut exhaustive, mut unreachable, mut witnesses) = (0, 0, 0, 0, 0);

    for _ in 0..BATCHES {
        let cases: Vec<Case> = (0..BATCH).map(|i| gen_case(&mut rng, i)).collect();
        let source: String = cases.iter().map(|c| c.source.as_str()).collect();
        let module = parse(&source);
        let groups = equations(&module);
        // The witness texts, read back as the patterns of one more module.
        let mut texts: Vec<(&Case, Vec<&Val>, String)> = Vec::new();

        for case in &cases {
            let group = &groups[case.name.as_str()];
            let without_rest = case.source.replace(" | rest", "");
            both += usize::from(without_rest.contains('{') && without_rest.contains(" | "));
            rest += usize::from(without_rest != case.source);
            let rows: Vec<Vec<NormPat>> = group
                .iter()
                .map(|(eq, _)| vec![NormPat::from_ast(&eq.params[0].node, &env)])
                .collect();

            for (i, row) in rows.iter().enumerate() {
                let reachable = case
                    .values
                    .iter()
                    .any(|v| matches(&row[0], v) && !rows[..i].iter().any(|r| matches(&r[0], v)));
                unreachable += usize::from(!reachable);
                assert_eq!(
                    is_useful(&rows[..i], row, &[None], &env),
                    reachable,
                    "row {i}\n{}",
                    case.source
                );
            }

            let missing: Vec<&Val> = case
                .values
                .iter()
                .filter(|v| !rows.iter().any(|r| matches(&r[0], v)))
                .collect();
            exhaustive += usize::from(missing.is_empty());
            let witness = find_missing_witness(&rows, 1, &[None], &env);
            assert_eq!(witness.is_none(), missing.is_empty(), "{}", case.source);
            if let Some(witness) = witness {
                assert_witness(&witness[0], case, &missing, "witness");
            }

            let mut bag = DiagnosticBag::new();
            check_fun_equations("generated.emet", &source, group, None, &env, &mut bag);
            let text = bag.resolve().iter().find_map(|d| {
                let (_, text) = d.message().split_once("missing case `")?;
                Some(text.trim_end_matches('`').to_owned())
            });
            assert_eq!(text.is_none(), missing.is_empty(), "{}", case.source);
            if let Some(text) = text {
                texts.push((case, missing, text));
            }
        }

        let source: String = texts
            .iter()
            .enumerate()
            .map(|(i, (_, _, text))| format!("w{i} ({text}) = 1\n"))
            .collect();
        let module = parse(&source);
        let groups = equations(&module);
        for (i, (case, missing, text)) in texts.iter().enumerate() {
            let (eq, _) = groups[format!("w{i}").as_str()][0];
            let witness = NormPat::from_ast(&eq.params[0].node, &env);
            assert_witness(&witness, case, missing, text);
        }
        witnesses += texts.len();
    }

    for (what, n) in [
        ("or-pattern with a record", both),
        ("`| rest`", rest),
        ("exhaustive", exhaustive),
        ("unreachable", unreachable),
        ("witness", witnesses),
    ] {
        assert!(n >= 500, "too few cases with {what}: {n}");
    }
}
