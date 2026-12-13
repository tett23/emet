use super::{CheckResult, Definition, Formula, Proof, Request, Rule, Term};

type Path = Vec<usize>;
type Violation = (Path, &'static str);

impl Term {
    fn rewrite(&self, bound: &impl Fn(usize) -> Self) -> Self {
        match self {
            Self::Bound(index) => bound(*index),
            Self::Zero => Self::Zero,
            Self::Succ(inner) => Self::Succ(Box::new(inner.rewrite(bound))),
            Self::Call(id, args) => Self::Call(
                id.clone(),
                args.iter().map(|arg| arg.rewrite(bound)).collect(),
            ),
        }
    }

    fn shift(&self, distance: usize) -> Self {
        self.rewrite(&|index| Self::Bound(index + distance))
    }

    fn in_scope(&self, depth: usize, model: &[Definition]) -> bool {
        match self {
            Self::Bound(index) => *index < depth,
            Self::Zero => true,
            Self::Succ(inner) => inner.in_scope(depth, model),
            Self::Call(id, args) => {
                definition(model, id).is_some_and(|def| def.arity == args.len())
                    && args.iter().all(|arg| arg.in_scope(depth, model))
            }
        }
    }
}

impl Formula {
    fn rewrite(&self, depth: usize, bound: &impl Fn(usize, usize) -> Term) -> Self {
        match self {
            Self::Eq(lhs, rhs) => {
                let at_depth = |index| bound(depth, index);
                Self::Eq(lhs.rewrite(&at_depth), rhs.rewrite(&at_depth))
            }
            Self::Imp(left, right) => Self::Imp(
                Box::new(left.rewrite(depth, bound)),
                Box::new(right.rewrite(depth, bound)),
            ),
            Self::Forall(body) => Self::Forall(Box::new(body.rewrite(depth + 1, bound))),
        }
    }

    fn in_scope(&self, depth: usize, model: &[Definition]) -> bool {
        match self {
            Self::Eq(lhs, rhs) => lhs.in_scope(depth, model) && rhs.in_scope(depth, model),
            Self::Imp(left, right) => left.in_scope(depth, model) && right.in_scope(depth, model),
            Self::Forall(body) => body.in_scope(depth + 1, model),
        }
    }

    fn lift(&self) -> Self {
        self.rewrite(0, &|depth, index| {
            Term::Bound(index + usize::from(index >= depth))
        })
    }

    // Instantiate the innermost binder. A variable in the replacement is free
    // relative to any binders inside the body, so shift it by the depth visited.
    fn instantiate(&self, term: &Term) -> Self {
        self.rewrite(0, &|depth, index| match index.cmp(&depth) {
            std::cmp::Ordering::Less => Term::Bound(index),
            std::cmp::Ordering::Equal => term.shift(depth),
            std::cmp::Ordering::Greater => Term::Bound(index - 1),
        })
    }

    fn successor_instance(&self) -> Self {
        // Keep the induction variable in scope and replace its occurrences
        // with the successor of that same variable.
        self.rewrite(0, &|depth, index| {
            let bound = Term::Bound(index);
            if index == depth {
                Term::Succ(Box::new(bound))
            } else {
                bound
            }
        })
    }
}

fn definition<'a>(model: &'a [Definition], id: &str) -> Option<&'a Definition> {
    model.iter().find(|def| def.id == id)
}

fn equation(term: &Term, model: &[Definition]) -> Option<Term> {
    let Term::Call(id, args) = term else {
        return None;
    };
    let def = definition(model, id)?;
    let (first, rest) = args.split_first()?;
    match first {
        Term::Zero => Some(def.zero.rewrite(&|index| rest[index].clone())),
        Term::Succ(previous) => Some(def.step.rewrite(&|index| {
            if index == 0 {
                previous.as_ref().clone()
            } else {
                rest[index - 1].clone()
            }
        })),
        Term::Bound(_) | Term::Call(..) => None,
    }
}

fn congruence(lhs: &Term, rhs: &Term, children: &[Proof]) -> bool {
    let (left, right) = match (lhs, rhs) {
        (Term::Succ(left), Term::Succ(right)) => (
            std::slice::from_ref(left.as_ref()),
            std::slice::from_ref(right.as_ref()),
        ),
        (Term::Call(id, left), Term::Call(other, right)) if id == other => {
            (left.as_slice(), right.as_slice())
        }
        _ => return false,
    };
    left.len() == right.len()
        && left.len() == children.len()
        && left.iter().zip(right).zip(children).all(|((left, right), child)| {
            matches!(&child.goal, Formula::Eq(lhs, rhs) if lhs == left && rhs == right)
        })
}

pub(super) fn verify(request: Request) -> CheckResult {
    if request.proof.goal != request.claim {
        return CheckResult::Invalid(vec![], "root conclusion differs from requested claim");
    }
    let mut checker = Checker {
        model: &request.model,
        holes: Vec::new(),
        path: Vec::new(),
    };
    match checker.check(&request.proof, 0, &[]) {
        Ok(()) if checker.holes.is_empty() => CheckResult::ModelChecked(Box::new(request)),
        Ok(()) => CheckResult::Incomplete(checker.holes),
        Err((path, reason)) => CheckResult::Invalid(path, reason),
    }
}

struct Checker<'model> {
    model: &'model [Definition],
    holes: Vec<Path>,
    path: Path,
}

impl Checker<'_> {
    fn check(
        &mut self,
        proof: &Proof,
        depth: usize,
        assumptions: &[Formula],
    ) -> Result<(), Violation> {
        use Formula::{Eq, Forall, Imp};
        use Rule::*;

        let Proof {
            goal,
            rule,
            children,
        } = proof;
        if !goal.in_scope(depth, self.model) {
            return Err((
                self.path.clone(),
                "out-of-scope variable or invalid function call",
            ));
        }

        match (rule, goal, children.as_slice()) {
            (Hole, _, []) => {
                self.holes.push(self.path.clone());
                Ok(())
            }
            (Hyp(index), _, []) if assumptions.iter().rev().nth(*index) == Some(goal) => Ok(()),
            (Refl, Eq(left, right), []) if left == right => Ok(()),
            (Unfold, Eq(left, right), []) if equation(left, self.model).as_ref() == Some(right) => {
                Ok(())
            }
            (Symm, Eq(left, right), [child]) if child.goal == Eq(right.clone(), left.clone()) => {
                self.child(0, child, depth, assumptions)
            }
            (Trans, Eq(left, right), [first, second])
                if matches!((&first.goal, &second.goal),
                    (Eq(start, middle), Eq(through, end))
                        if start == left && middle == through && end == right) =>
            {
                self.child(0, first, depth, assumptions)?;
                self.child(1, second, depth, assumptions)
            }
            (Cong, Eq(left, right), children) if congruence(left, right, children) => {
                for (index, child) in children.iter().enumerate() {
                    self.child(index, child, depth, assumptions)?;
                }
                Ok(())
            }
            (ImpI, Imp(premise, conclusion), [child]) if &child.goal == conclusion.as_ref() => {
                let mut extended = assumptions.to_vec();
                extended.push(premise.as_ref().clone());
                self.child(0, child, depth, &extended)
            }
            (ImpE, _, [implication, premise])
                if matches!(&implication.goal, Imp(left, right)
                    if left.as_ref() == &premise.goal && right.as_ref() == goal) =>
            {
                self.child(0, implication, depth, assumptions)?;
                self.child(1, premise, depth, assumptions)
            }
            (AllI, Forall(body), [child]) if &child.goal == body.as_ref() => {
                // Introducing a fresh innermost variable changes indices of
                // open assumptions, never the variables those assumptions name.
                self.under_binder(0, child, depth, assumptions)
            }
            (AllE(term), _, [child])
                if term.in_scope(depth, self.model)
                    && matches!(&child.goal, Forall(body) if &body.instantiate(term) == goal) =>
            {
                self.child(0, child, depth, assumptions)
            }
            (Induct, Forall(body), [base, step])
                if base.goal == body.instantiate(&Term::Zero)
                    && step.goal == Imp(body.clone(), Box::new(body.successor_instance())) =>
            {
                self.child(0, base, depth, assumptions)?;
                self.under_binder(1, step, depth, assumptions)
            }
            _ => Err((
                self.path.clone(),
                "rule does not justify conclusion with these premises",
            )),
        }
    }

    fn child(
        &mut self,
        index: usize,
        child: &Proof,
        depth: usize,
        assumptions: &[Formula],
    ) -> Result<(), Violation> {
        self.path.push(index);
        let result = self.check(child, depth, assumptions);
        self.path.pop();
        result
    }

    fn under_binder(
        &mut self,
        index: usize,
        child: &Proof,
        depth: usize,
        assumptions: &[Formula],
    ) -> Result<(), Violation> {
        let lifted: Vec<_> = assumptions.iter().map(Formula::lift).collect();
        self.child(index, child, depth + 1, &lifted)
    }
}
