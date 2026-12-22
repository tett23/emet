//! Non-productive cycles between 0-arity bindings (Emet ADR 0135).
//!
//! A 0-arity binding (top-level or in a `where` block) that certainly demands
//! itself before it produces a value, directly or through other 0-arity
//! bindings, can never produce a value. The check builds a graph whose edge
//! `a -> b` means that evaluating the right-hand side of `a` to WHNF always
//! demands `b`, and reports each strongly connected component with a cycle as
//! `E02126`. Only the strict positions of ADR 0135 make edges, so the check
//! never rejects a binding that could produce a value.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use super::TypeEnv;

use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, RelatedSpan, Span};
use crate::syntax::{
    BinOp, Decl, EqBody, Expr, FunEq, GuardCond, Module, Pattern, Spanned, TypeExpr, WhereItem,
    declared_lazy_params,
};

/// A 0-arity binding, a node of the graph.
struct Node {
    name: String,
    name_range: ByteRange,
}

/// A constructor field that an edge passes through, for the `lazy` hint.
#[derive(Clone, Copy)]
struct Field {
    ctor: ByteRange,
    field: ByteRange,
    /// The field is an argument of a constructor application, so the hint
    /// writes `(lazy b)`.
    argument: bool,
}

/// `from -> to`: evaluating `from` certainly demands `to` at `at`.
#[derive(Clone, Copy)]
struct Edge {
    to: usize,
    at: ByteRange,
    field: Option<Field>,
}

/// What a name in scope refers to.
#[derive(Clone)]
enum Binding {
    Node(usize),
    /// A function; `true` marks the parameters declared `lazy`.
    Fun(Vec<bool>),
    /// A parameter or another value that is not a node.
    Opaque,
}

type Frame = BTreeMap<String, Binding>;

/// The calls of Haskell functions, whose arguments are deferred (Emet ADR 0142).
#[derive(Clone, Copy)]
struct HaskellCalls<'a> {
    env: &'a TypeEnv,
    /// The arguments that may have an effect, which are evaluated before the call.
    eager_args: &'a BTreeSet<ByteRange>,
}

impl HaskellCalls<'_> {
    /// Whether the application of `head` defers its argument `arg` at the position `index`.
    fn defers(self, head: &Expr, scopes: &[Frame], index: usize, arg: &Spanned<Expr>) -> bool {
        let is_deferred_position = match head {
            Expr::Var(name) => {
                lookup(scopes, name).is_none() && self.env.haskell_refs.contains_key(name)
            }
            Expr::Con(name) => self
                .env
                .haskell_ctors
                .get(name)
                .is_some_and(|strict| !strict.get(index).copied().unwrap_or(false)),
            Expr::Qualified(_) | Expr::FieldAccess { .. } => {
                self.env.names_haskell_function(head).is_some()
            }
            _ => false,
        };
        is_deferred_position && !self.eager_args.contains(&arg.span)
    }
}

struct Graph<'a> {
    haskell: HaskellCalls<'a>,
    nodes: Vec<Node>,
    edges: Vec<Vec<Edge>>,
}

/// Reports every non-productive cycle between the 0-arity bindings of `module`.
pub(super) fn check_non_productive_cycles(
    file: &str,
    source: &str,
    module: &Module,
    env: &TypeEnv,
    eager_args: &BTreeSet<ByteRange>,
    bag: &mut DiagnosticBag,
) {
    let mut graph = Graph {
        haskell: HaskellCalls { env, eager_args },
        nodes: Vec::new(),
        edges: Vec::new(),
    };
    let top_items: Vec<(&FunEq, ByteRange)> = module
        .decls
        .iter()
        .filter_map(|d| match &d.node {
            Decl::FunEq(eq) => Some((eq, d.span)),
            _ => None,
        })
        .collect();
    let top_sigs: Vec<(&str, &TypeExpr)> = module
        .decls
        .iter()
        .filter_map(|d| match &d.node {
            Decl::TypeSig { name, ty, .. } => Some((name.as_str(), &ty.node)),
            _ => None,
        })
        .collect();
    let (top, owners) = bind_frame(&mut graph, source, &top_items, &top_sigs);
    let scopes = vec![top];
    for ((eq, _), owner) in top_items.iter().zip(owners) {
        visit_eq(&mut graph, source, eq, &scopes, owner);
    }
    for comp in strongly_connected(&graph) {
        if let Some(diag) = cycle_diagnostic(&graph, file, source, &comp) {
            bag.push(diag);
        }
    }
}

/// Binds the equations of one scope. Returns the frame and, per equation, the
/// node it defines (only the first equation of a 0-arity name defines one).
/// `sigs` are the top-level signatures, which can declare `lazy` parameters.
fn bind_frame(
    graph: &mut Graph<'_>,
    source: &str,
    items: &[(&FunEq, ByteRange)],
    sigs: &[(&str, &TypeExpr)],
) -> (Frame, Vec<Option<usize>>) {
    let mut frame = Frame::new();
    let owners = items
        .iter()
        .map(|(eq, span)| {
            if frame.contains_key(&eq.name) {
                return None;
            }
            if eq.params.is_empty() {
                let id = graph.nodes.len();
                graph.nodes.push(Node {
                    name: eq.name.clone(),
                    name_range: name_range(source, *span, &eq.name),
                });
                graph.edges.push(Vec::new());
                frame.insert(eq.name.clone(), Binding::Node(id));
                Some(id)
            } else {
                let eqs = items.iter().map(|(e, _)| *e).filter(|e| e.name == eq.name);
                let sig = sigs.iter().find(|(n, _)| *n == eq.name).map(|(_, ty)| *ty);
                frame.insert(
                    eq.name.clone(),
                    Binding::Fun(declared_lazy_params(eqs, sig)),
                );
                None
            }
        })
        .collect();
    (frame, owners)
}

/// Records the edges of `owner` (when `eq` defines a node) and visits the
/// `where` bindings of `eq`.
fn visit_eq(
    graph: &mut Graph<'_>,
    source: &str,
    eq: &FunEq,
    outer: &[Frame],
    owner: Option<usize>,
) {
    let params: Frame = eq
        .params
        .iter()
        .flat_map(|p| pattern_vars(&p.node))
        .map(|name| (name, Binding::Opaque))
        .collect();
    let where_items: Vec<(&FunEq, ByteRange)> = eq
        .where_clauses
        .iter()
        .flat_map(|wc| wc.node.iter())
        .filter_map(|item| match &item.node {
            WhereItem::Eq(weq) => Some((weq, item.span)),
            WhereItem::Sig { .. } => None,
        })
        .collect();
    // A `lazy T` in the signature of a `where` function does not defer the
    // argument, so it makes no exception here (Emet ADR 0137).
    let (where_frame, owners) = bind_frame(graph, source, &where_items, &[]);
    let scopes: Vec<Frame> = outer.iter().cloned().chain([params, where_frame]).collect();
    if let Some(id) = owner {
        let mut out = Vec::new();
        strict_body(&eq.body, graph.haskell, &scopes, &mut out);
        graph.edges[id].extend(out);
    }
    for ((weq, _), owner) in where_items.iter().zip(owners) {
        visit_eq(graph, source, weq, &scopes, owner);
    }
}

fn pattern_vars(pat: &Pattern) -> Vec<String> {
    match pat {
        Pattern::Var(v) => vec![v.clone()],
        Pattern::Lazy(inner) => pattern_vars(&inner.node),
        Pattern::Tuple(items) | Pattern::List(items) | Pattern::Or(items) => {
            items.iter().flat_map(|p| pattern_vars(&p.node)).collect()
        }
        Pattern::Cons(h, t) => pattern_vars(&h.node)
            .into_iter()
            .chain(pattern_vars(&t.node))
            .collect(),
        Pattern::Con { args, .. } => args.iter().flat_map(|p| pattern_vars(&p.node)).collect(),
        Pattern::Record { fields, .. } => fields
            .iter()
            .flat_map(|(_, p)| pattern_vars(&p.node))
            .collect(),
        Pattern::AnonRecord { fields, rest } => fields
            .iter()
            .flat_map(|(_, p)| pattern_vars(&p.node))
            .chain(rest.clone())
            .collect(),
        _ => Vec::new(),
    }
}

fn lookup<'a>(scopes: &'a [Frame], name: &str) -> Option<&'a Binding> {
    scopes.iter().rev().find_map(|f| f.get(name))
}

/// The strict positions of a right-hand side: the whole expression, the
/// condition of the first guard, or the scrutinee of `with`.
fn strict_body(body: &EqBody, haskell: HaskellCalls<'_>, scopes: &[Frame], out: &mut Vec<Edge>) {
    match body {
        EqBody::Simple(expr) => strict(expr, haskell, scopes, None, out),
        EqBody::Guarded(branches) => {
            if let Some(GuardCond::Expr(cond)) = branches.first().map(|b| &b.node.cond.node) {
                strict(cond, haskell, scopes, None, out);
            }
        }
        EqBody::With { scrutinee, .. } => strict(scrutinee, haskell, scopes, None, out),
    }
}

/// Collects the references to nodes in the strict positions of `expr`.
/// `field` is the innermost constructor field that contains `expr`.
fn strict(
    expr: &Spanned<Expr>,
    haskell: HaskellCalls<'_>,
    scopes: &[Frame],
    field: Option<Field>,
    out: &mut Vec<Edge>,
) {
    let as_field = |inner: &Spanned<Expr>| {
        Some(Field {
            ctor: expr.span,
            field: inner.span,
            argument: false,
        })
    };
    match &expr.node {
        Expr::Var(name) => {
            if let Some(Binding::Node(to)) = lookup(scopes, name) {
                out.push(Edge {
                    to: *to,
                    at: expr.span,
                    field,
                });
            }
        }
        Expr::App(..) => {
            let (head, args) = spine(expr);
            strict(head, haskell, scopes, field, out);
            let lazy = match &head.node {
                Expr::Var(name) => match lookup(scopes, name) {
                    Some(Binding::Fun(lazy)) => lazy.clone(),
                    _ => Vec::new(),
                },
                _ => Vec::new(),
            };
            let is_ctor = matches!(head.node, Expr::Con(_));
            for (i, arg) in args.into_iter().enumerate() {
                if lazy.get(i).copied().unwrap_or(false)
                    || haskell.defers(&head.node, scopes, i, arg)
                {
                    continue;
                }
                let ctx = if is_ctor {
                    Some(Field {
                        ctor: expr.span,
                        field: arg.span,
                        argument: true,
                    })
                } else {
                    field
                };
                strict(arg, haskell, scopes, ctx, out);
            }
        }
        Expr::BinOp { op, lhs, rhs } => match op {
            BinOp::And | BinOp::Or => strict(lhs, haskell, scopes, field, out),
            BinOp::Cons => {
                strict(lhs, haskell, scopes, as_field(lhs), out);
                strict(rhs, haskell, scopes, as_field(rhs), out);
            }
            _ => {
                strict(lhs, haskell, scopes, field, out);
                strict(rhs, haskell, scopes, field, out);
            }
        },
        Expr::Ternary { cond, .. } => strict(cond, haskell, scopes, field, out),
        Expr::Case { scrutinee, .. } => strict(scrutinee, haskell, scopes, field, out),
        Expr::Tuple(items) | Expr::List(items) => {
            for item in items {
                strict(item, haskell, scopes, as_field(item), out);
            }
        }
        Expr::Record { name, .. } if haskell.env.haskell_ctors.contains_key(name) => {}
        Expr::Record { fields, .. } | Expr::AnonRecord { fields } => {
            for (_, value) in fields {
                strict(value, haskell, scopes, as_field(value), out);
            }
        }
        Expr::RecordUpdate { base, ops } => {
            strict(base, haskell, scopes, field, out);
            for op in ops {
                strict(&op.value, haskell, scopes, as_field(&op.value), out);
            }
        }
        Expr::FieldAccess { target, .. } => strict(target, haskell, scopes, field, out),
        Expr::Neg(inner) => strict(inner, haskell, scopes, field, out),
        Expr::Assume { body, .. } => strict(body, haskell, scopes, field, out),
        Expr::Perform { args, .. } => {
            for arg in args {
                strict(arg, haskell, scopes, field, out);
            }
        }
        Expr::Handle { body, .. } => strict(body, haskell, scopes, field, out),
        Expr::Lazy(_)
        | Expr::Lambda { .. }
        | Expr::Qualified(_)
        | Expr::Con(_)
        | Expr::Unit
        | Expr::Nat(_)
        | Expr::Rat(_)
        | Expr::Char(_)
        | Expr::String(_)
        | Expr::Symbol(_)
        | Expr::Resume => {}
    }
}

/// Splits `f a b c` into `f` and `[a, b, c]`.
fn spine(expr: &Spanned<Expr>) -> (&Spanned<Expr>, Vec<&Spanned<Expr>>) {
    match &expr.node {
        Expr::App(f, a) => {
            let (head, mut args) = spine(f);
            args.push(a);
            (head, args)
        }
        _ => (expr, Vec::new()),
    }
}

/// The range of `name` inside `span`, or the start of `span` if not found.
fn name_range(source: &str, span: ByteRange, name: &str) -> ByteRange {
    let is_ident = |c: char| c.is_alphanumeric() || c == '_' || c == '\'';
    let found = source.get(span.start..span.end).and_then(|text| {
        text.match_indices(name).map(|(i, _)| i).find(|&i| {
            let before = text[..i].chars().next_back();
            let after = text[i + name.len()..].chars().next();
            !before.is_some_and(is_ident) && !after.is_some_and(is_ident)
        })
    });
    let start = span.start + found.unwrap_or(0);
    ByteRange::new(start, start + name.len())
}

/// Tarjan's strongly connected components, in the order they complete.
fn strongly_connected(graph: &Graph<'_>) -> Vec<Vec<usize>> {
    struct State {
        index: Vec<Option<usize>>,
        low: Vec<usize>,
        on_stack: Vec<bool>,
        stack: Vec<usize>,
        next: usize,
        comps: Vec<Vec<usize>>,
    }
    fn visit(graph: &Graph<'_>, st: &mut State, v: usize) {
        st.index[v] = Some(st.next);
        st.low[v] = st.next;
        st.next += 1;
        st.stack.push(v);
        st.on_stack[v] = true;
        for e in &graph.edges[v] {
            match st.index[e.to] {
                None => {
                    visit(graph, st, e.to);
                    st.low[v] = st.low[v].min(st.low[e.to]);
                }
                Some(w) if st.on_stack[e.to] => st.low[v] = st.low[v].min(w),
                Some(_) => {}
            }
        }
        if Some(st.low[v]) == st.index[v] {
            let mut comp = Vec::new();
            while let Some(w) = st.stack.pop() {
                st.on_stack[w] = false;
                comp.push(w);
                if w == v {
                    break;
                }
            }
            st.comps.push(comp);
        }
    }
    let n = graph.nodes.len();
    let mut st = State {
        index: vec![None; n],
        low: vec![0; n],
        on_stack: vec![false; n],
        stack: Vec::new(),
        next: 0,
        comps: Vec::new(),
    };
    for v in 0..n {
        if st.index[v].is_none() {
            visit(graph, &mut st, v);
        }
    }
    st.comps
}

/// The shortest cycle through `start` inside `comp`, as `(from, edge)` pairs.
fn shortest_cycle(graph: &Graph<'_>, comp: &[usize], start: usize) -> Option<Vec<(usize, Edge)>> {
    let mut parent: BTreeMap<usize, (usize, Edge)> = BTreeMap::new();
    let mut queue = VecDeque::from([start]);
    while let Some(u) = queue.pop_front() {
        for e in &graph.edges[u] {
            if !comp.contains(&e.to) {
                continue;
            }
            if e.to == start {
                let mut path = vec![(u, *e)];
                let mut cur = u;
                while cur != start {
                    let (prev, edge) = parent[&cur];
                    path.push((prev, edge));
                    cur = prev;
                }
                path.reverse();
                return Some(path);
            }
            if let std::collections::btree_map::Entry::Vacant(slot) = parent.entry(e.to) {
                slot.insert((u, *e));
                queue.push_back(e.to);
            }
        }
    }
    None
}

fn span_at(file: &str, source: &str, range: ByteRange) -> Span {
    if source.is_empty() {
        Span::new(file, 1, 1, range)
    } else {
        Span::from_source(file, source, range.start, range.end)
    }
}

fn cycle_diagnostic(
    graph: &Graph<'_>,
    file: &str,
    source: &str,
    comp: &[usize],
) -> Option<Diagnostic> {
    let start = *comp
        .iter()
        .min_by_key(|&&v| graph.nodes[v].name_range.start)?;
    let path = shortest_cycle(graph, comp, start)?;
    let name = |v: usize| graph.nodes[v].name.as_str();
    let route = std::iter::once(name(start))
        .chain(path.iter().map(|(_, e)| name(e.to)))
        .collect::<Vec<_>>()
        .join(" -> ");
    let defined = path
        .iter()
        .map(|(from, _)| *from)
        .filter(|&v| v != start)
        .map(|v| {
            RelatedSpan::new(
                span_at(file, source, graph.nodes[v].name_range),
                format!("`{}` is defined here", name(v)),
            )
        });
    let demanded = path.iter().map(|(from, e)| {
        RelatedSpan::new(
            span_at(file, source, e.at),
            format!(
                "`{}` is demanded here while `{}` is being evaluated",
                name(e.to),
                name(*from)
            ),
        )
    });
    let diag = defined.chain(demanded).fold(
        Diagnostic::error(
            DiagnosticCode::from_static("E02126"),
            span_at(file, source, graph.nodes[start].name_range),
            format!("non-productive cycle: `{route}`"),
        ),
        Diagnostic::with_related,
    );
    let help = path
        .iter()
        .find_map(|(_, e)| e.field)
        .and_then(|f| lazy_hint(source, f));
    Some(match help {
        Some(hint) => diag.with_help(format!("delay the reference with `lazy`: `{hint}`")),
        None => diag,
    })
}

/// The constructor expression with the field wrapped in `lazy`.
fn lazy_hint(source: &str, f: Field) -> Option<String> {
    let before = source.get(f.ctor.start..f.field.start)?;
    let field = source.get(f.field.start..f.field.end)?;
    let after = source.get(f.field.end..f.ctor.end)?;
    let simple = field
        .chars()
        .all(|c| c.is_alphanumeric() || c == '_' || c == '\'')
        || (field.starts_with('(') && field.ends_with(')'));
    let wrapped = match (simple, f.argument) {
        (true, false) => format!("lazy {field}"),
        (true, true) => format!("(lazy {field})"),
        (false, false) => format!("lazy ({field})"),
        (false, true) => format!("(lazy ({field}))"),
    };
    Some(format!("{before}{wrapped}{after}"))
}
