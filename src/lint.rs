//! Static lint analyzer and `emet lint` CLI driver (ADR 0005, ADR 0006).
//!
//! Runs `parse_module` + `check_module` (which already reports `E02109` unused
//! `where` bindings and `E07100` unreachable branches) and adds lint passes for
//! unused `import` declarations (`E07101`) and unused pattern/parameter
//! variables (`E07102`).

use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::check::check_module;
use crate::diagnostic::{
    ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, OutputFormat, Severity, SourceMap, Span,
    format_diagnostics,
};
use crate::fmt::discover_emet_files;
use crate::syntax::{
    CaseBranch, CtorKind, Decl, EqBody, Expr, FunEq, GuardCond, ImportTarget, Module, Pattern,
    TypeExpr, WhereItem, parse_module,
};

pub const LINT_HELP: &str = "\
Run static lint checks on Emet source files

Usage:
  emet lint [OPTIONS] [<PATH>...]

Arguments:
  <PATH>...    Files or directories to lint (defaults to current directory)

Options:
      --deny warnings    Treat lint warnings as errors (exit code 1)
      --no-notices       Suppress notice and info diagnostics
      --format <FMT>     Diagnostic output format: human or json
  -h, --help             Print help information
";

const CODE_UNUSED_IMPORT: DiagnosticCode = DiagnosticCode::from_static("E07101");
const CODE_UNUSED_PARAM: DiagnosticCode = DiagnosticCode::from_static("E07102");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LintConfig {
    pub deny_warnings: bool,
    pub no_notices: bool,
    pub format: OutputFormat,
}

impl Default for LintConfig {
    fn default() -> Self {
        Self {
            deny_warnings: false,
            no_notices: false,
            format: OutputFormat::Human,
        }
    }
}

/// Runs syntax, type/effect/exhaustiveness checks, and static lint rules on `source`.
#[must_use]
pub fn lint_source(file: &str, source: &str) -> DiagnosticBag {
    let mut bag = DiagnosticBag::new();
    let Some(module) = parse_module(file, source, &mut bag) else {
        return bag;
    };
    check_module(file, source, &module, &mut bag);
    lint_module_ast(file, source, &module, &mut bag);
    bag
}

fn lint_module_ast(file: &str, source: &str, module: &Module, bag: &mut DiagnosticBag) {
    let refs = collect_module_refs(module);

    for decl in &module.decls {
        match &decl.node {
            Decl::Import { target, .. } => {
                let key = match target {
                    ImportTarget::ModulePath(segs) => segs.last().cloned().unwrap_or_default(),
                    ImportTarget::RelativePath(p) => Path::new(p)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or(p)
                        .to_owned(),
                };
                if !key.is_empty() && key != "Prelude" && !refs.contains(&key) {
                    bag.push(
                        Diagnostic::warning(
                            CODE_UNUSED_IMPORT,
                            Span::from_source(file, source, decl.span.start, decl.span.end),
                            format!("unused import `{key}`"),
                        )
                        .with_help("remove the unused `import` declaration"),
                    );
                }
            }
            Decl::FunEq(eq) => check_fun_eq_unused_params(file, source, eq, bag),
            Decl::Class { defaults, .. }
            | Decl::Instance {
                methods: defaults, ..
            } => {
                for d in defaults {
                    check_fun_eq_unused_params(file, source, &d.node, bag);
                }
            }
            _ => {}
        }
    }
}

fn check_fun_eq_unused_params(file: &str, source: &str, eq: &FunEq, bag: &mut DiagnosticBag) {
    let mut bound = Vec::new();
    for pat in &eq.params {
        collect_pattern_vars(&pat.node, pat.span, &mut bound);
    }
    let mut used = BTreeSet::new();
    collect_eq_body_vars(&eq.body, &mut used);

    for (name, span) in bound {
        if !name.starts_with('_') && !used.contains(&name) {
            bag.push(
                Diagnostic::warning(
                    CODE_UNUSED_PARAM,
                    Span::from_source(file, source, span.start, span.end),
                    format!("unused pattern or parameter variable `{name}`"),
                )
                .with_help(format!(
                    "prefix with `_{name}` or replace with `_` if intentionally unused"
                )),
            );
        }
    }

    check_eq_body_nested_cases(file, source, &eq.body, bag);
    for block in &eq.where_clauses {
        for item in &block.node {
            if let WhereItem::Eq(weq) = &item.node {
                check_fun_eq_unused_params(file, source, weq, bag);
            }
        }
    }
}

fn check_eq_body_nested_cases(file: &str, source: &str, body: &EqBody, bag: &mut DiagnosticBag) {
    match body {
        EqBody::Simple(e) => check_expr_nested_cases(file, source, &e.node, bag),
        EqBody::Guarded(branches) => {
            for br in branches {
                if let GuardCond::Expr(c) = &br.node.cond.node {
                    check_expr_nested_cases(file, source, &c.node, bag);
                }
                check_expr_nested_cases(file, source, &br.node.body.node, bag);
            }
        }
    }
}

fn check_expr_nested_cases(file: &str, source: &str, expr: &Expr, bag: &mut DiagnosticBag) {
    match expr {
        Expr::Case {
            scrutinee,
            branches,
        } => {
            check_expr_nested_cases(file, source, &scrutinee.node, bag);
            for br in branches {
                check_case_branch(file, source, &br.node, bag);
            }
        }
        Expr::Handle {
            body,
            return_clauses,
            op_clauses,
        } => {
            check_expr_nested_cases(file, source, &body.node, bag);
            for rc in return_clauses {
                let mut bound = Vec::new();
                collect_pattern_vars(&rc.node.pat.node, rc.node.pat.span, &mut bound);
                let mut used = BTreeSet::new();
                collect_expr_vars(&rc.node.body.node, &mut used);
                for (name, span) in bound {
                    if !name.starts_with('_') && !used.contains(&name) {
                        bag.push(Diagnostic::warning(
                            CODE_UNUSED_PARAM,
                            Span::from_source(file, source, span.start, span.end),
                            format!("unused pattern variable `{name}`"),
                        ));
                    }
                }
                check_expr_nested_cases(file, source, &rc.node.body.node, bag);
            }
            for oc in op_clauses {
                let mut bound = Vec::new();
                for p in &oc.node.params {
                    collect_pattern_vars(&p.node, p.span, &mut bound);
                }
                let mut used = BTreeSet::new();
                collect_expr_vars(&oc.node.body.node, &mut used);
                for (name, span) in bound {
                    if !name.starts_with('_') && !used.contains(&name) {
                        bag.push(Diagnostic::warning(
                            CODE_UNUSED_PARAM,
                            Span::from_source(file, source, span.start, span.end),
                            format!("unused pattern variable `{name}`"),
                        ));
                    }
                }
                check_expr_nested_cases(file, source, &oc.node.body.node, bag);
            }
        }
        Expr::App(f, a) => {
            check_expr_nested_cases(file, source, &f.node, bag);
            check_expr_nested_cases(file, source, &a.node, bag);
        }
        Expr::BinOp { lhs, rhs, .. } => {
            check_expr_nested_cases(file, source, &lhs.node, bag);
            check_expr_nested_cases(file, source, &rhs.node, bag);
        }
        Expr::Ternary {
            cond,
            then_br,
            else_br,
        } => {
            check_expr_nested_cases(file, source, &cond.node, bag);
            check_expr_nested_cases(file, source, &then_br.node, bag);
            check_expr_nested_cases(file, source, &else_br.node, bag);
        }
        Expr::Tuple(xs) | Expr::List(xs) => {
            for x in xs {
                check_expr_nested_cases(file, source, &x.node, bag);
            }
        }
        Expr::Record { fields, .. } => {
            for (_, f) in fields {
                check_expr_nested_cases(file, source, &f.node, bag);
            }
        }
        Expr::FieldAccess { target, .. } | Expr::Neg(target) | Expr::Lazy(target) => {
            check_expr_nested_cases(file, source, &target.node, bag);
        }
        Expr::Assume { cond, body } => {
            check_expr_nested_cases(file, source, &cond.node, bag);
            check_expr_nested_cases(file, source, &body.node, bag);
        }
        Expr::Perform { args, .. } => {
            for a in args {
                check_expr_nested_cases(file, source, &a.node, bag);
            }
        }
        _ => {}
    }
}

fn check_case_branch(file: &str, source: &str, br: &CaseBranch, bag: &mut DiagnosticBag) {
    let mut bound = Vec::new();
    collect_pattern_vars(&br.pat.node, br.pat.span, &mut bound);
    let mut used = BTreeSet::new();
    collect_eq_body_vars(&br.body, &mut used);
    for (name, span) in bound {
        if !name.starts_with('_') && !used.contains(&name) {
            bag.push(
                Diagnostic::warning(
                    CODE_UNUSED_PARAM,
                    Span::from_source(file, source, span.start, span.end),
                    format!("unused pattern variable `{name}`"),
                )
                .with_help(format!("prefix with `_{name}` or replace with `_`")),
            );
        }
    }
    check_eq_body_nested_cases(file, source, &br.body, bag);
}

fn collect_pattern_vars(pat: &Pattern, span: ByteRange, out: &mut Vec<(String, ByteRange)>) {
    match pat {
        Pattern::Var(name) => out.push((name.clone(), span)),
        Pattern::Lazy(inner) => collect_pattern_vars(&inner.node, inner.span, out),
        Pattern::Tuple(xs) | Pattern::List(xs) => {
            for x in xs {
                collect_pattern_vars(&x.node, x.span, out);
            }
        }
        Pattern::Cons(h, t) => {
            collect_pattern_vars(&h.node, h.span, out);
            collect_pattern_vars(&t.node, t.span, out);
        }
        Pattern::Con { args, .. } => {
            for a in args {
                collect_pattern_vars(&a.node, a.span, out);
            }
        }
        Pattern::Record { fields, .. } => {
            for (_, p) in fields {
                collect_pattern_vars(&p.node, p.span, out);
            }
        }
        _ => {}
    }
}

fn collect_eq_body_vars(body: &EqBody, out: &mut BTreeSet<String>) {
    match body {
        EqBody::Simple(e) => collect_expr_vars(&e.node, out),
        EqBody::Guarded(branches) => {
            for br in branches {
                if let GuardCond::Expr(c) = &br.node.cond.node {
                    collect_expr_vars(&c.node, out);
                }
                collect_expr_vars(&br.node.body.node, out);
            }
        }
    }
}

fn collect_expr_vars(expr: &Expr, out: &mut BTreeSet<String>) {
    match expr {
        Expr::Var(v) => {
            out.insert(v.clone());
        }
        Expr::Qualified(segs) => {
            for s in segs {
                out.insert(s.clone());
            }
        }
        Expr::Con(c) => {
            out.insert(c.clone());
        }
        Expr::Tuple(xs) | Expr::List(xs) => {
            for x in xs {
                collect_expr_vars(&x.node, out);
            }
        }
        Expr::Record { name, fields } => {
            out.insert(name.clone());
            for (_, f) in fields {
                collect_expr_vars(&f.node, out);
            }
        }
        Expr::FieldAccess { target, .. } | Expr::Neg(target) | Expr::Lazy(target) => {
            collect_expr_vars(&target.node, out);
        }
        Expr::App(f, a) => {
            collect_expr_vars(&f.node, out);
            collect_expr_vars(&a.node, out);
        }
        Expr::BinOp { lhs, rhs, .. } => {
            collect_expr_vars(&lhs.node, out);
            collect_expr_vars(&rhs.node, out);
        }
        Expr::Ternary {
            cond,
            then_br,
            else_br,
        } => {
            collect_expr_vars(&cond.node, out);
            collect_expr_vars(&then_br.node, out);
            collect_expr_vars(&else_br.node, out);
        }
        Expr::Case {
            scrutinee,
            branches,
        } => {
            collect_expr_vars(&scrutinee.node, out);
            for br in branches {
                collect_eq_body_vars(&br.node.body, out);
            }
        }
        Expr::Assume { cond, body } => {
            collect_expr_vars(&cond.node, out);
            collect_expr_vars(&body.node, out);
        }
        Expr::Perform { effect, args, .. } => {
            if let Some(eff) = effect {
                out.insert(eff.clone());
            }
            for a in args {
                collect_expr_vars(&a.node, out);
            }
        }
        Expr::Handle {
            body,
            return_clauses,
            op_clauses,
        } => {
            collect_expr_vars(&body.node, out);
            for rc in return_clauses {
                collect_expr_vars(&rc.node.body.node, out);
            }
            for oc in op_clauses {
                if let Some(eff) = &oc.node.effect {
                    out.insert(eff.clone());
                }
                collect_expr_vars(&oc.node.body.node, out);
            }
        }
        _ => {}
    }
}

fn collect_module_refs(module: &Module) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for decl in &module.decls {
        match &decl.node {
            Decl::Import { .. } => {}
            Decl::Data { ctors, .. } => {
                for ctor in ctors {
                    match &ctor.node.kind {
                        CtorKind::Positional(tys) => {
                            for t in tys {
                                collect_type_refs(&t.node, &mut out);
                            }
                        }
                        CtorKind::Record(fields) => {
                            for f in fields {
                                collect_type_refs(&f.node.ty.node, &mut out);
                            }
                        }
                        CtorKind::Gadt(t) => collect_type_refs(&t.node, &mut out),
                    }
                }
            }
            Decl::TypeAlias { ty, .. } | Decl::TypeSig { ty, .. } => {
                collect_type_refs(&ty.node, &mut out);
            }
            Decl::Class {
                methods, defaults, ..
            } => {
                for m in methods {
                    collect_type_refs(&m.node.ty.node, &mut out);
                }
                for d in defaults {
                    collect_eq_body_vars(&d.node.body, &mut out);
                }
            }
            Decl::Effect { ops, .. } => {
                for op in ops {
                    collect_type_refs(&op.node.ty.node, &mut out);
                }
            }
            Decl::Instance { args, methods, .. } => {
                for a in args {
                    collect_type_refs(&a.node, &mut out);
                }
                for m in methods {
                    collect_eq_body_vars(&m.node.body, &mut out);
                }
            }
            Decl::Default { types } => {
                for t in types {
                    collect_type_refs(&t.node, &mut out);
                }
            }
            Decl::FunEq(eq) => {
                collect_eq_body_vars(&eq.body, &mut out);
                for block in &eq.where_clauses {
                    for item in &block.node {
                        match &item.node {
                            WhereItem::Sig { ty, .. } => collect_type_refs(&ty.node, &mut out),
                            WhereItem::Eq(weq) => collect_eq_body_vars(&weq.body, &mut out),
                        }
                    }
                }
            }
        }
    }
    out
}

fn collect_type_refs(ty: &TypeExpr, out: &mut BTreeSet<String>) {
    match ty {
        TypeExpr::Con(c) => {
            out.insert(c.clone());
        }
        TypeExpr::QualifiedCon(segs) => {
            for s in segs {
                out.insert(s.clone());
            }
        }
        TypeExpr::App(f, a) => {
            collect_type_refs(&f.node, out);
            collect_type_refs(&a.node, out);
        }
        TypeExpr::Tuple(ts) => {
            for t in ts {
                collect_type_refs(&t.node, out);
            }
        }
        TypeExpr::Fun { param, effect, ret }
        | TypeExpr::DepFun {
            param, effect, ret, ..
        } => {
            collect_type_refs(&param.node, out);
            if let Some(row) = effect {
                for e in &row.effects {
                    collect_type_refs(&e.node, out);
                }
            }
            collect_type_refs(&ret.node, out);
        }
        TypeExpr::EffectAnnotated { effect, ty } => {
            for e in &effect.effects {
                collect_type_refs(&e.node, out);
            }
            collect_type_refs(&ty.node, out);
        }
        TypeExpr::Constrained { constraints, ty } => {
            for c in constraints {
                out.insert(c.node.class_name.clone());
                for a in &c.node.args {
                    collect_type_refs(&a.node, out);
                }
            }
            collect_type_refs(&ty.node, out);
        }
        TypeExpr::Refined { base, pred, .. } => {
            collect_type_refs(&base.node, out);
            collect_expr_vars(&pred.node, out);
        }
        TypeExpr::Arith { lhs, rhs, .. } => {
            collect_type_refs(&lhs.node, out);
            collect_type_refs(&rhs.node, out);
        }
        TypeExpr::Lazy(inner) => collect_type_refs(&inner.node, out),
        TypeExpr::Unit | TypeExpr::Var(_) | TypeExpr::IntLit(_) => {}
    }
}

/// Entry point for `emet lint`.
pub fn run_lint_cli(args: &[String], stdout: &mut dyn Write, stderr: &mut dyn Write) -> i32 {
    let mut cfg = LintConfig::default();
    let mut paths: Vec<PathBuf> = Vec::new();
    let mut idx = 0usize;
    let mut after_double_dash = false;

    while idx < args.len() {
        let arg = args[idx].as_str();
        if !after_double_dash {
            match arg {
                "--" => {
                    after_double_dash = true;
                    idx += 1;
                    continue;
                }
                "-h" | "--help" => {
                    let _ = stdout.write_all(LINT_HELP.as_bytes());
                    let _ = stdout.flush();
                    return 0;
                }
                "--deny" => {
                    let Some(val) = args.get(idx + 1) else {
                        let _ = writeln!(stderr, "error: `--deny` requires `warnings`");
                        return 2;
                    };
                    if val != "warnings" {
                        let _ = writeln!(stderr, "error: unsupported `--deny` level `{val}`");
                        return 2;
                    }
                    cfg.deny_warnings = true;
                    idx += 2;
                    continue;
                }
                "--no-notices" => {
                    cfg.no_notices = true;
                    idx += 1;
                    continue;
                }
                "--format" => {
                    let Some(val) = args.get(idx + 1) else {
                        let _ = writeln!(stderr, "error: `--format` requires `human` or `json`");
                        return 2;
                    };
                    match val.as_str() {
                        "human" => cfg.format = OutputFormat::Human,
                        "json" => cfg.format = OutputFormat::Json,
                        other => {
                            let _ = writeln!(stderr, "error: unsupported format `{other}`");
                            return 2;
                        }
                    }
                    idx += 2;
                    continue;
                }
                opt if opt.starts_with('-') => {
                    let _ = writeln!(stderr, "error: unknown option `{opt}` for `lint`");
                    return 2;
                }
                _ => {}
            }
        }
        paths.push(PathBuf::from(arg));
        idx += 1;
    }

    let targets = if paths.is_empty() {
        match discover_emet_files(Path::new(".")) {
            Ok(list) => list,
            Err(msg) => {
                let _ = writeln!(stderr, "error: {msg}");
                return 2;
            }
        }
    } else {
        let mut collected = Vec::new();
        for pb in paths {
            if !pb.exists() {
                let _ = writeln!(stderr, "error: path `{}` does not exist", pb.display());
                return 2;
            }
            if pb.is_dir() {
                match discover_emet_files(&pb) {
                    Ok(mut sub) => collected.append(&mut sub),
                    Err(msg) => {
                        let _ = writeln!(stderr, "error: {msg}");
                        return 2;
                    }
                }
            } else {
                collected.push(pb);
            }
        }
        collected.sort();
        collected.dedup();
        collected
    };

    let mut all_bag = DiagnosticBag::new();
    let mut source_map = SourceMap::new();

    for path in targets {
        let label = path.to_string_lossy().into_owned();
        let raw = match fs::read_to_string(&path) {
            Ok(s) => s,
            Err(err) => {
                let _ = writeln!(stderr, "error: failed to read `{label}`: {err}");
                return 2;
            }
        };
        let file_bag = lint_source(&label, &raw);
        for d in file_bag.resolve() {
            if cfg.no_notices && matches!(d.severity(), Severity::Notice | Severity::Info) {
                continue;
            }
            all_bag.push(d);
        }
        source_map = source_map.with(label, raw);
    }

    let rendered = format_diagnostics(&all_bag, &source_map, cfg.format, false);
    if !rendered.is_empty() {
        let _ = stderr.write_all(rendered.as_bytes());
        let _ = stderr.flush();
    }

    if all_bag.has_errors(cfg.deny_warnings) {
        1
    } else {
        0
    }
}
