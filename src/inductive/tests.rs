use super::{CheckResult, Definition, Formula, Proof, Rule, Term, check_source};
use crate::diagnostic::Span;

const NAT: &str = "data Natural = Z | S Natural\n";
const ADD: &str = "data Natural = Z | S Natural
add :: Natural -> Natural -> Natural
add Z y = y
add (S n) y = S (add n y)
";

fn add(a: Term, b: Term) -> Term {
    Term::Call("add".into(), vec![a, b])
}

fn succ(term: Term) -> Term {
    Term::Succ(Box::new(term))
}

fn imp(left: Formula, right: Formula) -> Formula {
    Formula::Imp(Box::new(left), Box::new(right))
}

fn all(body: Formula) -> Formula {
    Formula::Forall(Box::new(body))
}

fn proof(goal: Formula, rule: Rule, children: Vec<Proof>) -> Proof {
    Proof {
        goal,
        rule,
        children,
    }
}

fn leaf(goal: Formula, rule: Rule) -> Proof {
    proof(goal, rule, vec![])
}

fn add_proof() -> Proof {
    use Formula::Eq;
    use Term::{Bound, Zero};

    let n = Bound(0);
    let sn = succ(n.clone());
    let add_n = add(n.clone(), Zero);
    let premise = Eq(add_n.clone(), n.clone());
    let base_goal = Eq(add(Zero, Zero), Zero);
    let successor_goal = Eq(add(sn.clone(), Zero), sn.clone());
    let unfolded = succ(add_n);
    let base = leaf(base_goal, Rule::Unfold);
    let step = proof(
        imp(premise.clone(), successor_goal.clone()),
        Rule::ImpI,
        vec![proof(
            successor_goal,
            Rule::Trans,
            vec![
                leaf(Eq(add(sn.clone(), Zero), unfolded.clone()), Rule::Unfold),
                proof(
                    Eq(unfolded, sn),
                    Rule::Cong,
                    vec![leaf(premise.clone(), Rule::Hyp(0))],
                ),
            ],
        )],
    );
    proof(all(premise), Rule::Induct, vec![base, step])
}

fn run(source: &str, functions: &[&str], tree: Proof) -> CheckResult {
    check_source("contracts.emet", source, functions, tree.goal.clone(), tree)
}

fn invalid(result: CheckResult, expected: &[usize]) {
    assert!(
        matches!(&result, CheckResult::Invalid(path, _) if path == expected),
        "{result:?}"
    );
}

#[test]
fn adr0048_i1_induction() {
    let original = add_proof();
    for index in 0..2 {
        let mut missing = original.clone();
        missing.children.remove(index);
        invalid(run(ADD, &["add"], missing), &[]);
    }
    let mut swapped = original.clone();
    swapped.children.swap(0, 1);
    invalid(run(ADD, &["add"], swapped), &[]);
    let mut wrong_variable = original;
    let Formula::Imp(_, successor) = &mut wrong_variable.children[1].goal else {
        unreachable!()
    };
    **successor = Formula::Eq(add(succ(Term::Bound(1)), Term::Zero), succ(Term::Bound(1)));
    invalid(run(ADD, &["add"], wrong_variable), &[]);
}

#[test]
fn adr0048_i2_scope() {
    use Formula::Eq;
    use Term::{Bound, Zero};

    // Under x, prove forall y z. y = x -> y = x, then instantiate y with x.
    // Inside the remaining quantifier, x is Bound(1), not Bound(0).
    let hypothesis = Eq(Bound(1), Bound(2));
    let under_xyz = imp(hypothesis.clone(), hypothesis.clone());
    let generalization = proof(
        all(all(under_xyz.clone())),
        Rule::AllI,
        vec![proof(
            all(under_xyz.clone()),
            Rule::AllI,
            vec![proof(
                under_xyz,
                Rule::ImpI,
                vec![leaf(hypothesis, Rule::Hyp(0))],
            )],
        )],
    );
    let xx = Eq(Bound(1), Bound(1));
    let after_substitution = all(imp(xx.clone(), xx));
    let tree = proof(
        all(after_substitution.clone()),
        Rule::AllI,
        vec![proof(
            after_substitution,
            Rule::AllE(Bound(0)),
            vec![generalization.clone()],
        )],
    );
    assert!(matches!(run("", &[], tree), CheckResult::ModelChecked(_)));

    let captured = all(imp(Eq(Bound(0), Bound(1)), Eq(Bound(0), Bound(1))));
    let wrong = proof(
        all(captured.clone()),
        Rule::AllI,
        vec![proof(captured, Rule::AllE(Bound(0)), vec![generalization])],
    );
    invalid(run("", &[], wrong), &[0]);

    let mut escaped = add_proof();
    escaped.children[0].rule = Rule::Hyp(0);
    invalid(run(ADD, &["add"], escaped), &[0]);

    // From the outer assumption x = 0 we cannot generalize y = 0.
    let given = Eq(Bound(0), Zero);
    let arbitrary = all(given.clone());
    let wrong_generalization = proof(
        all(imp(given.clone(), arbitrary.clone())),
        Rule::AllI,
        vec![proof(
            imp(given.clone(), arbitrary.clone()),
            Rule::ImpI,
            vec![proof(
                arbitrary,
                Rule::AllI,
                vec![leaf(given, Rule::Hyp(0))],
            )],
        )],
    );
    invalid(run("", &[], wrong_generalization), &[0, 0, 0]);
}

#[test]
fn adr0048_i3_partial() {
    let mut unfinished = add_proof();
    unfinished.children[1] = leaf(unfinished.children[1].goal.clone(), Rule::Hole);
    assert_eq!(
        run(ADD, &["add"], unfinished.clone()),
        CheckResult::Incomplete(vec![vec![1]])
    );
    let mut invalid_after_hole = add_proof();
    invalid_after_hole.children[0].rule = Rule::Hole;
    invalid_after_hole.children[1].children[0].children[1].children[0].rule = Rule::Hyp(1);
    invalid(run(ADD, &["add"], invalid_after_hole), &[1, 0, 1, 0]);
    let mut two_holes = unfinished.clone();
    two_holes.children[0].rule = Rule::Hole;
    assert_eq!(
        run(ADD, &["add"], two_holes),
        CheckResult::Incomplete(vec![vec![0], vec![1]])
    );

    let unchanged = ADD.replace("add n y", "add (S n) y");
    let changed_second = ADD.replace("add n y", "add n (S y)");
    let recurse_at_zero = ADD.replace("add Z y = y", "add Z y = add Z y");
    let assume = ADD.replace("add Z y = y", "add Z y = assume True in y");
    let undefined = ADD.replace("add n y", "missing n y");
    let mutual = format!(
        "{NAT}a :: Natural -> Natural\na Z = Z\na (S n) = b n\nb :: Natural -> Natural\nb Z = Z\nb (S n) = a n\n"
    );
    let effects = format!(
        "{NAT}effect Next {{\nnext :: Natural -> Natural\n}}\nf :: Natural -> <Next> Natural\nf Z = perform Next.next Z\nf (S n) = n\n"
    );
    let machine = "f :: Int64 -> Int64\nf 0 = 0\nf n = n + 1\n";
    for (source, functions, rejected_text) in [
        (unchanged.as_str(), &["add"][..], "add (S n) y"),
        (changed_second.as_str(), &["add"][..], "add n (S y)"),
        (recurse_at_zero.as_str(), &["add"][..], "add Z y"),
        (assume.as_str(), &["add"][..], "assume True in y"),
        (undefined.as_str(), &["add"][..], "missing"),
        (mutual.as_str(), &["a", "b"][..], "a n"),
        (effects.as_str(), &["f"][..], "<Next>"),
        (machine, &["f"][..], "Int64"),
    ] {
        let CheckResult::Unsupported(span) = run(source, functions, unfinished.clone()) else {
            panic!("expected unsupported definition in {source}")
        };
        assert!(
            span_matches(source, &span, rejected_text),
            "{span:?}, {source}"
        );
    }
}

fn span_matches(source: &str, span: &Span, needle: &str) -> bool {
    let text = &source[span.range.start..span.range.end];
    span.file == "contracts.emet"
        && !text.is_empty()
        && (text.contains(needle) || needle.contains(text))
}

#[test]
fn adr0048_a1_add() {
    let tree = add_proof();
    let result = run(ADD, &["add"], tree.clone());
    let CheckResult::ModelChecked(request) = result else {
        panic!("{result:?}")
    };
    assert_eq!(request.claim, tree.goal);
    assert_eq!(
        request.model,
        vec![Definition {
            id: "add".into(),
            arity: 2,
            zero: Term::Bound(0),
            step: succ(add(Term::Bound(0), Term::Bound(1))),
        }]
    );

    let modified = ADD.replace("S (add n y)", "add n y");
    invalid(run(&modified, &["add"], tree), &[1, 0, 0]);
}

#[test]
fn adr0048_i2_checks_equality_and_implication_rules() {
    let zero = Formula::Eq(Term::Zero, Term::Zero);
    let tree = proof(
        zero.clone(),
        Rule::ImpE,
        vec![
            proof(
                imp(zero.clone(), zero.clone()),
                Rule::ImpI,
                vec![proof(
                    zero.clone(),
                    Rule::Symm,
                    vec![leaf(zero.clone(), Rule::Hyp(0))],
                )],
            ),
            leaf(zero.clone(), Rule::Refl),
        ],
    );
    assert!(matches!(
        run("", &[], tree.clone()),
        CheckResult::ModelChecked(_)
    ));

    let different = Formula::Eq(Term::Zero, succ(Term::Zero));
    invalid(
        check_source("contracts.emet", "", &[], different, tree),
        &[],
    );
}

#[test]
fn adr0048_i3_requires_a_natural_number_type() {
    let other_field =
        "data Natural = Z | S Bool\nf :: Natural -> Natural\nf Z = Z\nf (S flag) = S flag\n";
    let extra_ctor = "data Natural = Z | S Natural | Boundary\nf :: Natural -> Natural\nf Z = Z\nf (S n) = n\nf Boundary = Z\n";
    for source in [other_field, extra_ctor] {
        assert!(
            matches!(
                run(source, &["f"], add_proof()),
                CheckResult::Unsupported(span) if span_matches(source, &span, "Natural -> Natural")
            ),
            "{source}"
        );
    }
}

#[test]
fn adr0048_a1_add_case_branches() {
    let case_source = "data Natural = S Natural | Z
add :: Natural -> Natural -> Natural
add first y = case first of {
  S first -> S (add first y)
  Z -> y
}
";
    let tree = add_proof();
    assert_eq!(
        run(case_source, &["add"], tree.clone()),
        run(ADD, &["add"], tree)
    );
}
