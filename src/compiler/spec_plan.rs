//! The type variables that take a larger type each time a function calls itself (Emet ADR
//! 0154). A function with such a type variable has no end of copies.

use std::collections::{BTreeMap, BTreeSet};

use crate::diagnostic::ByteRange;

/// A place that gives a type variable a larger type.
#[derive(Debug, Clone)]
pub(super) struct GrowingCall {
    pub(super) module: String,
    pub(super) span: ByteRange,
    /// The type variable that the larger type has.
    pub(super) var: String,
    /// What the call uses, and the larger type.
    pub(super) message: String,
}

/// How the type that goes into a type variable follows from another type variable.
#[derive(Debug, Clone)]
pub(super) struct Flow {
    /// The place, when the type is larger than the type variable that it has.
    pub(super) grows: Option<GrowingCall>,
    /// Whether an instance that the types select later decides if this happens.
    pub(super) by_instance: bool,
}

#[derive(Debug)]
struct Edge {
    from: usize,
    to: usize,
    flow: Flow,
}

/// The ends of an edge, the module and the position of a call that grows, and whether an
/// instance decides.
type EdgeKey = (usize, usize, Option<(String, ByteRange)>, bool);

/// The type variables of the functions that are copied, and how types flow between them.
/// `F` names a function.
#[derive(Debug)]
pub(super) struct GrowthGraph<F> {
    vertices: BTreeMap<(F, String), usize>,
    edges: Vec<Edge>,
    known: BTreeSet<EdgeKey>,
    /// The type variables whose values have an operation that no dictionary has.
    undictionaried: BTreeSet<usize>,
    /// The cycles for the edges so far.
    cycles: Option<Cycles>,
}

/// For each type variable on a cycle where types grow, the edges of the cycle that grow.
#[derive(Debug, Default)]
struct Cycles {
    /// Without the flows that depend on an instance: these cycles have no end.
    growing: BTreeMap<usize, Vec<usize>>,
    /// With them: these cycles may end.
    maybe_growing: BTreeMap<usize, Vec<usize>>,
}

impl<F> Default for GrowthGraph<F> {
    fn default() -> Self {
        Self {
            vertices: BTreeMap::new(),
            edges: Vec::new(),
            known: BTreeSet::new(),
            undictionaried: BTreeSet::new(),
            cycles: None,
        }
    }
}

impl<F: Ord + Clone> GrowthGraph<F> {
    fn vertex(&mut self, function: &F, var: &str) -> usize {
        let next = self.vertices.len();
        *self
            .vertices
            .entry((function.clone(), var.to_owned()))
            .or_insert(next)
    }

    /// Adds that the type of `from` goes into `to`.
    pub(super) fn add(&mut self, from: (&F, &str), to: (&F, &str), flow: Flow) {
        let from = self.vertex(from.0, from.1);
        let to = self.vertex(to.0, to.1);
        let place = flow.grows.as_ref().map(|c| (c.module.clone(), c.span));
        if self.known.insert((from, to, place, flow.by_instance)) {
            self.edges.push(Edge { from, to, flow });
            self.cycles = None;
        }
    }

    /// Adds that `function` uses an operation on values of the type `var` that no dictionary
    /// has.
    pub(super) fn needs_type(&mut self, function: &F, var: &str) {
        let vertex = self.vertex(function, var);
        self.undictionaried.insert(vertex);
        self.cycles = None;
    }

    /// Whether the type of a type variable of `function` gets to such an operation.
    pub(super) fn reaches_type_use(&self, function: &F) -> bool {
        let mut next: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for edge in &self.edges {
            next.entry(edge.from).or_default().push(edge.to);
        }
        let mut stack: Vec<usize> = self.variables(function).into_iter().map(|v| v.1).collect();
        let mut seen: BTreeSet<usize> = stack.iter().copied().collect();
        while let Some(v) = stack.pop() {
            if self.undictionaried.contains(&v) {
                return true;
            }
            let after = next.get(&v).into_iter().flatten().copied();
            stack.extend(after.filter(|&w| seen.insert(w)));
        }
        false
    }

    fn named(&self, vertices: &BTreeSet<usize>) -> Vec<(F, String)> {
        let all = self.vertices.iter();
        all.filter(|(_, v)| vertices.contains(v))
            .map(|(key, _)| key.clone())
            .collect()
    }

    /// All type variables that grow without end.
    pub(super) fn all_growing(&mut self) -> Vec<(F, String)> {
        let vertices = self.cycles().growing.keys().copied().collect();
        self.named(&vertices)
    }

    /// The type variables on the cycles of `function` that may grow.
    pub(super) fn cycle(&mut self, function: &F) -> Vec<(F, String)> {
        let vars = self.variables(function);
        let maybe = &self.cycles().maybe_growing;
        let found: BTreeSet<_> = vars.iter().filter_map(|(_, v)| maybe.get(v)).collect();
        let vertices = maybe
            .iter()
            .filter(|(_, edges)| found.contains(edges))
            .map(|(&v, _)| v)
            .collect();
        self.named(&vertices)
    }

    fn cycles(&mut self) -> &Cycles {
        self.cycles.get_or_insert_with(|| {
            let find = |used: &dyn Fn(&Edge) -> bool| {
                let component = components(self.vertices.len(), &self.edges, used);
                let mut growing: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
                for (i, edge) in self.edges.iter().enumerate() {
                    let place = component[edge.from];
                    if used(edge) && edge.flow.grows.is_some() && place == component[edge.to] {
                        growing.entry(place).or_default().push(i);
                    }
                }
                component
                    .iter()
                    .enumerate()
                    .filter_map(|(v, place)| Some((v, growing.get(place)?.clone())))
                    .collect()
            };
            Cycles {
                growing: find(&|edge| !edge.flow.by_instance),
                maybe_growing: find(&|_| true),
            }
        })
    }

    fn variables(&self, function: &F) -> Vec<(String, usize)> {
        self.vertices
            .range((function.clone(), String::new())..)
            .take_while(|((f, _), _)| f == function)
            .map(|((_, var), &v)| (var.clone(), v))
            .collect()
    }

    fn call(&self, edge: usize) -> Option<&GrowingCall> {
        self.edges[edge].flow.grows.as_ref()
    }

    /// The first type variable of `function` that grows without end, and the place where it
    /// grows.
    pub(super) fn growing(&mut self, function: &F) -> Option<(String, GrowingCall)> {
        let vars = self.variables(function);
        let cycles = self.cycles();
        let (var, edge) = vars
            .into_iter()
            .find_map(|(var, v)| Some((var, *cycles.growing.get(&v)?.first()?)))?;
        Some((var, self.call(edge)?.clone()))
    }

    /// The places that grow on the cycles of `function`, whether or not they end.
    pub(super) fn growing_calls(&mut self, function: &F) -> Vec<GrowingCall> {
        let vars = self.variables(function);
        let cycles = self.cycles();
        let edges: BTreeSet<usize> = vars
            .iter()
            .filter_map(|(_, v)| cycles.maybe_growing.get(v))
            .flatten()
            .copied()
            .collect();
        edges
            .into_iter()
            .filter_map(|edge| self.call(edge).cloned())
            .collect()
    }
}

/// The strongly connected component of each vertex over the edges that `used` accepts. A
/// long chain of calls makes a long path, so this does not recurse.
fn components(vertices: usize, edges: &[Edge], used: &dyn Fn(&Edge) -> bool) -> Vec<usize> {
    let mut next = vec![Vec::new(); vertices];
    let mut previous = vec![Vec::new(); vertices];
    for edge in edges.iter().filter(|edge| used(edge)) {
        next[edge.from].push(edge.to);
        previous[edge.to].push(edge.from);
    }
    // The vertices in the order in which a depth-first search leaves them.
    let mut left = Vec::with_capacity(vertices);
    let mut seen = vec![false; vertices];
    for root in 0..vertices {
        if std::mem::replace(&mut seen[root], true) {
            continue;
        }
        let mut path = vec![(root, 0)];
        while let Some((v, i)) = path.last_mut() {
            if let Some(&w) = next[*v].get(*i) {
                *i += 1;
                if !std::mem::replace(&mut seen[w], true) {
                    path.push((w, 0));
                }
            } else {
                left.push(*v);
                path.pop();
            }
        }
    }
    let mut component = vec![usize::MAX; vertices];
    for &root in left.iter().rev() {
        let mut stack = vec![root];
        while let Some(v) = stack.pop() {
            if component[v] == usize::MAX {
                component[v] = root;
                stack.extend(&previous[v]);
            }
        }
    }
    component
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flow(grows: Option<usize>, by_instance: bool) -> Flow {
        Flow {
            grows: grows.map(|at| GrowingCall {
                module: String::new(),
                span: ByteRange::new(at, at + 1),
                var: String::new(),
                message: String::new(),
            }),
            by_instance,
        }
    }

    /// The functions whose `a` grows, and the numbers of growing calls on the cycles of each.
    fn growth(edges: &[(&'static str, &'static str, Flow)]) -> (Vec<&'static str>, Vec<usize>) {
        let mut graph = GrowthGraph::default();
        for (from, to, flow) in edges {
            graph.add((from, "a"), (to, "a"), flow.clone());
        }
        let names: BTreeSet<&str> = edges.iter().flat_map(|(f, t, _)| [*f, *t]).collect();
        let growing = names.iter().copied().filter(|f| graph.growing(f).is_some());
        let growing = growing.collect();
        let calls = names.iter().map(|f| graph.growing_calls(f).len()).collect();
        (growing, calls)
    }

    #[test]
    fn adr0154_i1_growth_needs_a_cycle_with_a_growing_call() {
        let same = || flow(None, false);
        let grows = |at| flow(Some(at), false);
        assert_eq!(growth(&[("f", "f", same())]), (vec![], vec![0]));
        assert_eq!(growth(&[("f", "f", grows(1))]), (vec!["f"], vec![1]));
        assert_eq!(growth(&[("f", "g", grows(1))]), (vec![], vec![0, 0]));
        // `h` only calls the cycle of `f` and `g`.
        let calls = [
            ("h", "f", grows(1)),
            ("f", "g", same()),
            ("g", "f", grows(2)),
        ];
        assert_eq!(growth(&calls), (vec!["f", "g"], vec![1, 1, 0]));
    }

    #[test]
    fn adr0154_i4_growth_through_an_instance_may_end() {
        let calls = [
            ("f", "g", flow(Some(1), false)),
            ("g", "f", flow(None, true)),
        ];
        assert_eq!(growth(&calls), (vec![], vec![1, 1]));
    }

    #[test]
    fn adr0154_i3_type_use_is_found_through_calls() {
        let mut graph = GrowthGraph::default();
        for (from, to) in [("f", "g"), ("g", "h"), ("k", "g")] {
            graph.add((&from, "a"), (&to, "a"), flow(None, false));
        }
        graph.add((&"g", "a"), (&"f", "a"), flow(Some(1), true));
        graph.needs_type(&"h", "b");
        assert!(!graph.reaches_type_use(&"k"));
        graph.needs_type(&"h", "a");
        assert!(
            ["f", "g", "h", "k"]
                .iter()
                .all(|f| graph.reaches_type_use(f))
        );
        let var = |f| (f, "a".to_owned());
        assert_eq!(graph.cycle(&"f"), vec![var("f"), var("g")]);
        assert_eq!(graph.cycle(&"k"), vec![]);
        assert_eq!(graph.all_growing(), vec![]);
    }

    #[test]
    fn adr0154_i1_long_chain_uses_no_stack() {
        let mut graph = GrowthGraph::default();
        for i in 0..200_000_u32 {
            graph.add((&i, "a"), (&(i + 1), "a"), flow(None, false));
        }
        graph.add((&200_000, "a"), (&0, "a"), flow(Some(1), false));
        assert!(graph.growing(&100_000).is_some());
    }
}
