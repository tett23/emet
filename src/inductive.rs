use crate::diagnostic::Span;

mod extract;
mod kernel;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Term {
    Bound(usize),
    Zero,
    Succ(Box<Term>),
    Call(String, Vec<Term>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Formula {
    Eq(Term, Term),
    Imp(Box<Formula>, Box<Formula>),
    Forall(Box<Formula>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Definition {
    id: String,
    arity: usize,
    zero: Term,
    step: Term,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Rule {
    Hyp(usize),
    Refl,
    Symm,
    Trans,
    Cong,
    Unfold,
    ImpI,
    ImpE,
    AllI,
    AllE(Term),
    Induct,
    Hole,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Proof {
    goal: Formula,
    rule: Rule,
    children: Vec<Proof>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Request {
    model: Vec<Definition>,
    claim: Formula,
    proof: Proof,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CheckResult {
    ModelChecked(Box<Request>),
    Incomplete(Vec<Vec<usize>>),
    Invalid(Vec<usize>, &'static str),
    Unsupported(Span),
}

fn check_source(
    file: &str,
    source: &str,
    functions: &[&str],
    claim: Formula,
    proof: Proof,
) -> CheckResult {
    match extract::model(file, source, functions) {
        Ok(model) => kernel::verify(Request {
            model,
            claim,
            proof,
        }),
        Err(span) => CheckResult::Unsupported(span),
    }
}

mod tests;
