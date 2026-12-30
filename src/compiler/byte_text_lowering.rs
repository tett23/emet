//! Lowering pass for `Bytes.*`, `ByteString.*`, `Text.*`, and `Text.Encoding.*` builtins
//! into `FrontendPrimOp` primitives and on-demand synthetic helper functions (ADR 0114),
//! and for the conversions of `std::Haskell` (ADR 0153).
//! [`std_helpers`] does the same for `String.*`, `Char.*`, and `Symbol.*` (ADR 0157).

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::compiler::mcore::Purity;
use crate::compiler::mcore_ir::{
    BuiltinKind, FrontendAlt, FrontendBuiltin, FrontendCoreModule, FrontendCtor, FrontendExpr,
    FrontendFunc, FrontendInlineHint, FrontendPrimOp, FrontendValType,
};

mod haskell_conversions;
pub(crate) mod std_helpers;

/// Lowers `Bytes.*`, `ByteString.*`, `Text.*`, `Text.Encoding.*`, and `Haskell.*` `BuiltinCall` and
/// `Closure` references into `FrontendPrimOp` expressions and synthetic helper functions.
pub(crate) fn lower_byte_text_builtins(module: &mut FrontendCoreModule) {
    let mut ctx = LowerCtx::default();

    for func in &mut module.funcs {
        ctx.rewrite_expr(&mut func.body);
    }

    if ctx.needed_helpers.is_empty() && ctx.lowered_builtins.is_empty() {
        return;
    }

    let mut existing_funcs: BTreeSet<String> =
        module.funcs.iter().map(|f| f.name.clone()).collect();
    let mut queue: VecDeque<String> = ctx.needed_helpers.iter().cloned().collect();
    let mut generated: Vec<FrontendFunc> = Vec::new();

    while let Some(helper_name) = queue.pop_front() {
        if existing_funcs.contains(&helper_name) {
            continue;
        }
        existing_funcs.insert(helper_name.clone());
        let Some(mut func) = build_helper(&helper_name) else {
            continue;
        };
        ctx.rewrite_expr(&mut func.body);
        let mut deps = BTreeSet::new();
        collect_helper_deps(&func.body, &mut deps);
        for dep in deps {
            if !existing_funcs.contains(&dep) {
                queue.push_back(dep);
            }
        }
        generated.push(func);
    }

    let stops_on_invalid_chars = generated
        .iter()
        .any(|func| func.name == haskell_conversions::TO_CHAR);
    if stops_on_invalid_chars {
        module.builtins.push(FrontendBuiltin {
            name: haskell_conversions::INVALID_CHAR.to_owned(),
            arity: 0,
            kind: BuiltinKind::Stub,
        });
    }
    module.funcs.extend(generated);
    add_used_ctors(module);

    module
        .builtins
        .retain(|b| !ctx.lowered_builtins.contains(&b.name) && !is_supported_builtin(&b.name));
}

/// Declares the standard constructors that the functions of the module use.
pub(crate) fn add_used_ctors(module: &mut FrontendCoreModule) {
    let mut used_ctors = BTreeSet::new();
    for func in &module.funcs {
        collect_used_ctors(&func.body, &mut used_ctors);
    }
    ensure_standard_ctors(module, &used_ctors);
}

#[derive(Default)]
struct LowerCtx {
    needed_helpers: BTreeSet<String>,
    lowered_builtins: BTreeSet<String>,
}

impl LowerCtx {
    fn need(&mut self, helper: &str) -> String {
        self.needed_helpers.insert(helper.to_owned());
        helper.to_owned()
    }

    fn rewrite_expr(&mut self, expr: &mut FrontendExpr) {
        super::mcore_ir::visit_effect_values_mut(expr, &mut |value| self.rewrite_expr(value));
        match expr {
            FrontendExpr::BuiltinCall { name, args } => {
                for a in args.iter_mut() {
                    self.rewrite_expr(a);
                }
                if let Some(replacement) = self.lower_call(name, args) {
                    self.lowered_builtins.insert(name.clone());
                    *expr = replacement;
                }
            }
            FrontendExpr::Closure { func, captures } => {
                for c in captures.iter_mut() {
                    self.rewrite_expr(c);
                }
                if let Some(helper_name) = self.helper_for_closure(func) {
                    self.lowered_builtins.insert(func.clone());
                    *func = self.need(helper_name);
                }
            }
            FrontendExpr::Let { value, body, .. } | FrontendExpr::LetThunk { value, body, .. } => {
                self.rewrite_expr(value);
                self.rewrite_expr(body);
            }
            FrontendExpr::LetRec { bindings, body } => {
                for b in bindings {
                    self.rewrite_expr(&mut b.value);
                }
                self.rewrite_expr(body);
            }
            FrontendExpr::Force(inner)
            | FrontendExpr::Resume(inner)
            | FrontendExpr::Assume { body: inner, .. }
            | FrontendExpr::Throw(inner) => self.rewrite_expr(inner),
            FrontendExpr::While { cond, body } => {
                self.rewrite_expr(cond);
                self.rewrite_expr(body);
            }
            FrontendExpr::TryCatch { body, handler, .. } => {
                self.rewrite_expr(body);
                self.rewrite_expr(handler);
            }
            FrontendExpr::Join { body, cont, .. } => {
                self.rewrite_expr(body);
                self.rewrite_expr(cont);
            }
            FrontendExpr::Jump { args, .. }
            | FrontendExpr::Prim { args, .. }
            | FrontendExpr::App { args, .. }
            | FrontendExpr::HostCall { args, .. }
            | FrontendExpr::Perform { args, .. }
            | FrontendExpr::MakeCon { fields: args, .. } => {
                for a in args {
                    self.rewrite_expr(a);
                }
            }
            FrontendExpr::RecordMake { fields } => {
                for (_, value) in fields {
                    self.rewrite_expr(value);
                }
            }
            FrontendExpr::RecordGet { record, .. } => {
                self.rewrite_expr(record);
            }
            FrontendExpr::RecordSet { record, value, .. } => {
                self.rewrite_expr(record);
                self.rewrite_expr(value);
            }
            FrontendExpr::CallClosure { closure, args, .. } => {
                self.rewrite_expr(closure);
                for a in args {
                    self.rewrite_expr(a);
                }
            }
            FrontendExpr::Case {
                scrutinee,
                alts,
                default,
            } => {
                self.rewrite_expr(scrutinee);
                for alt in alts {
                    self.rewrite_expr(&mut alt.body);
                }
                if let Some(def) = default {
                    self.rewrite_expr(def);
                }
            }
            FrontendExpr::If {
                cond,
                then_br,
                else_br,
            } => {
                self.rewrite_expr(cond);
                self.rewrite_expr(then_br);
                self.rewrite_expr(else_br);
            }
            FrontendExpr::Handle {
                body,
                handlers,
                ret,
            } => {
                self.rewrite_expr(body);
                for h in handlers {
                    self.rewrite_expr(&mut h.body);
                }
                if let Some((_, r)) = ret {
                    self.rewrite_expr(r);
                }
            }
            FrontendExpr::Var(_)
            | FrontendExpr::IntLit(_)
            | FrontendExpr::BoolLit(_)
            | FrontendExpr::StrLit(_)
            | FrontendExpr::HostOpaqueLit { .. }
            | FrontendExpr::BigIntLit { .. }
            | FrontendExpr::FloatLit(_)
            | FrontendExpr::UnitLit
            | FrontendExpr::Erased
            | FrontendExpr::MakeEffectWitness { .. } => {}
        }
    }

    fn lower_call(&mut self, name: &str, args: &[FrontendExpr]) -> Option<FrontendExpr> {
        match (name, args) {
            // Inline 0-arg / 1-arg / 2-arg operations
            // A call, because a constant may not allocate a buffer in its own body.
            ("Bytes.empty" | "ByteString.empty", []) => {
                Some(app(self.need("__emet_bytes_empty"), Vec::new()))
            }
            ("Bytes.length" | "ByteString.length", [b]) => {
                Some(prim(FrontendPrimOp::BytesLen, vec![b.clone()]))
            }
            ("Bytes.null" | "ByteString.null", [b]) => Some(prim(
                FrontendPrimOp::Eq,
                vec![prim(FrontendPrimOp::BytesLen, vec![b.clone()]), int(0)],
            )),
            ("ByteString.fromBytes" | "ByteString.toBytes", [b]) => Some(b.clone()),
            ("Text.empty", []) => Some(str_lit("")),
            ("Text.singleton", [c]) => Some(prim(FrontendPrimOp::CharToStr, vec![c.clone()])),
            ("Text.pack" | "Text.unpack", [s]) => Some(s.clone()),
            ("Text.null", [s]) => Some(prim(
                FrontendPrimOp::Eq,
                vec![prim(FrontendPrimOp::StrLen, vec![s.clone()]), int(0)],
            )),
            ("Text.cons", [c, s]) => Some(prim(
                FrontendPrimOp::Append,
                vec![prim(FrontendPrimOp::CharToStr, vec![c.clone()]), s.clone()],
            )),
            ("Text.snoc", [s, c]) => Some(prim(
                FrontendPrimOp::Append,
                vec![s.clone(), prim(FrontendPrimOp::CharToStr, vec![c.clone()])],
            )),
            ("Text.append", [a, b]) => {
                Some(prim(FrontendPrimOp::Append, vec![a.clone(), b.clone()]))
            }
            _ => {
                let helper = self.helper_for_call(name, args.len())?;
                let helper_name = self.need(helper);
                Some(app(helper_name, args.to_vec()))
            }
        }
    }

    fn helper_for_closure(&self, name: &str) -> Option<&'static str> {
        match name {
            "Bytes.empty" | "ByteString.empty" => Some("__emet_bytes_empty"),
            "Bytes.length" | "ByteString.length" => Some("__emet_bytes_length"),
            "Bytes.null" | "ByteString.null" => Some("__emet_bytes_null"),
            "ByteString.fromBytes" | "ByteString.toBytes" | "Text.pack" | "Text.unpack" => {
                Some("__emet_id")
            }
            "Text.empty" => Some("__emet_text_empty"),
            "Text.singleton" => Some("__emet_text_singleton"),
            "Text.null" => Some("__emet_text_null"),
            "Text.cons" => Some("__emet_text_cons"),
            "Text.snoc" => Some("__emet_text_snoc"),
            "Text.append" => Some("__emet_text_append"),
            _ => self.helper_for_name(name),
        }
    }

    fn helper_for_call(&self, name: &str, arity: usize) -> Option<&'static str> {
        let helper = self.helper_for_name(name)?;
        if expected_arity(name) == Some(arity) {
            Some(helper)
        } else {
            None
        }
    }

    fn helper_for_name(&self, name: &str) -> Option<&'static str> {
        Some(match name {
            // Bytes
            "Bytes.singleton" | "ByteString.singleton" => "__emet_bytes_singleton",
            "Bytes.fromList" | "ByteString.pack" => "__emet_bytes_from_list",
            "Bytes.toList" | "ByteString.unpack" => "__emet_bytes_to_list",
            "Bytes.fromString" | "Text.Encoding.encodeUtf8" => "__emet_utf8_encode",
            "Bytes.toString" | "Text.Encoding.decodeUtf8" => "__emet_utf8_decode_strict",
            "Bytes.concat" | "ByteString.append" => "__emet_bytes_concat",
            "Bytes.concatList" | "ByteString.concat" => "__emet_bytes_concat_list",
            "Bytes.slice" | "ByteString.slice" => "__emet_bytes_slice",
            "Bytes.index" | "ByteString.index" => "__emet_bytes_index",

            // ByteString
            "ByteString.head" => "__emet_bs_head",
            "ByteString.last" => "__emet_bs_last",
            "ByteString.tail" => "__emet_bs_tail",
            "ByteString.init" => "__emet_bs_init",
            "ByteString.uncons" => "__emet_bs_uncons",
            "ByteString.unsnoc" => "__emet_bs_unsnoc",
            "ByteString.cons" => "__emet_bs_cons",
            "ByteString.snoc" => "__emet_bs_snoc",
            "ByteString.intercalate" => "__emet_bs_intercalate",
            "ByteString.reverse" => "__emet_bs_reverse",
            "ByteString.map" => "__emet_bs_map",
            "ByteString.filter" => "__emet_bs_filter",
            "ByteString.foldl'" => "__emet_bs_foldl",
            "ByteString.foldr" => "__emet_bs_foldr",
            "ByteString.any" => "__emet_bs_any",
            "ByteString.all" => "__emet_bs_all",
            "ByteString.elem" => "__emet_bs_elem",
            "ByteString.notElem" => "__emet_bs_not_elem",
            "ByteString.find" => "__emet_bs_find",
            "ByteString.partition" => "__emet_bs_partition",
            "ByteString.take" => "__emet_bs_take",
            "ByteString.drop" => "__emet_bs_drop",
            "ByteString.splitAt" => "__emet_bs_split_at",
            "ByteString.takeWhile" => "__emet_bs_take_while",
            "ByteString.dropWhile" => "__emet_bs_drop_while",
            "ByteString.span" => "__emet_bs_span",
            "ByteString.break" => "__emet_bs_break",
            "ByteString.split" => "__emet_bs_split",
            "ByteString.splitWith" => "__emet_bs_split_with",
            "ByteString.isPrefixOf" => "__emet_bs_is_prefix_of",
            "ByteString.isSuffixOf" => "__emet_bs_is_suffix_of",
            "ByteString.isInfixOf" => "__emet_bs_is_infix_of",
            "ByteString.stripPrefix" => "__emet_bs_strip_prefix",
            "ByteString.stripSuffix" => "__emet_bs_strip_suffix",
            "ByteString.__compare" => "__emet_bs_compare",
            "ByteString.__ordering" => "__emet_bs_ordering",
            "ByteString.__min" => "__emet_bs_min",
            "ByteString.__max" => "__emet_bs_max",
            "ByteString.__show" => "__emet_bs_show",

            // Text.Encoding
            "Text.Encoding.decodeUtf8Lenient" => "__emet_utf8_decode_lenient",

            // Text
            "Text.length" => "__emet_text_length",
            "Text.compareLength" => "__emet_text_compare_length",
            "Text.head" => "__emet_text_head",
            "Text.last" => "__emet_text_last",
            "Text.tail" => "__emet_text_tail",
            "Text.init" => "__emet_text_init",
            "Text.uncons" => "__emet_text_uncons",
            "Text.unsnoc" => "__emet_text_unsnoc",
            "Text.index" => "__emet_text_index",
            "Text.concat" => "__emet_text_concat",
            "Text.intercalate" => "__emet_text_intercalate",
            "Text.reverse" => "__emet_text_reverse",
            "Text.map" => "__emet_text_map",
            "Text.filter" => "__emet_text_filter",
            "Text.foldl'" => "__emet_text_foldl",
            "Text.foldr" => "__emet_text_foldr",
            "Text.any" => "__emet_text_any",
            "Text.all" => "__emet_text_all",
            "Text.find" => "__emet_text_find",
            "Text.take" => "__emet_text_take",
            "Text.drop" => "__emet_text_drop",
            "Text.splitAt" => "__emet_text_split_at",
            "Text.takeEnd" => "__emet_text_take_end",
            "Text.dropEnd" => "__emet_text_drop_end",
            "Text.takeWhile" => "__emet_text_take_while",
            "Text.dropWhile" => "__emet_text_drop_while",
            "Text.takeWhileEnd" => "__emet_text_take_while_end",
            "Text.dropWhileEnd" => "__emet_text_drop_while_end",
            "Text.span" => "__emet_text_span",
            "Text.break" => "__emet_text_break",
            "Text.strip" => "__emet_text_strip",
            "Text.stripStart" => "__emet_text_strip_start",
            "Text.stripEnd" => "__emet_text_strip_end",
            "Text.lines" => "__emet_text_lines",
            "Text.unlines" => "__emet_text_unlines",
            "Text.words" => "__emet_text_words",
            "Text.unwords" => "__emet_text_unwords",
            "Text.chunksOf" => "__emet_text_chunks_of",
            "Text.splitOn" => "__emet_text_split_on",
            "Text.breakOn" => "__emet_text_break_on",
            "Text.breakOnEnd" => "__emet_text_break_on_end",
            "Text.replace" => "__emet_text_replace",
            "Text.count" => "__emet_text_count",
            "Text.isPrefixOf" => "__emet_text_is_prefix_of",
            "Text.isSuffixOf" => "__emet_text_is_suffix_of",
            "Text.isInfixOf" => "__emet_text_is_infix_of",
            "Text.stripPrefix" => "__emet_text_strip_prefix",
            "Text.stripSuffix" => "__emet_text_strip_suffix",
            "Text.justifyLeft" => "__emet_text_justify_left",
            "Text.justifyRight" => "__emet_text_justify_right",
            "Text.center" => "__emet_text_center",
            "Text.__compare" => "__emet_text_compare",
            "Text.__ordering" => "__emet_text_ordering",
            "Text.__min" => "__emet_text_min",
            "Text.__max" => "__emet_text_max",
            "Text.__show" => "__emet_text_show",

            _ => match std_helpers::std_helper(name) {
                Some(std) => std.helper,
                None => return haskell_conversions::helper(name).map(|(helper, _)| helper),
            },
        })
    }
}

fn is_supported_builtin(name: &str) -> bool {
    matches!(
        name,
        "Bytes.empty"
            | "Bytes.length"
            | "Bytes.null"
            | "ByteString.empty"
            | "ByteString.length"
            | "ByteString.null"
            | "ByteString.fromBytes"
            | "ByteString.toBytes"
            | "Text.empty"
            | "Text.singleton"
            | "Text.pack"
            | "Text.unpack"
            | "Text.null"
            | "Text.cons"
            | "Text.snoc"
            | "Text.append"
    ) || LowerCtx::default().helper_for_name(name).is_some()
}

fn expected_arity(name: &str) -> Option<usize> {
    match name {
        "Bytes.empty" | "ByteString.empty" | "Text.empty" => Some(0),
        "Bytes.singleton"
        | "Bytes.fromList"
        | "Bytes.toList"
        | "Bytes.fromString"
        | "Bytes.toString"
        | "Bytes.length"
        | "Bytes.null"
        | "Bytes.concatList"
        | "ByteString.singleton"
        | "ByteString.pack"
        | "ByteString.unpack"
        | "ByteString.fromBytes"
        | "ByteString.toBytes"
        | "ByteString.null"
        | "ByteString.length"
        | "ByteString.head"
        | "ByteString.last"
        | "ByteString.tail"
        | "ByteString.init"
        | "ByteString.uncons"
        | "ByteString.unsnoc"
        | "ByteString.concat"
        | "ByteString.reverse"
        | "ByteString.__show"
        | "Text.singleton"
        | "Text.pack"
        | "Text.unpack"
        | "Text.null"
        | "Text.length"
        | "Text.head"
        | "Text.last"
        | "Text.tail"
        | "Text.init"
        | "Text.uncons"
        | "Text.unsnoc"
        | "Text.concat"
        | "Text.reverse"
        | "Text.strip"
        | "Text.stripStart"
        | "Text.stripEnd"
        | "Text.lines"
        | "Text.unlines"
        | "Text.words"
        | "Text.unwords"
        | "Text.__show"
        | "Text.Encoding.encodeUtf8"
        | "Text.Encoding.decodeUtf8"
        | "Text.Encoding.decodeUtf8Lenient" => Some(1),
        "Bytes.concat"
        | "Bytes.index"
        | "ByteString.index"
        | "ByteString.cons"
        | "ByteString.snoc"
        | "ByteString.append"
        | "ByteString.intercalate"
        | "ByteString.map"
        | "ByteString.filter"
        | "ByteString.any"
        | "ByteString.all"
        | "ByteString.elem"
        | "ByteString.notElem"
        | "ByteString.find"
        | "ByteString.partition"
        | "ByteString.take"
        | "ByteString.drop"
        | "ByteString.splitAt"
        | "ByteString.takeWhile"
        | "ByteString.dropWhile"
        | "ByteString.span"
        | "ByteString.break"
        | "ByteString.split"
        | "ByteString.splitWith"
        | "ByteString.isPrefixOf"
        | "ByteString.isSuffixOf"
        | "ByteString.isInfixOf"
        | "ByteString.stripPrefix"
        | "ByteString.stripSuffix"
        | "ByteString.__compare"
        | "ByteString.__ordering"
        | "ByteString.__min"
        | "ByteString.__max"
        | "Text.compareLength"
        | "Text.index"
        | "Text.cons"
        | "Text.snoc"
        | "Text.append"
        | "Text.intercalate"
        | "Text.map"
        | "Text.filter"
        | "Text.any"
        | "Text.all"
        | "Text.find"
        | "Text.take"
        | "Text.drop"
        | "Text.splitAt"
        | "Text.takeEnd"
        | "Text.dropEnd"
        | "Text.takeWhile"
        | "Text.dropWhile"
        | "Text.takeWhileEnd"
        | "Text.dropWhileEnd"
        | "Text.span"
        | "Text.break"
        | "Text.chunksOf"
        | "Text.splitOn"
        | "Text.breakOn"
        | "Text.breakOnEnd"
        | "Text.count"
        | "Text.isPrefixOf"
        | "Text.isSuffixOf"
        | "Text.isInfixOf"
        | "Text.stripPrefix"
        | "Text.stripSuffix"
        | "Text.__compare"
        | "Text.__ordering"
        | "Text.__min"
        | "Text.__max" => Some(2),
        "Bytes.slice" | "ByteString.slice" | "ByteString.foldl'" | "ByteString.foldr"
        | "Text.foldl'" | "Text.foldr" | "Text.replace" | "Text.justifyLeft"
        | "Text.justifyRight" | "Text.center" => Some(3),
        _ => std_helpers::std_helper(name)
            .map(|h| h.params.len())
            .or_else(|| haskell_conversions::helper(name).map(|(_, arity)| arity)),
    }
}

// ============================================================================
// AST builder helpers
// ============================================================================

fn var(name: &str) -> FrontendExpr {
    FrontendExpr::Var(name.to_owned())
}

fn int(v: i64) -> FrontendExpr {
    FrontendExpr::IntLit(v)
}

fn bool_lit(v: bool) -> FrontendExpr {
    FrontendExpr::BoolLit(v)
}

fn str_lit(s: &str) -> FrontendExpr {
    FrontendExpr::StrLit(s.to_owned())
}

fn prim(op: FrontendPrimOp, args: Vec<FrontendExpr>) -> FrontendExpr {
    FrontendExpr::Prim { op, args }
}

fn add(a: FrontendExpr, b: FrontendExpr) -> FrontendExpr {
    prim(FrontendPrimOp::Add, vec![a, b])
}

fn sub(a: FrontendExpr, b: FrontendExpr) -> FrontendExpr {
    prim(FrontendPrimOp::Sub, vec![a, b])
}

fn eq(a: FrontendExpr, b: FrontendExpr) -> FrontendExpr {
    prim(FrontendPrimOp::Eq, vec![a, b])
}

fn lt(a: FrontendExpr, b: FrontendExpr) -> FrontendExpr {
    prim(FrontendPrimOp::Lt, vec![a, b])
}

fn le(a: FrontendExpr, b: FrontendExpr) -> FrontendExpr {
    prim(FrontendPrimOp::Le, vec![a, b])
}

fn gt(a: FrontendExpr, b: FrontendExpr) -> FrontendExpr {
    prim(FrontendPrimOp::Gt, vec![a, b])
}

fn ge(a: FrontendExpr, b: FrontendExpr) -> FrontendExpr {
    prim(FrontendPrimOp::Ge, vec![a, b])
}

fn bit_and(a: FrontendExpr, b: FrontendExpr) -> FrontendExpr {
    prim(FrontendPrimOp::BitAnd, vec![a, b])
}

fn bit_or(a: FrontendExpr, b: FrontendExpr) -> FrontendExpr {
    prim(FrontendPrimOp::BitOr, vec![a, b])
}

fn shl(a: FrontendExpr, b: FrontendExpr) -> FrontendExpr {
    prim(FrontendPrimOp::Shl, vec![a, b])
}

fn lshr(a: FrontendExpr, b: FrontendExpr) -> FrontendExpr {
    prim(FrontendPrimOp::LShr, vec![a, b])
}

fn let_(name: &str, value: FrontendExpr, body: FrontendExpr) -> FrontendExpr {
    FrontendExpr::Let {
        name: name.to_owned(),
        value: Box::new(value),
        body: Box::new(body),
        purity: None,
    }
}

fn let_eff(name: &str, value: FrontendExpr, body: FrontendExpr) -> FrontendExpr {
    FrontendExpr::Let {
        name: name.to_owned(),
        value: Box::new(value),
        body: Box::new(body),
        purity: Some(Purity::MutOrHostEffect),
    }
}

fn if_(cond: FrontendExpr, then_br: FrontendExpr, else_br: FrontendExpr) -> FrontendExpr {
    FrontendExpr::If {
        cond: Box::new(cond),
        then_br: Box::new(then_br),
        else_br: Box::new(else_br),
    }
}

fn app(func: impl Into<String>, args: Vec<FrontendExpr>) -> FrontendExpr {
    FrontendExpr::App {
        func: func.into(),
        args,
        is_tail: false,
    }
}

fn call_closure(callee: FrontendExpr, args: Vec<FrontendExpr>) -> FrontendExpr {
    FrontendExpr::CallClosure {
        closure: Box::new(callee),
        args,
        is_tail: false,
    }
}

fn join(name: &str, params: &[&str], body: FrontendExpr, cont: FrontendExpr) -> FrontendExpr {
    FrontendExpr::Join {
        name: name.to_owned(),
        params: params.iter().map(|s| (*s).to_owned()).collect(),
        body: Box::new(body),
        cont: Box::new(cont),
    }
}

fn jump(name: &str, args: Vec<FrontendExpr>) -> FrontendExpr {
    FrontendExpr::Jump {
        name: name.to_owned(),
        args,
    }
}

fn make_con(tag: u32, ctor_name: &str, fields: Vec<FrontendExpr>) -> FrontendExpr {
    FrontendExpr::MakeCon {
        tag,
        ctor_name: ctor_name.to_owned(),
        fields,
    }
}

fn nil() -> FrontendExpr {
    make_con(0, "Nil", vec![])
}

fn cons(hd: FrontendExpr, tl: FrontendExpr) -> FrontendExpr {
    make_con(1, "Cons", vec![hd, tl])
}

fn nothing() -> FrontendExpr {
    make_con(0, "Nothing", vec![])
}

fn just(v: FrontendExpr) -> FrontendExpr {
    make_con(1, "Just", vec![v])
}

fn tuple2(a: FrontendExpr, b: FrontendExpr) -> FrontendExpr {
    make_con(0, "__Tuple2", vec![a, b])
}

fn ord_lt() -> FrontendExpr {
    make_con(0, "LT", vec![])
}

fn ord_eq() -> FrontendExpr {
    make_con(1, "EQ", vec![])
}

fn ord_gt() -> FrontendExpr {
    make_con(2, "GT", vec![])
}

fn case_list(
    scrutinee: FrontendExpr,
    nil_br: FrontendExpr,
    hd_var: &str,
    tl_var: &str,
    cons_br: FrontendExpr,
) -> FrontendExpr {
    FrontendExpr::Case {
        scrutinee: Box::new(scrutinee),
        alts: vec![
            FrontendAlt {
                tag: 0,
                ctor_name: "Nil".to_owned(),
                bindings: vec![],
                body: nil_br,
            },
            FrontendAlt {
                tag: 1,
                ctor_name: "Cons".to_owned(),
                bindings: vec![hd_var.to_owned(), tl_var.to_owned()],
                body: cons_br,
            },
        ],
        default: None,
    }
}

fn func(name: &str, params: &[&str], body: FrontendExpr) -> FrontendFunc {
    FrontendFunc {
        name: name.to_owned(),
        is_pub: false,
        params: params.iter().map(|s| (*s).to_owned()).collect(),
        param_types: vec![FrontendValType::Unknown; params.len()],
        ret_type: FrontendValType::Unknown,
        constraints: Vec::new(),
        erased_params: BTreeSet::new(),
        unique_params: BTreeSet::new(),
        assumes: Vec::new(),
        inline_hint: FrontendInlineHint::None,
        body,
    }
}

fn clamp(x: FrontendExpr, lo: FrontendExpr, hi: FrontendExpr) -> FrontendExpr {
    let_("__cx", x, {
        let_("__clo", lo, {
            let_(
                "__chi",
                hi,
                if_(
                    lt(var("__cx"), var("__clo")),
                    var("__clo"),
                    if_(gt(var("__cx"), var("__chi")), var("__chi"), var("__cx")),
                ),
            )
        })
    })
}

fn clamp_pos(x: FrontendExpr) -> FrontendExpr {
    let_("__cp", x, if_(lt(var("__cp"), int(0)), int(0), var("__cp")))
}

fn bytes_len(b: FrontendExpr) -> FrontendExpr {
    prim(FrontendPrimOp::BytesLen, vec![b])
}

fn bytes_new(n: FrontendExpr) -> FrontendExpr {
    prim(FrontendPrimOp::BytesNew, vec![n])
}

fn bytes_get(b: FrontendExpr, i: FrontendExpr) -> FrontendExpr {
    prim(FrontendPrimOp::BytesGet, vec![b, i])
}

fn bytes_set(b: FrontendExpr, i: FrontendExpr, v: FrontendExpr) -> FrontendExpr {
    prim(FrontendPrimOp::BytesSet, vec![b, i, v])
}

fn bytes_copy(
    dst: FrontendExpr,
    dst_off: FrontendExpr,
    src: FrontendExpr,
    src_off: FrontendExpr,
    len: FrontendExpr,
) -> FrontendExpr {
    prim(
        FrontendPrimOp::BytesCopy,
        vec![dst, dst_off, src, src_off, len],
    )
}

fn str_len(s: FrontendExpr) -> FrontendExpr {
    prim(FrontendPrimOp::StrLen, vec![s])
}

fn str_byte_at(s: FrontendExpr, i: FrontendExpr) -> FrontendExpr {
    prim(FrontendPrimOp::StrByteAt, vec![s, i])
}

fn str_slice(s: FrontendExpr, start: FrontendExpr, req_len: FrontendExpr) -> FrontendExpr {
    prim(FrontendPrimOp::StrSlice, vec![s, start, req_len])
}

fn char_to_str(cp: FrontendExpr) -> FrontendExpr {
    prim(FrontendPrimOp::CharToStr, vec![cp])
}

fn int_to_str(n: FrontendExpr) -> FrontendExpr {
    prim(FrontendPrimOp::IntToStr, vec![n])
}

/// The strings of the list `reversed`, joined from its end to its start.
fn concat_reversed(reversed: FrontendExpr) -> FrontendExpr {
    app(
        "__emet_text_concat",
        vec![app("__emet_list_prepend_reversed", vec![reversed, nil()])],
    )
}

fn str_append(a: FrontendExpr, b: FrontendExpr) -> FrontendExpr {
    prim(FrontendPrimOp::Append, vec![a, b])
}

fn str_eq(a: FrontendExpr, b: FrontendExpr) -> FrontendExpr {
    prim(FrontendPrimOp::StrEq, vec![a, b])
}

// ============================================================================
// Synthetic helper builders
// ============================================================================

fn build_helper(name: &str) -> Option<FrontendFunc> {
    Some(match name {
        // Basic closure wrappers
        "__emet_id" => func(name, &["x"], var("x")),
        "__emet_bytes_empty" => func(name, &[], bytes_new(int(0))),
        "__emet_bytes_length" => func(name, &["b"], bytes_len(var("b"))),
        "__emet_bytes_null" => func(name, &["b"], eq(bytes_len(var("b")), int(0))),
        "__emet_text_empty" => func(name, &[], str_lit("")),
        "__emet_text_singleton" => func(name, &["c"], char_to_str(var("c"))),
        "__emet_text_null" => func(name, &["s"], eq(str_len(var("s")), int(0))),
        "__emet_text_cons" => func(
            name,
            &["c", "s"],
            str_append(char_to_str(var("c")), var("s")),
        ),
        "__emet_text_snoc" => func(
            name,
            &["s", "c"],
            str_append(var("s"), char_to_str(var("c"))),
        ),
        "__emet_text_append" => func(name, &["a", "b"], str_append(var("a"), var("b"))),

        // Bytes helpers
        "__emet_bytes_singleton" => func(
            name,
            &["b"],
            let_(
                "out",
                bytes_new(int(1)),
                let_eff("_w", bytes_set(var("out"), int(0), var("b")), var("out")),
            ),
        ),
        "__emet_list_len" => func(
            name,
            &["xs"],
            join(
                "loop",
                &["cur", "acc"],
                case_list(
                    var("cur"),
                    var("acc"),
                    "_h",
                    "t",
                    jump("loop", vec![var("t"), add(var("acc"), int(1))]),
                ),
                jump("loop", vec![var("xs"), int(0)]),
            ),
        ),
        "__emet_bytes_from_list" => func(
            name,
            &["xs"],
            let_(
                "len",
                app("__emet_list_len", vec![var("xs")]),
                let_(
                    "out",
                    bytes_new(var("len")),
                    let_eff(
                        "_fill",
                        join(
                            "loop",
                            &["cur", "i"],
                            case_list(
                                var("cur"),
                                FrontendExpr::UnitLit,
                                "hd",
                                "tl",
                                let_eff(
                                    "_s",
                                    bytes_set(var("out"), var("i"), var("hd")),
                                    jump("loop", vec![var("tl"), add(var("i"), int(1))]),
                                ),
                            ),
                            jump("loop", vec![var("xs"), int(0)]),
                        ),
                        var("out"),
                    ),
                ),
            ),
        ),
        "__emet_bytes_to_list" => func(
            name,
            &["bs"],
            let_(
                "len",
                bytes_len(var("bs")),
                join(
                    "loop",
                    &["i", "acc"],
                    if_(
                        lt(var("i"), int(0)),
                        var("acc"),
                        jump(
                            "loop",
                            vec![
                                sub(var("i"), int(1)),
                                cons(bytes_get(var("bs"), var("i")), var("acc")),
                            ],
                        ),
                    ),
                    jump("loop", vec![sub(var("len"), int(1)), nil()]),
                ),
            ),
        ),
        "__emet_utf8_encode" => func(
            name,
            &["s"],
            let_(
                "len",
                str_len(var("s")),
                let_(
                    "out",
                    bytes_new(var("len")),
                    let_eff(
                        "_fill",
                        join(
                            "loop",
                            &["i"],
                            if_(
                                ge(var("i"), var("len")),
                                FrontendExpr::UnitLit,
                                let_eff(
                                    "_w",
                                    bytes_set(
                                        var("out"),
                                        var("i"),
                                        str_byte_at(var("s"), var("i")),
                                    ),
                                    jump("loop", vec![add(var("i"), int(1))]),
                                ),
                            ),
                            jump("loop", vec![int(0)]),
                        ),
                        var("out"),
                    ),
                ),
            ),
        ),
        "__emet_bytes_concat" => func(
            name,
            &["a", "b"],
            let_(
                "la",
                bytes_len(var("a")),
                let_(
                    "lb",
                    bytes_len(var("b")),
                    let_(
                        "out",
                        bytes_new(add(var("la"), var("lb"))),
                        let_eff(
                            "_c1",
                            bytes_copy(var("out"), int(0), var("a"), int(0), var("la")),
                            let_eff(
                                "_c2",
                                bytes_copy(var("out"), var("la"), var("b"), int(0), var("lb")),
                                var("out"),
                            ),
                        ),
                    ),
                ),
            ),
        ),
        "__emet_bytes_concat_list" => func(
            name,
            &["xs"],
            let_(
                "total",
                join(
                    "sum",
                    &["cur", "acc"],
                    case_list(
                        var("cur"),
                        var("acc"),
                        "hd",
                        "tl",
                        jump(
                            "sum",
                            vec![var("tl"), add(var("acc"), bytes_len(var("hd")))],
                        ),
                    ),
                    jump("sum", vec![var("xs"), int(0)]),
                ),
                let_(
                    "out",
                    bytes_new(var("total")),
                    let_eff(
                        "_copy",
                        join(
                            "copy",
                            &["cur", "off"],
                            case_list(
                                var("cur"),
                                FrontendExpr::UnitLit,
                                "hd",
                                "tl",
                                let_(
                                    "l",
                                    bytes_len(var("hd")),
                                    let_eff(
                                        "_cp",
                                        bytes_copy(
                                            var("out"),
                                            var("off"),
                                            var("hd"),
                                            int(0),
                                            var("l"),
                                        ),
                                        jump("copy", vec![var("tl"), add(var("off"), var("l"))]),
                                    ),
                                ),
                            ),
                            jump("copy", vec![var("xs"), int(0)]),
                        ),
                        var("out"),
                    ),
                ),
            ),
        ),
        "__emet_bytes_slice" => func(
            name,
            &["start", "end", "bs"],
            let_(
                "len",
                bytes_len(var("bs")),
                let_(
                    "s",
                    clamp(var("start"), int(0), var("len")),
                    let_(
                        "e",
                        clamp(var("end"), var("s"), var("len")),
                        let_(
                            "n",
                            sub(var("e"), var("s")),
                            let_(
                                "out",
                                bytes_new(var("n")),
                                let_eff(
                                    "_cp",
                                    bytes_copy(var("out"), int(0), var("bs"), var("s"), var("n")),
                                    var("out"),
                                ),
                            ),
                        ),
                    ),
                ),
            ),
        ),
        "__emet_bytes_index" => func(
            name,
            &["bs", "i"],
            let_(
                "len",
                bytes_len(var("bs")),
                if_(
                    lt(var("i"), int(0)),
                    nothing(),
                    if_(
                        ge(var("i"), var("len")),
                        nothing(),
                        just(bytes_get(var("bs"), var("i"))),
                    ),
                ),
            ),
        ),

        // ByteString helpers
        "__emet_bs_head" => func(
            name,
            &["bs"],
            if_(
                eq(bytes_len(var("bs")), int(0)),
                nothing(),
                just(bytes_get(var("bs"), int(0))),
            ),
        ),
        "__emet_bs_last" => func(
            name,
            &["bs"],
            let_(
                "len",
                bytes_len(var("bs")),
                if_(
                    eq(var("len"), int(0)),
                    nothing(),
                    just(bytes_get(var("bs"), sub(var("len"), int(1)))),
                ),
            ),
        ),
        "__emet_bs_tail" => func(
            name,
            &["bs"],
            let_(
                "len",
                bytes_len(var("bs")),
                if_(
                    eq(var("len"), int(0)),
                    nothing(),
                    just(app(
                        "__emet_bytes_slice",
                        vec![int(1), var("len"), var("bs")],
                    )),
                ),
            ),
        ),
        "__emet_bs_init" => func(
            name,
            &["bs"],
            let_(
                "len",
                bytes_len(var("bs")),
                if_(
                    eq(var("len"), int(0)),
                    nothing(),
                    just(app(
                        "__emet_bytes_slice",
                        vec![int(0), sub(var("len"), int(1)), var("bs")],
                    )),
                ),
            ),
        ),
        "__emet_bs_uncons" => func(
            name,
            &["bs"],
            let_(
                "len",
                bytes_len(var("bs")),
                if_(
                    eq(var("len"), int(0)),
                    nothing(),
                    just(tuple2(
                        bytes_get(var("bs"), int(0)),
                        app("__emet_bytes_slice", vec![int(1), var("len"), var("bs")]),
                    )),
                ),
            ),
        ),
        "__emet_bs_unsnoc" => func(
            name,
            &["bs"],
            let_(
                "len",
                bytes_len(var("bs")),
                if_(
                    eq(var("len"), int(0)),
                    nothing(),
                    just(tuple2(
                        app(
                            "__emet_bytes_slice",
                            vec![int(0), sub(var("len"), int(1)), var("bs")],
                        ),
                        bytes_get(var("bs"), sub(var("len"), int(1))),
                    )),
                ),
            ),
        ),
        "__emet_bs_cons" => func(
            name,
            &["b", "bs"],
            let_(
                "len",
                bytes_len(var("bs")),
                let_(
                    "out",
                    bytes_new(add(var("len"), int(1))),
                    let_eff(
                        "_w",
                        bytes_set(var("out"), int(0), var("b")),
                        let_eff(
                            "_cp",
                            bytes_copy(var("out"), int(1), var("bs"), int(0), var("len")),
                            var("out"),
                        ),
                    ),
                ),
            ),
        ),
        "__emet_bs_snoc" => func(
            name,
            &["bs", "b"],
            let_(
                "len",
                bytes_len(var("bs")),
                let_(
                    "out",
                    bytes_new(add(var("len"), int(1))),
                    let_eff(
                        "_cp",
                        bytes_copy(var("out"), int(0), var("bs"), int(0), var("len")),
                        let_eff(
                            "_w",
                            bytes_set(var("out"), var("len"), var("b")),
                            var("out"),
                        ),
                    ),
                ),
            ),
        ),
        "__emet_bs_intercalate" => func(
            name,
            &["sep", "xs"],
            case_list(
                var("xs"),
                bytes_new(int(0)),
                "hd0",
                "tl0",
                let_(
                    "slen",
                    bytes_len(var("sep")),
                    let_(
                        "total",
                        join(
                            "sum",
                            &["cur", "acc"],
                            case_list(
                                var("cur"),
                                var("acc"),
                                "hd",
                                "tl",
                                jump(
                                    "sum",
                                    vec![
                                        var("tl"),
                                        add(var("acc"), add(var("slen"), bytes_len(var("hd")))),
                                    ],
                                ),
                            ),
                            jump("sum", vec![var("tl0"), bytes_len(var("hd0"))]),
                        ),
                        let_(
                            "out",
                            bytes_new(var("total")),
                            let_(
                                "l0",
                                bytes_len(var("hd0")),
                                let_eff(
                                    "_c0",
                                    bytes_copy(var("out"), int(0), var("hd0"), int(0), var("l0")),
                                    let_eff(
                                        "_rest",
                                        join(
                                            "copy",
                                            &["cur", "off"],
                                            case_list(
                                                var("cur"),
                                                FrontendExpr::UnitLit,
                                                "hd",
                                                "tl",
                                                let_eff(
                                                    "_cs",
                                                    bytes_copy(
                                                        var("out"),
                                                        var("off"),
                                                        var("sep"),
                                                        int(0),
                                                        var("slen"),
                                                    ),
                                                    let_(
                                                        "l",
                                                        bytes_len(var("hd")),
                                                        let_eff(
                                                            "_ch",
                                                            bytes_copy(
                                                                var("out"),
                                                                add(var("off"), var("slen")),
                                                                var("hd"),
                                                                int(0),
                                                                var("l"),
                                                            ),
                                                            jump(
                                                                "copy",
                                                                vec![
                                                                    var("tl"),
                                                                    add(
                                                                        add(
                                                                            var("off"),
                                                                            var("slen"),
                                                                        ),
                                                                        var("l"),
                                                                    ),
                                                                ],
                                                            ),
                                                        ),
                                                    ),
                                                ),
                                            ),
                                            jump("copy", vec![var("tl0"), var("l0")]),
                                        ),
                                        var("out"),
                                    ),
                                ),
                            ),
                        ),
                    ),
                ),
            ),
        ),
        "__emet_bs_reverse" => func(
            name,
            &["bs"],
            let_(
                "len",
                bytes_len(var("bs")),
                let_(
                    "out",
                    bytes_new(var("len")),
                    let_eff(
                        "_fill",
                        join(
                            "loop",
                            &["i"],
                            if_(
                                ge(var("i"), var("len")),
                                FrontendExpr::UnitLit,
                                let_eff(
                                    "_w",
                                    bytes_set(
                                        var("out"),
                                        var("i"),
                                        bytes_get(
                                            var("bs"),
                                            sub(sub(var("len"), int(1)), var("i")),
                                        ),
                                    ),
                                    jump("loop", vec![add(var("i"), int(1))]),
                                ),
                            ),
                            jump("loop", vec![int(0)]),
                        ),
                        var("out"),
                    ),
                ),
            ),
        ),
        "__emet_bs_map" => func(
            name,
            &["f", "bs"],
            let_(
                "len",
                bytes_len(var("bs")),
                let_(
                    "out",
                    bytes_new(var("len")),
                    let_eff(
                        "_fill",
                        join(
                            "loop",
                            &["i"],
                            if_(
                                ge(var("i"), var("len")),
                                FrontendExpr::UnitLit,
                                let_eff(
                                    "_w",
                                    bytes_set(
                                        var("out"),
                                        var("i"),
                                        call_closure(
                                            var("f"),
                                            vec![bytes_get(var("bs"), var("i"))],
                                        ),
                                    ),
                                    jump("loop", vec![add(var("i"), int(1))]),
                                ),
                            ),
                            jump("loop", vec![int(0)]),
                        ),
                        var("out"),
                    ),
                ),
            ),
        ),
        "__emet_bs_filter" => func(
            name,
            &["p", "bs"],
            let_(
                "len",
                bytes_len(var("bs")),
                let_(
                    "buf",
                    bytes_new(var("len")),
                    let_(
                        "k",
                        join(
                            "loop",
                            &["i", "k"],
                            if_(
                                ge(var("i"), var("len")),
                                var("k"),
                                let_(
                                    "b",
                                    bytes_get(var("bs"), var("i")),
                                    if_(
                                        call_closure(var("p"), vec![var("b")]),
                                        let_eff(
                                            "_w",
                                            bytes_set(var("buf"), var("k"), var("b")),
                                            jump(
                                                "loop",
                                                vec![add(var("i"), int(1)), add(var("k"), int(1))],
                                            ),
                                        ),
                                        jump("loop", vec![add(var("i"), int(1)), var("k")]),
                                    ),
                                ),
                            ),
                            jump("loop", vec![int(0), int(0)]),
                        ),
                        app("__emet_bytes_slice", vec![int(0), var("k"), var("buf")]),
                    ),
                ),
            ),
        ),
        "__emet_bs_foldl" => func(
            name,
            &["f", "acc", "bs"],
            let_(
                "len",
                bytes_len(var("bs")),
                join(
                    "loop",
                    &["i", "a"],
                    if_(
                        ge(var("i"), var("len")),
                        var("a"),
                        jump(
                            "loop",
                            vec![
                                add(var("i"), int(1)),
                                call_closure(
                                    var("f"),
                                    vec![var("a"), bytes_get(var("bs"), var("i"))],
                                ),
                            ],
                        ),
                    ),
                    jump("loop", vec![int(0), var("acc")]),
                ),
            ),
        ),
        "__emet_bs_foldr" => func(
            name,
            &["f", "acc", "bs"],
            let_(
                "len",
                bytes_len(var("bs")),
                join(
                    "loop",
                    &["i", "a"],
                    if_(
                        lt(var("i"), int(0)),
                        var("a"),
                        jump(
                            "loop",
                            vec![
                                sub(var("i"), int(1)),
                                call_closure(
                                    var("f"),
                                    vec![bytes_get(var("bs"), var("i")), var("a")],
                                ),
                            ],
                        ),
                    ),
                    jump("loop", vec![sub(var("len"), int(1)), var("acc")]),
                ),
            ),
        ),
        "__emet_bs_any" => func(
            name,
            &["p", "bs"],
            let_(
                "len",
                bytes_len(var("bs")),
                join(
                    "loop",
                    &["i"],
                    if_(
                        ge(var("i"), var("len")),
                        bool_lit(false),
                        if_(
                            call_closure(var("p"), vec![bytes_get(var("bs"), var("i"))]),
                            bool_lit(true),
                            jump("loop", vec![add(var("i"), int(1))]),
                        ),
                    ),
                    jump("loop", vec![int(0)]),
                ),
            ),
        ),
        "__emet_bs_all" => func(
            name,
            &["p", "bs"],
            let_(
                "len",
                bytes_len(var("bs")),
                join(
                    "loop",
                    &["i"],
                    if_(
                        ge(var("i"), var("len")),
                        bool_lit(true),
                        if_(
                            call_closure(var("p"), vec![bytes_get(var("bs"), var("i"))]),
                            jump("loop", vec![add(var("i"), int(1))]),
                            bool_lit(false),
                        ),
                    ),
                    jump("loop", vec![int(0)]),
                ),
            ),
        ),
        "__emet_bs_elem" => func(
            name,
            &["target", "bs"],
            let_(
                "len",
                bytes_len(var("bs")),
                join(
                    "loop",
                    &["i"],
                    if_(
                        ge(var("i"), var("len")),
                        bool_lit(false),
                        if_(
                            eq(bytes_get(var("bs"), var("i")), var("target")),
                            bool_lit(true),
                            jump("loop", vec![add(var("i"), int(1))]),
                        ),
                    ),
                    jump("loop", vec![int(0)]),
                ),
            ),
        ),
        "__emet_bs_not_elem" => func(
            name,
            &["target", "bs"],
            if_(
                app("__emet_bs_elem", vec![var("target"), var("bs")]),
                bool_lit(false),
                bool_lit(true),
            ),
        ),
        "__emet_bs_find" => func(
            name,
            &["p", "bs"],
            let_(
                "len",
                bytes_len(var("bs")),
                join(
                    "loop",
                    &["i"],
                    if_(
                        ge(var("i"), var("len")),
                        nothing(),
                        let_(
                            "b",
                            bytes_get(var("bs"), var("i")),
                            if_(
                                call_closure(var("p"), vec![var("b")]),
                                just(var("b")),
                                jump("loop", vec![add(var("i"), int(1))]),
                            ),
                        ),
                    ),
                    jump("loop", vec![int(0)]),
                ),
            ),
        ),
        "__emet_bs_partition" => func(
            name,
            &["p", "bs"],
            let_(
                "len",
                bytes_len(var("bs")),
                let_(
                    "ybuf",
                    bytes_new(var("len")),
                    let_(
                        "nbuf",
                        bytes_new(var("len")),
                        join(
                            "loop",
                            &["i", "ky", "kn"],
                            if_(
                                ge(var("i"), var("len")),
                                tuple2(
                                    app("__emet_bytes_slice", vec![int(0), var("ky"), var("ybuf")]),
                                    app("__emet_bytes_slice", vec![int(0), var("kn"), var("nbuf")]),
                                ),
                                let_(
                                    "b",
                                    bytes_get(var("bs"), var("i")),
                                    if_(
                                        call_closure(var("p"), vec![var("b")]),
                                        let_eff(
                                            "_wy",
                                            bytes_set(var("ybuf"), var("ky"), var("b")),
                                            jump(
                                                "loop",
                                                vec![
                                                    add(var("i"), int(1)),
                                                    add(var("ky"), int(1)),
                                                    var("kn"),
                                                ],
                                            ),
                                        ),
                                        let_eff(
                                            "_wn",
                                            bytes_set(var("nbuf"), var("kn"), var("b")),
                                            jump(
                                                "loop",
                                                vec![
                                                    add(var("i"), int(1)),
                                                    var("ky"),
                                                    add(var("kn"), int(1)),
                                                ],
                                            ),
                                        ),
                                    ),
                                ),
                            ),
                            jump("loop", vec![int(0), int(0), int(0)]),
                        ),
                    ),
                ),
            ),
        ),
        "__emet_bs_take" => func(
            name,
            &["n", "bs"],
            app(
                "__emet_bytes_slice",
                vec![int(0), clamp_pos(var("n")), var("bs")],
            ),
        ),
        "__emet_bs_drop" => func(
            name,
            &["n", "bs"],
            app(
                "__emet_bytes_slice",
                vec![clamp_pos(var("n")), bytes_len(var("bs")), var("bs")],
            ),
        ),
        "__emet_bs_split_at" => func(
            name,
            &["n", "bs"],
            let_(
                "k",
                clamp_pos(var("n")),
                tuple2(
                    app("__emet_bytes_slice", vec![int(0), var("k"), var("bs")]),
                    app(
                        "__emet_bytes_slice",
                        vec![var("k"), bytes_len(var("bs")), var("bs")],
                    ),
                ),
            ),
        ),
        "__emet_bs_prefix_len_while" => func(
            name,
            &["p", "bs", "want"],
            let_(
                "len",
                bytes_len(var("bs")),
                join(
                    "loop",
                    &["i"],
                    if_(
                        ge(var("i"), var("len")),
                        var("len"),
                        if_(
                            eq(
                                call_closure(var("p"), vec![bytes_get(var("bs"), var("i"))]),
                                var("want"),
                            ),
                            jump("loop", vec![add(var("i"), int(1))]),
                            var("i"),
                        ),
                    ),
                    jump("loop", vec![int(0)]),
                ),
            ),
        ),
        "__emet_bs_take_while" => func(
            name,
            &["p", "bs"],
            let_(
                "k",
                app(
                    "__emet_bs_prefix_len_while",
                    vec![var("p"), var("bs"), bool_lit(true)],
                ),
                app("__emet_bytes_slice", vec![int(0), var("k"), var("bs")]),
            ),
        ),
        "__emet_bs_drop_while" => func(
            name,
            &["p", "bs"],
            let_(
                "k",
                app(
                    "__emet_bs_prefix_len_while",
                    vec![var("p"), var("bs"), bool_lit(true)],
                ),
                app(
                    "__emet_bytes_slice",
                    vec![var("k"), bytes_len(var("bs")), var("bs")],
                ),
            ),
        ),
        "__emet_bs_span" => func(
            name,
            &["p", "bs"],
            let_(
                "k",
                app(
                    "__emet_bs_prefix_len_while",
                    vec![var("p"), var("bs"), bool_lit(true)],
                ),
                tuple2(
                    app("__emet_bytes_slice", vec![int(0), var("k"), var("bs")]),
                    app(
                        "__emet_bytes_slice",
                        vec![var("k"), bytes_len(var("bs")), var("bs")],
                    ),
                ),
            ),
        ),
        "__emet_bs_break" => func(
            name,
            &["p", "bs"],
            let_(
                "k",
                app(
                    "__emet_bs_prefix_len_while",
                    vec![var("p"), var("bs"), bool_lit(false)],
                ),
                tuple2(
                    app("__emet_bytes_slice", vec![int(0), var("k"), var("bs")]),
                    app(
                        "__emet_bytes_slice",
                        vec![var("k"), bytes_len(var("bs")), var("bs")],
                    ),
                ),
            ),
        ),
        "__emet_bs_split" => func(
            name,
            &["sep", "bs"],
            let_(
                "len",
                bytes_len(var("bs")),
                if_(
                    eq(var("len"), int(0)),
                    nil(),
                    join(
                        "loop",
                        &["i", "end", "acc"],
                        if_(
                            lt(var("i"), int(0)),
                            cons(
                                app("__emet_bytes_slice", vec![int(0), var("end"), var("bs")]),
                                var("acc"),
                            ),
                            if_(
                                eq(bytes_get(var("bs"), var("i")), var("sep")),
                                jump(
                                    "loop",
                                    vec![
                                        sub(var("i"), int(1)),
                                        var("i"),
                                        cons(
                                            app(
                                                "__emet_bytes_slice",
                                                vec![add(var("i"), int(1)), var("end"), var("bs")],
                                            ),
                                            var("acc"),
                                        ),
                                    ],
                                ),
                                jump("loop", vec![sub(var("i"), int(1)), var("end"), var("acc")]),
                            ),
                        ),
                        jump("loop", vec![sub(var("len"), int(1)), var("len"), nil()]),
                    ),
                ),
            ),
        ),
        "__emet_bs_split_with" => func(
            name,
            &["p", "bs"],
            let_(
                "len",
                bytes_len(var("bs")),
                if_(
                    eq(var("len"), int(0)),
                    nil(),
                    join(
                        "loop",
                        &["i", "end", "acc"],
                        if_(
                            lt(var("i"), int(0)),
                            cons(
                                app("__emet_bytes_slice", vec![int(0), var("end"), var("bs")]),
                                var("acc"),
                            ),
                            if_(
                                call_closure(var("p"), vec![bytes_get(var("bs"), var("i"))]),
                                jump(
                                    "loop",
                                    vec![
                                        sub(var("i"), int(1)),
                                        var("i"),
                                        cons(
                                            app(
                                                "__emet_bytes_slice",
                                                vec![add(var("i"), int(1)), var("end"), var("bs")],
                                            ),
                                            var("acc"),
                                        ),
                                    ],
                                ),
                                jump("loop", vec![sub(var("i"), int(1)), var("end"), var("acc")]),
                            ),
                        ),
                        jump("loop", vec![sub(var("len"), int(1)), var("len"), nil()]),
                    ),
                ),
            ),
        ),
        "__emet_bs_eq_at" => func(
            name,
            &["needle", "bs", "off"],
            let_(
                "nlen",
                bytes_len(var("needle")),
                join(
                    "loop",
                    &["i"],
                    if_(
                        ge(var("i"), var("nlen")),
                        bool_lit(true),
                        if_(
                            eq(
                                bytes_get(var("needle"), var("i")),
                                bytes_get(var("bs"), add(var("off"), var("i"))),
                            ),
                            jump("loop", vec![add(var("i"), int(1))]),
                            bool_lit(false),
                        ),
                    ),
                    jump("loop", vec![int(0)]),
                ),
            ),
        ),
        "__emet_bs_is_prefix_of" => func(
            name,
            &["needle", "bs"],
            let_(
                "nl",
                bytes_len(var("needle")),
                let_(
                    "bl",
                    bytes_len(var("bs")),
                    if_(
                        gt(var("nl"), var("bl")),
                        bool_lit(false),
                        app("__emet_bs_eq_at", vec![var("needle"), var("bs"), int(0)]),
                    ),
                ),
            ),
        ),
        "__emet_bs_is_suffix_of" => func(
            name,
            &["needle", "bs"],
            let_(
                "nl",
                bytes_len(var("needle")),
                let_(
                    "bl",
                    bytes_len(var("bs")),
                    if_(
                        gt(var("nl"), var("bl")),
                        bool_lit(false),
                        app(
                            "__emet_bs_eq_at",
                            vec![var("needle"), var("bs"), sub(var("bl"), var("nl"))],
                        ),
                    ),
                ),
            ),
        ),
        "__emet_bs_is_infix_of" => func(
            name,
            &["needle", "bs"],
            let_(
                "nl",
                bytes_len(var("needle")),
                let_(
                    "bl",
                    bytes_len(var("bs")),
                    if_(
                        eq(var("nl"), int(0)),
                        bool_lit(true),
                        if_(
                            gt(var("nl"), var("bl")),
                            bool_lit(false),
                            let_(
                                "limit",
                                sub(var("bl"), var("nl")),
                                join(
                                    "loop",
                                    &["off"],
                                    if_(
                                        gt(var("off"), var("limit")),
                                        bool_lit(false),
                                        if_(
                                            app(
                                                "__emet_bs_eq_at",
                                                vec![var("needle"), var("bs"), var("off")],
                                            ),
                                            bool_lit(true),
                                            jump("loop", vec![add(var("off"), int(1))]),
                                        ),
                                    ),
                                    jump("loop", vec![int(0)]),
                                ),
                            ),
                        ),
                    ),
                ),
            ),
        ),
        "__emet_bs_strip_prefix" => func(
            name,
            &["needle", "bs"],
            if_(
                app("__emet_bs_is_prefix_of", vec![var("needle"), var("bs")]),
                just(app(
                    "__emet_bytes_slice",
                    vec![bytes_len(var("needle")), bytes_len(var("bs")), var("bs")],
                )),
                nothing(),
            ),
        ),
        "__emet_bs_strip_suffix" => func(
            name,
            &["needle", "bs"],
            if_(
                app("__emet_bs_is_suffix_of", vec![var("needle"), var("bs")]),
                just(app(
                    "__emet_bytes_slice",
                    vec![
                        int(0),
                        sub(bytes_len(var("bs")), bytes_len(var("needle"))),
                        var("bs"),
                    ],
                )),
                nothing(),
            ),
        ),
        "__emet_bs_compare" => func(
            name,
            &["a", "b"],
            let_(
                "la",
                bytes_len(var("a")),
                let_(
                    "lb",
                    bytes_len(var("b")),
                    let_(
                        "minl",
                        if_(lt(var("la"), var("lb")), var("la"), var("lb")),
                        join(
                            "loop",
                            &["i"],
                            if_(
                                ge(var("i"), var("minl")),
                                if_(
                                    lt(var("la"), var("lb")),
                                    int(-1),
                                    if_(gt(var("la"), var("lb")), int(1), int(0)),
                                ),
                                let_(
                                    "ba",
                                    bytes_get(var("a"), var("i")),
                                    let_(
                                        "bb",
                                        bytes_get(var("b"), var("i")),
                                        if_(
                                            lt(var("ba"), var("bb")),
                                            int(-1),
                                            if_(
                                                gt(var("ba"), var("bb")),
                                                int(1),
                                                jump("loop", vec![add(var("i"), int(1))]),
                                            ),
                                        ),
                                    ),
                                ),
                            ),
                            jump("loop", vec![int(0)]),
                        ),
                    ),
                ),
            ),
        ),
        "__emet_bs_ordering" => func(
            name,
            &["a", "b"],
            let_(
                "c",
                app("__emet_bs_compare", vec![var("a"), var("b")]),
                if_(
                    lt(var("c"), int(0)),
                    ord_lt(),
                    if_(gt(var("c"), int(0)), ord_gt(), ord_eq()),
                ),
            ),
        ),
        "__emet_bs_min" => func(
            name,
            &["a", "b"],
            if_(
                le(app("__emet_bs_compare", vec![var("a"), var("b")]), int(0)),
                var("a"),
                var("b"),
            ),
        ),
        "__emet_bs_max" => func(
            name,
            &["a", "b"],
            if_(
                ge(app("__emet_bs_compare", vec![var("a"), var("b")]), int(0)),
                var("a"),
                var("b"),
            ),
        ),
        "__emet_bs_show" => func(
            name,
            &["bs"],
            let_(
                "len",
                bytes_len(var("bs")),
                if_(
                    eq(var("len"), int(0)),
                    str_lit("ByteString []"),
                    let_(
                        "body",
                        join(
                            "loop",
                            &["i", "acc"],
                            if_(
                                ge(var("i"), var("len")),
                                var("acc"),
                                let_(
                                    "part",
                                    int_to_str(bytes_get(var("bs"), var("i"))),
                                    let_(
                                        "next",
                                        if_(
                                            eq(var("i"), int(0)),
                                            var("part"),
                                            str_append(
                                                var("acc"),
                                                str_append(str_lit(", "), var("part")),
                                            ),
                                        ),
                                        jump("loop", vec![add(var("i"), int(1)), var("next")]),
                                    ),
                                ),
                            ),
                            jump("loop", vec![int(0), str_lit("")]),
                        ),
                        str_append(
                            str_lit("ByteString ["),
                            str_append(var("body"), str_lit("]")),
                        ),
                    ),
                ),
            ),
        ),

        // UTF-8 decoding helpers
        "__emet_utf8_decode_strict" => build_utf8_decode_strict(),
        "__emet_utf8_decode_lenient" => build_utf8_decode_lenient(),
        "__emet_utf8_char_width" => func(
            name,
            &["b"],
            if_(
                lt(var("b"), int(0x80)),
                int(1),
                if_(
                    lt(var("b"), int(0xE0)),
                    int(2),
                    if_(lt(var("b"), int(0xF0)), int(3), int(4)),
                ),
            ),
        ),
        "__emet_utf8_decode_at" => build_utf8_decode_at(),
        "__emet_utf8_prev_start" => func(
            name,
            &["s", "end"],
            join(
                "loop",
                &["p"],
                if_(
                    le(var("p"), int(0)),
                    int(0),
                    if_(
                        eq(
                            bit_and(str_byte_at(var("s"), var("p")), int(0xC0)),
                            int(0x80),
                        ),
                        jump("loop", vec![sub(var("p"), int(1))]),
                        var("p"),
                    ),
                ),
                jump("loop", vec![sub(var("end"), int(1))]),
            ),
        ),

        // Text helpers
        "__emet_text_length" => func(
            name,
            &["s"],
            let_(
                "len",
                str_len(var("s")),
                join(
                    "loop",
                    &["i", "cnt"],
                    if_(
                        ge(var("i"), var("len")),
                        var("cnt"),
                        let_(
                            "w",
                            app(
                                "__emet_utf8_char_width",
                                vec![str_byte_at(var("s"), var("i"))],
                            ),
                            jump(
                                "loop",
                                vec![add(var("i"), var("w")), add(var("cnt"), int(1))],
                            ),
                        ),
                    ),
                    jump("loop", vec![int(0), int(0)]),
                ),
            ),
        ),
        "__emet_text_compare_length" => func(
            name,
            &["s", "n"],
            if_(
                lt(var("n"), int(0)),
                ord_gt(),
                let_(
                    "len",
                    str_len(var("s")),
                    join(
                        "loop",
                        &["i", "cnt"],
                        if_(
                            ge(var("i"), var("len")),
                            if_(
                                lt(var("cnt"), var("n")),
                                ord_lt(),
                                if_(eq(var("cnt"), var("n")), ord_eq(), ord_gt()),
                            ),
                            if_(
                                gt(var("cnt"), var("n")),
                                ord_gt(),
                                let_(
                                    "w",
                                    app(
                                        "__emet_utf8_char_width",
                                        vec![str_byte_at(var("s"), var("i"))],
                                    ),
                                    jump(
                                        "loop",
                                        vec![add(var("i"), var("w")), add(var("cnt"), int(1))],
                                    ),
                                ),
                            ),
                        ),
                        jump("loop", vec![int(0), int(0)]),
                    ),
                ),
            ),
        ),
        "__emet_text_head" => func(
            name,
            &["s"],
            if_(
                eq(str_len(var("s")), int(0)),
                nothing(),
                just(app("__emet_utf8_decode_at", vec![var("s"), int(0)])),
            ),
        ),
        "__emet_text_last" => func(
            name,
            &["s"],
            let_(
                "len",
                str_len(var("s")),
                if_(
                    eq(var("len"), int(0)),
                    nothing(),
                    let_(
                        "p",
                        app("__emet_utf8_prev_start", vec![var("s"), var("len")]),
                        just(app("__emet_utf8_decode_at", vec![var("s"), var("p")])),
                    ),
                ),
            ),
        ),
        "__emet_text_tail" => func(
            name,
            &["s"],
            let_(
                "len",
                str_len(var("s")),
                if_(
                    eq(var("len"), int(0)),
                    nothing(),
                    let_(
                        "w",
                        app(
                            "__emet_utf8_char_width",
                            vec![str_byte_at(var("s"), int(0))],
                        ),
                        just(str_slice(var("s"), var("w"), sub(var("len"), var("w")))),
                    ),
                ),
            ),
        ),
        "__emet_text_init" => func(
            name,
            &["s"],
            let_(
                "len",
                str_len(var("s")),
                if_(
                    eq(var("len"), int(0)),
                    nothing(),
                    let_(
                        "p",
                        app("__emet_utf8_prev_start", vec![var("s"), var("len")]),
                        just(str_slice(var("s"), int(0), var("p"))),
                    ),
                ),
            ),
        ),
        "__emet_text_uncons" => func(
            name,
            &["s"],
            let_(
                "len",
                str_len(var("s")),
                if_(
                    eq(var("len"), int(0)),
                    nothing(),
                    let_(
                        "w",
                        app(
                            "__emet_utf8_char_width",
                            vec![str_byte_at(var("s"), int(0))],
                        ),
                        just(tuple2(
                            app("__emet_utf8_decode_at", vec![var("s"), int(0)]),
                            str_slice(var("s"), var("w"), sub(var("len"), var("w"))),
                        )),
                    ),
                ),
            ),
        ),
        "__emet_text_unsnoc" => func(
            name,
            &["s"],
            let_(
                "len",
                str_len(var("s")),
                if_(
                    eq(var("len"), int(0)),
                    nothing(),
                    let_(
                        "p",
                        app("__emet_utf8_prev_start", vec![var("s"), var("len")]),
                        just(tuple2(
                            str_slice(var("s"), int(0), var("p")),
                            app("__emet_utf8_decode_at", vec![var("s"), var("p")]),
                        )),
                    ),
                ),
            ),
        ),
        "__emet_text_index" => func(
            name,
            &["s", "idx"],
            if_(
                lt(var("idx"), int(0)),
                nothing(),
                let_(
                    "len",
                    str_len(var("s")),
                    join(
                        "loop",
                        &["i", "k"],
                        if_(
                            ge(var("i"), var("len")),
                            nothing(),
                            if_(
                                eq(var("k"), var("idx")),
                                just(app("__emet_utf8_decode_at", vec![var("s"), var("i")])),
                                let_(
                                    "w",
                                    app(
                                        "__emet_utf8_char_width",
                                        vec![str_byte_at(var("s"), var("i"))],
                                    ),
                                    jump(
                                        "loop",
                                        vec![add(var("i"), var("w")), add(var("k"), int(1))],
                                    ),
                                ),
                            ),
                        ),
                        jump("loop", vec![int(0), int(0)]),
                    ),
                ),
            ),
        ),
        // Joins neighbours until one string is left. Appending each string to the result
        // would copy the result for each of them.
        "__emet_text_concat" => func(
            name,
            &["xs"],
            join(
                "loop",
                &["cur", "acc"],
                case_list(
                    var("cur"),
                    case_list(
                        var("acc"),
                        str_lit(""),
                        "only",
                        "more",
                        case_list(
                            var("more"),
                            var("only"),
                            "_next",
                            "_rest",
                            jump(
                                "loop",
                                vec![
                                    app("__emet_list_prepend_reversed", vec![var("acc"), nil()]),
                                    nil(),
                                ],
                            ),
                        ),
                    ),
                    "hd",
                    "tl",
                    case_list(
                        var("tl"),
                        jump("loop", vec![nil(), cons(var("hd"), var("acc"))]),
                        "hd2",
                        "tl2",
                        jump(
                            "loop",
                            vec![
                                var("tl2"),
                                cons(str_append(var("hd"), var("hd2")), var("acc")),
                            ],
                        ),
                    ),
                ),
                jump("loop", vec![var("xs"), nil()]),
            ),
        ),
        "__emet_text_intercalate" => func(
            name,
            &["sep", "xs"],
            case_list(
                var("xs"),
                str_lit(""),
                "hd0",
                "tl0",
                join(
                    "loop",
                    &["cur", "acc"],
                    case_list(
                        var("cur"),
                        concat_reversed(var("acc")),
                        "hd",
                        "tl",
                        jump(
                            "loop",
                            vec![var("tl"), cons(var("hd"), cons(var("sep"), var("acc")))],
                        ),
                    ),
                    jump("loop", vec![var("tl0"), cons(var("hd0"), nil())]),
                ),
            ),
        ),
        "__emet_text_reverse" => func(
            name,
            &["s"],
            let_(
                "len",
                str_len(var("s")),
                join(
                    "loop",
                    &["i", "acc"],
                    if_(
                        ge(var("i"), var("len")),
                        app("__emet_text_concat", vec![var("acc")]),
                        let_(
                            "w",
                            app(
                                "__emet_utf8_char_width",
                                vec![str_byte_at(var("s"), var("i"))],
                            ),
                            jump(
                                "loop",
                                vec![
                                    add(var("i"), var("w")),
                                    cons(str_slice(var("s"), var("i"), var("w")), var("acc")),
                                ],
                            ),
                        ),
                    ),
                    jump("loop", vec![int(0), nil()]),
                ),
            ),
        ),
        "__emet_text_map" => func(
            name,
            &["f", "s"],
            let_(
                "len",
                str_len(var("s")),
                join(
                    "loop",
                    &["i", "acc"],
                    if_(
                        ge(var("i"), var("len")),
                        var("acc"),
                        let_(
                            "w",
                            app(
                                "__emet_utf8_char_width",
                                vec![str_byte_at(var("s"), var("i"))],
                            ),
                            let_(
                                "ch",
                                app("__emet_utf8_decode_at", vec![var("s"), var("i")]),
                                let_(
                                    "mapped",
                                    char_to_str(call_closure(var("f"), vec![var("ch")])),
                                    jump(
                                        "loop",
                                        vec![
                                            add(var("i"), var("w")),
                                            str_append(var("acc"), var("mapped")),
                                        ],
                                    ),
                                ),
                            ),
                        ),
                    ),
                    jump("loop", vec![int(0), str_lit("")]),
                ),
            ),
        ),
        "__emet_text_filter" => func(
            name,
            &["p", "s"],
            let_(
                "len",
                str_len(var("s")),
                join(
                    "loop",
                    &["i", "acc"],
                    if_(
                        ge(var("i"), var("len")),
                        var("acc"),
                        let_(
                            "w",
                            app(
                                "__emet_utf8_char_width",
                                vec![str_byte_at(var("s"), var("i"))],
                            ),
                            let_(
                                "ch",
                                app("__emet_utf8_decode_at", vec![var("s"), var("i")]),
                                let_(
                                    "next",
                                    if_(
                                        call_closure(var("p"), vec![var("ch")]),
                                        str_append(
                                            var("acc"),
                                            str_slice(var("s"), var("i"), var("w")),
                                        ),
                                        var("acc"),
                                    ),
                                    jump("loop", vec![add(var("i"), var("w")), var("next")]),
                                ),
                            ),
                        ),
                    ),
                    jump("loop", vec![int(0), str_lit("")]),
                ),
            ),
        ),
        "__emet_text_foldl" => func(
            name,
            &["f", "acc", "s"],
            let_(
                "len",
                str_len(var("s")),
                join(
                    "loop",
                    &["i", "a"],
                    if_(
                        ge(var("i"), var("len")),
                        var("a"),
                        let_(
                            "w",
                            app(
                                "__emet_utf8_char_width",
                                vec![str_byte_at(var("s"), var("i"))],
                            ),
                            let_(
                                "ch",
                                app("__emet_utf8_decode_at", vec![var("s"), var("i")]),
                                jump(
                                    "loop",
                                    vec![
                                        add(var("i"), var("w")),
                                        call_closure(var("f"), vec![var("a"), var("ch")]),
                                    ],
                                ),
                            ),
                        ),
                    ),
                    jump("loop", vec![int(0), var("acc")]),
                ),
            ),
        ),
        "__emet_text_foldr" => func(
            name,
            &["f", "acc", "s"],
            join(
                "loop",
                &["end", "a"],
                if_(
                    le(var("end"), int(0)),
                    var("a"),
                    let_(
                        "p",
                        app("__emet_utf8_prev_start", vec![var("s"), var("end")]),
                        let_(
                            "ch",
                            app("__emet_utf8_decode_at", vec![var("s"), var("p")]),
                            jump(
                                "loop",
                                vec![var("p"), call_closure(var("f"), vec![var("ch"), var("a")])],
                            ),
                        ),
                    ),
                ),
                jump("loop", vec![str_len(var("s")), var("acc")]),
            ),
        ),
        "__emet_text_any" => func(
            name,
            &["p", "s"],
            let_(
                "len",
                str_len(var("s")),
                join(
                    "loop",
                    &["i"],
                    if_(
                        ge(var("i"), var("len")),
                        bool_lit(false),
                        let_(
                            "w",
                            app(
                                "__emet_utf8_char_width",
                                vec![str_byte_at(var("s"), var("i"))],
                            ),
                            let_(
                                "ch",
                                app("__emet_utf8_decode_at", vec![var("s"), var("i")]),
                                if_(
                                    call_closure(var("p"), vec![var("ch")]),
                                    bool_lit(true),
                                    jump("loop", vec![add(var("i"), var("w"))]),
                                ),
                            ),
                        ),
                    ),
                    jump("loop", vec![int(0)]),
                ),
            ),
        ),
        "__emet_text_all" => func(
            name,
            &["p", "s"],
            let_(
                "len",
                str_len(var("s")),
                join(
                    "loop",
                    &["i"],
                    if_(
                        ge(var("i"), var("len")),
                        bool_lit(true),
                        let_(
                            "w",
                            app(
                                "__emet_utf8_char_width",
                                vec![str_byte_at(var("s"), var("i"))],
                            ),
                            let_(
                                "ch",
                                app("__emet_utf8_decode_at", vec![var("s"), var("i")]),
                                if_(
                                    call_closure(var("p"), vec![var("ch")]),
                                    jump("loop", vec![add(var("i"), var("w"))]),
                                    bool_lit(false),
                                ),
                            ),
                        ),
                    ),
                    jump("loop", vec![int(0)]),
                ),
            ),
        ),
        "__emet_text_find" => func(
            name,
            &["p", "s"],
            let_(
                "len",
                str_len(var("s")),
                join(
                    "loop",
                    &["i"],
                    if_(
                        ge(var("i"), var("len")),
                        nothing(),
                        let_(
                            "w",
                            app(
                                "__emet_utf8_char_width",
                                vec![str_byte_at(var("s"), var("i"))],
                            ),
                            let_(
                                "ch",
                                app("__emet_utf8_decode_at", vec![var("s"), var("i")]),
                                if_(
                                    call_closure(var("p"), vec![var("ch")]),
                                    just(var("ch")),
                                    jump("loop", vec![add(var("i"), var("w"))]),
                                ),
                            ),
                        ),
                    ),
                    jump("loop", vec![int(0)]),
                ),
            ),
        ),
        "__emet_text_advance_chars" => func(
            name,
            &["s", "pos", "n"],
            if_(
                le(var("n"), int(0)),
                var("pos"),
                let_(
                    "len",
                    str_len(var("s")),
                    join(
                        "loop",
                        &["i", "k"],
                        if_(
                            ge(var("i"), var("len")),
                            var("len"),
                            if_(
                                ge(var("k"), var("n")),
                                var("i"),
                                let_(
                                    "w",
                                    app(
                                        "__emet_utf8_char_width",
                                        vec![str_byte_at(var("s"), var("i"))],
                                    ),
                                    jump(
                                        "loop",
                                        vec![add(var("i"), var("w")), add(var("k"), int(1))],
                                    ),
                                ),
                            ),
                        ),
                        jump("loop", vec![var("pos"), int(0)]),
                    ),
                ),
            ),
        ),
        "__emet_text_nth_byte_pos" => func(
            name,
            &["s", "n"],
            app(
                "__emet_text_advance_chars",
                vec![var("s"), int(0), var("n")],
            ),
        ),
        "__emet_text_nth_end_byte_pos" => func(
            name,
            &["s", "n"],
            let_(
                "len",
                str_len(var("s")),
                if_(
                    le(var("n"), int(0)),
                    var("len"),
                    join(
                        "loop",
                        &["end", "k"],
                        if_(
                            le(var("end"), int(0)),
                            int(0),
                            if_(
                                ge(var("k"), var("n")),
                                var("end"),
                                jump(
                                    "loop",
                                    vec![
                                        app("__emet_utf8_prev_start", vec![var("s"), var("end")]),
                                        add(var("k"), int(1)),
                                    ],
                                ),
                            ),
                        ),
                        jump("loop", vec![var("len"), int(0)]),
                    ),
                ),
            ),
        ),
        "__emet_text_take" => func(
            name,
            &["n", "s"],
            let_(
                "p",
                app("__emet_text_nth_byte_pos", vec![var("s"), var("n")]),
                str_slice(var("s"), int(0), var("p")),
            ),
        ),
        "__emet_text_drop" => func(
            name,
            &["n", "s"],
            let_(
                "p",
                app("__emet_text_nth_byte_pos", vec![var("s"), var("n")]),
                str_slice(var("s"), var("p"), sub(str_len(var("s")), var("p"))),
            ),
        ),
        "__emet_text_split_at" => func(
            name,
            &["n", "s"],
            let_(
                "p",
                app("__emet_text_nth_byte_pos", vec![var("s"), var("n")]),
                tuple2(
                    str_slice(var("s"), int(0), var("p")),
                    str_slice(var("s"), var("p"), sub(str_len(var("s")), var("p"))),
                ),
            ),
        ),
        "__emet_text_take_end" => func(
            name,
            &["n", "s"],
            let_(
                "p",
                app("__emet_text_nth_end_byte_pos", vec![var("s"), var("n")]),
                str_slice(var("s"), var("p"), sub(str_len(var("s")), var("p"))),
            ),
        ),
        "__emet_text_drop_end" => func(
            name,
            &["n", "s"],
            let_(
                "p",
                app("__emet_text_nth_end_byte_pos", vec![var("s"), var("n")]),
                str_slice(var("s"), int(0), var("p")),
            ),
        ),
        "__emet_text_prefix_pos_while" => func(
            name,
            &["p", "s", "want"],
            let_(
                "len",
                str_len(var("s")),
                join(
                    "loop",
                    &["i"],
                    if_(
                        ge(var("i"), var("len")),
                        var("len"),
                        let_(
                            "w",
                            app(
                                "__emet_utf8_char_width",
                                vec![str_byte_at(var("s"), var("i"))],
                            ),
                            let_(
                                "ch",
                                app("__emet_utf8_decode_at", vec![var("s"), var("i")]),
                                if_(
                                    eq(call_closure(var("p"), vec![var("ch")]), var("want")),
                                    jump("loop", vec![add(var("i"), var("w"))]),
                                    var("i"),
                                ),
                            ),
                        ),
                    ),
                    jump("loop", vec![int(0)]),
                ),
            ),
        ),
        "__emet_text_suffix_pos_while" => func(
            name,
            &["p", "s", "want"],
            join(
                "loop",
                &["end"],
                if_(
                    le(var("end"), int(0)),
                    int(0),
                    let_(
                        "prev",
                        app("__emet_utf8_prev_start", vec![var("s"), var("end")]),
                        let_(
                            "ch",
                            app("__emet_utf8_decode_at", vec![var("s"), var("prev")]),
                            if_(
                                eq(call_closure(var("p"), vec![var("ch")]), var("want")),
                                jump("loop", vec![var("prev")]),
                                var("end"),
                            ),
                        ),
                    ),
                ),
                jump("loop", vec![str_len(var("s"))]),
            ),
        ),
        "__emet_text_take_while" => func(
            name,
            &["p", "s"],
            let_(
                "idx",
                app(
                    "__emet_text_prefix_pos_while",
                    vec![var("p"), var("s"), bool_lit(true)],
                ),
                str_slice(var("s"), int(0), var("idx")),
            ),
        ),
        "__emet_text_drop_while" => func(
            name,
            &["p", "s"],
            let_(
                "idx",
                app(
                    "__emet_text_prefix_pos_while",
                    vec![var("p"), var("s"), bool_lit(true)],
                ),
                str_slice(var("s"), var("idx"), sub(str_len(var("s")), var("idx"))),
            ),
        ),
        "__emet_text_take_while_end" => func(
            name,
            &["p", "s"],
            let_(
                "idx",
                app(
                    "__emet_text_suffix_pos_while",
                    vec![var("p"), var("s"), bool_lit(true)],
                ),
                str_slice(var("s"), var("idx"), sub(str_len(var("s")), var("idx"))),
            ),
        ),
        "__emet_text_drop_while_end" => func(
            name,
            &["p", "s"],
            let_(
                "idx",
                app(
                    "__emet_text_suffix_pos_while",
                    vec![var("p"), var("s"), bool_lit(true)],
                ),
                str_slice(var("s"), int(0), var("idx")),
            ),
        ),
        "__emet_text_span" => func(
            name,
            &["p", "s"],
            let_(
                "idx",
                app(
                    "__emet_text_prefix_pos_while",
                    vec![var("p"), var("s"), bool_lit(true)],
                ),
                tuple2(
                    str_slice(var("s"), int(0), var("idx")),
                    str_slice(var("s"), var("idx"), sub(str_len(var("s")), var("idx"))),
                ),
            ),
        ),
        "__emet_text_break" => func(
            name,
            &["p", "s"],
            let_(
                "idx",
                app(
                    "__emet_text_prefix_pos_while",
                    vec![var("p"), var("s"), bool_lit(false)],
                ),
                tuple2(
                    str_slice(var("s"), int(0), var("idx")),
                    str_slice(var("s"), var("idx"), sub(str_len(var("s")), var("idx"))),
                ),
            ),
        ),
        "__emet_char_is_whitespace" => build_char_is_whitespace(),
        "__emet_text_strip_start" => func(
            name,
            &["s"],
            let_(
                "len",
                str_len(var("s")),
                let_(
                    "start",
                    join(
                        "loop",
                        &["i"],
                        if_(
                            ge(var("i"), var("len")),
                            var("len"),
                            let_(
                                "w",
                                app(
                                    "__emet_utf8_char_width",
                                    vec![str_byte_at(var("s"), var("i"))],
                                ),
                                let_(
                                    "ch",
                                    app("__emet_utf8_decode_at", vec![var("s"), var("i")]),
                                    if_(
                                        app("__emet_char_is_whitespace", vec![var("ch")]),
                                        jump("loop", vec![add(var("i"), var("w"))]),
                                        var("i"),
                                    ),
                                ),
                            ),
                        ),
                        jump("loop", vec![int(0)]),
                    ),
                    str_slice(var("s"), var("start"), sub(var("len"), var("start"))),
                ),
            ),
        ),
        "__emet_text_strip_end" => func(
            name,
            &["s"],
            let_(
                "end",
                join(
                    "loop",
                    &["e"],
                    if_(
                        le(var("e"), int(0)),
                        int(0),
                        let_(
                            "prev",
                            app("__emet_utf8_prev_start", vec![var("s"), var("e")]),
                            let_(
                                "ch",
                                app("__emet_utf8_decode_at", vec![var("s"), var("prev")]),
                                if_(
                                    app("__emet_char_is_whitespace", vec![var("ch")]),
                                    jump("loop", vec![var("prev")]),
                                    var("e"),
                                ),
                            ),
                        ),
                    ),
                    jump("loop", vec![str_len(var("s"))]),
                ),
                str_slice(var("s"), int(0), var("end")),
            ),
        ),
        "__emet_text_strip" => func(
            name,
            &["s"],
            app(
                "__emet_text_strip_start",
                vec![app("__emet_text_strip_end", vec![var("s")])],
            ),
        ),
        "__emet_text_lines" => func(
            name,
            &["s"],
            let_(
                "len",
                str_len(var("s")),
                if_(
                    eq(var("len"), int(0)),
                    nil(),
                    let_(
                        "init_end",
                        if_(
                            eq(str_byte_at(var("s"), sub(var("len"), int(1))), int(10)),
                            sub(var("len"), int(1)),
                            var("len"),
                        ),
                        join(
                            "loop",
                            &["i", "end", "acc"],
                            if_(
                                lt(var("i"), int(0)),
                                cons(str_slice(var("s"), int(0), var("end")), var("acc")),
                                if_(
                                    eq(str_byte_at(var("s"), var("i")), int(10)),
                                    jump(
                                        "loop",
                                        vec![
                                            sub(var("i"), int(1)),
                                            var("i"),
                                            cons(
                                                str_slice(
                                                    var("s"),
                                                    add(var("i"), int(1)),
                                                    sub(var("end"), add(var("i"), int(1))),
                                                ),
                                                var("acc"),
                                            ),
                                        ],
                                    ),
                                    jump(
                                        "loop",
                                        vec![sub(var("i"), int(1)), var("end"), var("acc")],
                                    ),
                                ),
                            ),
                            jump(
                                "loop",
                                vec![sub(var("init_end"), int(1)), var("init_end"), nil()],
                            ),
                        ),
                    ),
                ),
            ),
        ),
        "__emet_text_unlines" => func(
            name,
            &["xs"],
            join(
                "loop",
                &["cur", "acc"],
                case_list(
                    var("cur"),
                    concat_reversed(var("acc")),
                    "hd",
                    "tl",
                    jump(
                        "loop",
                        vec![
                            var("tl"),
                            cons(str_append(var("hd"), str_lit("\n")), var("acc")),
                        ],
                    ),
                ),
                jump("loop", vec![var("xs"), nil()]),
            ),
        ),
        "__emet_text_words" => func(
            name,
            &["s"],
            join(
                "loop",
                &["end", "in_word", "w_end", "acc"],
                if_(
                    le(var("end"), int(0)),
                    if_(
                        var("in_word"),
                        cons(str_slice(var("s"), int(0), var("w_end")), var("acc")),
                        var("acc"),
                    ),
                    let_(
                        "prev",
                        app("__emet_utf8_prev_start", vec![var("s"), var("end")]),
                        let_(
                            "ch",
                            app("__emet_utf8_decode_at", vec![var("s"), var("prev")]),
                            if_(
                                app("__emet_char_is_whitespace", vec![var("ch")]),
                                if_(
                                    var("in_word"),
                                    jump(
                                        "loop",
                                        vec![
                                            var("prev"),
                                            bool_lit(false),
                                            var("prev"),
                                            cons(
                                                str_slice(
                                                    var("s"),
                                                    var("end"),
                                                    sub(var("w_end"), var("end")),
                                                ),
                                                var("acc"),
                                            ),
                                        ],
                                    ),
                                    jump(
                                        "loop",
                                        vec![var("prev"), bool_lit(false), var("prev"), var("acc")],
                                    ),
                                ),
                                jump(
                                    "loop",
                                    vec![
                                        var("prev"),
                                        bool_lit(true),
                                        if_(var("in_word"), var("w_end"), var("end")),
                                        var("acc"),
                                    ],
                                ),
                            ),
                        ),
                    ),
                ),
                jump(
                    "loop",
                    vec![str_len(var("s")), bool_lit(false), str_len(var("s")), nil()],
                ),
            ),
        ),
        "__emet_text_unwords" => func(
            name,
            &["xs"],
            app("__emet_text_intercalate", vec![str_lit(" "), var("xs")]),
        ),
        "__emet_text_chunks_of_at" => func(
            name,
            &["n", "s", "pos"],
            let_(
                "len",
                str_len(var("s")),
                if_(
                    ge(var("pos"), var("len")),
                    nil(),
                    let_(
                        "next",
                        app(
                            "__emet_text_advance_chars",
                            vec![var("s"), var("pos"), var("n")],
                        ),
                        cons(
                            str_slice(var("s"), var("pos"), sub(var("next"), var("pos"))),
                            app(
                                "__emet_text_chunks_of_at",
                                vec![var("n"), var("s"), var("next")],
                            ),
                        ),
                    ),
                ),
            ),
        ),
        "__emet_text_chunks_of" => func(
            name,
            &["n", "s"],
            if_(
                le(var("n"), int(0)),
                nil(),
                app("__emet_text_chunks_of_at", vec![var("n"), var("s"), int(0)]),
            ),
        ),
        "__emet_str_eq_at" => func(
            name,
            &["needle", "s", "off"],
            let_(
                "nl",
                str_len(var("needle")),
                join(
                    "loop",
                    &["i"],
                    if_(
                        ge(var("i"), var("nl")),
                        bool_lit(true),
                        if_(
                            eq(
                                str_byte_at(var("needle"), var("i")),
                                str_byte_at(var("s"), add(var("off"), var("i"))),
                            ),
                            jump("loop", vec![add(var("i"), int(1))]),
                            bool_lit(false),
                        ),
                    ),
                    jump("loop", vec![int(0)]),
                ),
            ),
        ),
        "__emet_str_find_from" => func(
            name,
            &["s", "needle", "start"],
            let_(
                "sl",
                str_len(var("s")),
                let_(
                    "nl",
                    str_len(var("needle")),
                    if_(
                        gt(add(var("start"), var("nl")), var("sl")),
                        int(-1),
                        let_(
                            "limit",
                            sub(var("sl"), var("nl")),
                            join(
                                "loop",
                                &["off"],
                                if_(
                                    gt(var("off"), var("limit")),
                                    int(-1),
                                    if_(
                                        app(
                                            "__emet_str_eq_at",
                                            vec![var("needle"), var("s"), var("off")],
                                        ),
                                        var("off"),
                                        jump("loop", vec![add(var("off"), int(1))]),
                                    ),
                                ),
                                jump("loop", vec![var("start")]),
                            ),
                        ),
                    ),
                ),
            ),
        ),
        "__emet_str_rfind" => func(
            name,
            &["s", "needle"],
            let_(
                "sl",
                str_len(var("s")),
                let_(
                    "nl",
                    str_len(var("needle")),
                    if_(
                        gt(var("nl"), var("sl")),
                        int(-1),
                        join(
                            "loop",
                            &["off"],
                            if_(
                                lt(var("off"), int(0)),
                                int(-1),
                                if_(
                                    app(
                                        "__emet_str_eq_at",
                                        vec![var("needle"), var("s"), var("off")],
                                    ),
                                    var("off"),
                                    jump("loop", vec![sub(var("off"), int(1))]),
                                ),
                            ),
                            jump("loop", vec![sub(var("sl"), var("nl"))]),
                        ),
                    ),
                ),
            ),
        ),
        "__emet_text_split_on_at" => func(
            name,
            &["s", "needle", "nl", "pos"],
            let_(
                "found",
                app(
                    "__emet_str_find_from",
                    vec![var("s"), var("needle"), var("pos")],
                ),
                if_(
                    lt(var("found"), int(0)),
                    cons(
                        str_slice(var("s"), var("pos"), sub(str_len(var("s")), var("pos"))),
                        nil(),
                    ),
                    cons(
                        str_slice(var("s"), var("pos"), sub(var("found"), var("pos"))),
                        app(
                            "__emet_text_split_on_at",
                            vec![
                                var("s"),
                                var("needle"),
                                var("nl"),
                                add(var("found"), var("nl")),
                            ],
                        ),
                    ),
                ),
            ),
        ),
        "__emet_text_split_on" => func(
            name,
            &["needle", "s"],
            let_(
                "nl",
                str_len(var("needle")),
                if_(
                    eq(var("nl"), int(0)),
                    cons(var("s"), nil()),
                    app(
                        "__emet_text_split_on_at",
                        vec![var("s"), var("needle"), var("nl"), int(0)],
                    ),
                ),
            ),
        ),
        "__emet_text_break_on" => func(
            name,
            &["needle", "s"],
            let_(
                "nl",
                str_len(var("needle")),
                if_(
                    eq(var("nl"), int(0)),
                    tuple2(str_lit(""), var("s")),
                    let_(
                        "idx",
                        app(
                            "__emet_str_find_from",
                            vec![var("s"), var("needle"), int(0)],
                        ),
                        if_(
                            lt(var("idx"), int(0)),
                            tuple2(var("s"), str_lit("")),
                            tuple2(
                                str_slice(var("s"), int(0), var("idx")),
                                str_slice(var("s"), var("idx"), sub(str_len(var("s")), var("idx"))),
                            ),
                        ),
                    ),
                ),
            ),
        ),
        "__emet_text_break_on_end" => func(
            name,
            &["needle", "s"],
            let_(
                "nl",
                str_len(var("needle")),
                if_(
                    eq(var("nl"), int(0)),
                    tuple2(str_lit(""), var("s")),
                    let_(
                        "idx",
                        app("__emet_str_rfind", vec![var("s"), var("needle")]),
                        if_(
                            lt(var("idx"), int(0)),
                            tuple2(str_lit(""), var("s")),
                            let_(
                                "split",
                                add(var("idx"), var("nl")),
                                tuple2(
                                    str_slice(var("s"), int(0), var("split")),
                                    str_slice(
                                        var("s"),
                                        var("split"),
                                        sub(str_len(var("s")), var("split")),
                                    ),
                                ),
                            ),
                        ),
                    ),
                ),
            ),
        ),
        "__emet_text_replace" => func(
            name,
            &["needle", "repl", "s"],
            let_(
                "nl",
                str_len(var("needle")),
                if_(
                    eq(var("nl"), int(0)),
                    var("s"),
                    let_(
                        "sl",
                        str_len(var("s")),
                        join(
                            "loop",
                            &["pos", "acc"],
                            let_(
                                "found",
                                app(
                                    "__emet_str_find_from",
                                    vec![var("s"), var("needle"), var("pos")],
                                ),
                                if_(
                                    lt(var("found"), int(0)),
                                    concat_reversed(cons(
                                        str_slice(var("s"), var("pos"), sub(var("sl"), var("pos"))),
                                        var("acc"),
                                    )),
                                    jump(
                                        "loop",
                                        vec![
                                            add(var("found"), var("nl")),
                                            cons(
                                                var("repl"),
                                                cons(
                                                    str_slice(
                                                        var("s"),
                                                        var("pos"),
                                                        sub(var("found"), var("pos")),
                                                    ),
                                                    var("acc"),
                                                ),
                                            ),
                                        ],
                                    ),
                                ),
                            ),
                            jump("loop", vec![int(0), nil()]),
                        ),
                    ),
                ),
            ),
        ),
        "__emet_text_count" => func(
            name,
            &["needle", "s"],
            let_(
                "nl",
                str_len(var("needle")),
                if_(
                    eq(var("nl"), int(0)),
                    int(0),
                    join(
                        "loop",
                        &["pos", "cnt"],
                        let_(
                            "found",
                            app(
                                "__emet_str_find_from",
                                vec![var("s"), var("needle"), var("pos")],
                            ),
                            if_(
                                lt(var("found"), int(0)),
                                var("cnt"),
                                jump(
                                    "loop",
                                    vec![add(var("found"), var("nl")), add(var("cnt"), int(1))],
                                ),
                            ),
                        ),
                        jump("loop", vec![int(0), int(0)]),
                    ),
                ),
            ),
        ),
        "__emet_text_is_prefix_of" => func(
            name,
            &["needle", "s"],
            let_(
                "nl",
                str_len(var("needle")),
                let_(
                    "sl",
                    str_len(var("s")),
                    if_(
                        gt(var("nl"), var("sl")),
                        bool_lit(false),
                        str_eq(str_slice(var("s"), int(0), var("nl")), var("needle")),
                    ),
                ),
            ),
        ),
        "__emet_text_is_suffix_of" => func(
            name,
            &["needle", "s"],
            let_(
                "nl",
                str_len(var("needle")),
                let_(
                    "sl",
                    str_len(var("s")),
                    if_(
                        gt(var("nl"), var("sl")),
                        bool_lit(false),
                        str_eq(
                            str_slice(var("s"), sub(var("sl"), var("nl")), var("nl")),
                            var("needle"),
                        ),
                    ),
                ),
            ),
        ),
        "__emet_text_is_infix_of" => func(
            name,
            &["needle", "s"],
            if_(
                eq(str_len(var("needle")), int(0)),
                bool_lit(true),
                ge(
                    app(
                        "__emet_str_find_from",
                        vec![var("s"), var("needle"), int(0)],
                    ),
                    int(0),
                ),
            ),
        ),
        "__emet_text_strip_prefix" => func(
            name,
            &["needle", "s"],
            let_(
                "nl",
                str_len(var("needle")),
                let_(
                    "sl",
                    str_len(var("s")),
                    if_(
                        gt(var("nl"), var("sl")),
                        nothing(),
                        if_(
                            str_eq(str_slice(var("s"), int(0), var("nl")), var("needle")),
                            just(str_slice(var("s"), var("nl"), sub(var("sl"), var("nl")))),
                            nothing(),
                        ),
                    ),
                ),
            ),
        ),
        "__emet_text_strip_suffix" => func(
            name,
            &["needle", "s"],
            let_(
                "nl",
                str_len(var("needle")),
                let_(
                    "sl",
                    str_len(var("s")),
                    if_(
                        gt(var("nl"), var("sl")),
                        nothing(),
                        let_(
                            "off",
                            sub(var("sl"), var("nl")),
                            if_(
                                str_eq(str_slice(var("s"), var("off"), var("nl")), var("needle")),
                                just(str_slice(var("s"), int(0), var("off"))),
                                nothing(),
                            ),
                        ),
                    ),
                ),
            ),
        ),
        "__emet_text_repeat_char" => func(
            name,
            &["ch", "count"],
            let_(
                "cs",
                char_to_str(var("ch")),
                join(
                    "loop",
                    &["k", "acc"],
                    if_(
                        le(var("k"), int(0)),
                        var("acc"),
                        jump(
                            "loop",
                            vec![sub(var("k"), int(1)), str_append(var("acc"), var("cs"))],
                        ),
                    ),
                    jump("loop", vec![var("count"), str_lit("")]),
                ),
            ),
        ),
        "__emet_text_justify_left" => func(
            name,
            &["width", "fill", "s"],
            let_(
                "extra",
                sub(var("width"), app("__emet_text_length", vec![var("s")])),
                if_(
                    le(var("extra"), int(0)),
                    var("s"),
                    str_append(
                        var("s"),
                        app("__emet_text_repeat_char", vec![var("fill"), var("extra")]),
                    ),
                ),
            ),
        ),
        "__emet_text_justify_right" => func(
            name,
            &["width", "fill", "s"],
            let_(
                "extra",
                sub(var("width"), app("__emet_text_length", vec![var("s")])),
                if_(
                    le(var("extra"), int(0)),
                    var("s"),
                    str_append(
                        app("__emet_text_repeat_char", vec![var("fill"), var("extra")]),
                        var("s"),
                    ),
                ),
            ),
        ),
        "__emet_text_center" => func(
            name,
            &["width", "fill", "s"],
            let_(
                "extra",
                sub(var("width"), app("__emet_text_length", vec![var("s")])),
                if_(
                    le(var("extra"), int(0)),
                    var("s"),
                    let_(
                        "left",
                        prim(FrontendPrimOp::Div, vec![var("extra"), int(2)]),
                        let_(
                            "right",
                            sub(var("extra"), var("left")),
                            str_append(
                                app("__emet_text_repeat_char", vec![var("fill"), var("left")]),
                                str_append(
                                    var("s"),
                                    app("__emet_text_repeat_char", vec![var("fill"), var("right")]),
                                ),
                            ),
                        ),
                    ),
                ),
            ),
        ),
        "__emet_text_compare" => func(
            name,
            &["a", "b"],
            let_(
                "la",
                str_len(var("a")),
                let_(
                    "lb",
                    str_len(var("b")),
                    let_(
                        "minl",
                        if_(lt(var("la"), var("lb")), var("la"), var("lb")),
                        join(
                            "loop",
                            &["i"],
                            if_(
                                ge(var("i"), var("minl")),
                                if_(
                                    lt(var("la"), var("lb")),
                                    int(-1),
                                    if_(gt(var("la"), var("lb")), int(1), int(0)),
                                ),
                                let_(
                                    "ba",
                                    str_byte_at(var("a"), var("i")),
                                    let_(
                                        "bb",
                                        str_byte_at(var("b"), var("i")),
                                        if_(
                                            lt(var("ba"), var("bb")),
                                            int(-1),
                                            if_(
                                                gt(var("ba"), var("bb")),
                                                int(1),
                                                jump("loop", vec![add(var("i"), int(1))]),
                                            ),
                                        ),
                                    ),
                                ),
                            ),
                            jump("loop", vec![int(0)]),
                        ),
                    ),
                ),
            ),
        ),
        "__emet_text_ordering" => func(
            name,
            &["a", "b"],
            let_(
                "c",
                app("__emet_text_compare", vec![var("a"), var("b")]),
                if_(
                    lt(var("c"), int(0)),
                    ord_lt(),
                    if_(gt(var("c"), int(0)), ord_gt(), ord_eq()),
                ),
            ),
        ),
        "__emet_text_min" => func(
            name,
            &["a", "b"],
            if_(
                le(app("__emet_text_compare", vec![var("a"), var("b")]), int(0)),
                var("a"),
                var("b"),
            ),
        ),
        "__emet_text_max" => func(
            name,
            &["a", "b"],
            if_(
                ge(app("__emet_text_compare", vec![var("a"), var("b")]), int(0)),
                var("a"),
                var("b"),
            ),
        ),
        "__emet_text_show" => build_text_show(),
        _ => return std_helpers::build(name).or_else(|| haskell_conversions::build(name)),
    })
}

fn build_utf8_decode_at() -> FrontendFunc {
    func(
        "__emet_utf8_decode_at",
        &["s", "i"],
        let_(
            "b0",
            str_byte_at(var("s"), var("i")),
            if_(
                lt(var("b0"), int(0x80)),
                var("b0"),
                if_(
                    lt(var("b0"), int(0xE0)),
                    bit_or(
                        shl(bit_and(var("b0"), int(0x1F)), int(6)),
                        bit_and(str_byte_at(var("s"), add(var("i"), int(1))), int(0x3F)),
                    ),
                    if_(
                        lt(var("b0"), int(0xF0)),
                        bit_or(
                            shl(bit_and(var("b0"), int(0x0F)), int(12)),
                            bit_or(
                                shl(
                                    bit_and(
                                        str_byte_at(var("s"), add(var("i"), int(1))),
                                        int(0x3F),
                                    ),
                                    int(6),
                                ),
                                bit_and(str_byte_at(var("s"), add(var("i"), int(2))), int(0x3F)),
                            ),
                        ),
                        bit_or(
                            shl(bit_and(var("b0"), int(0x07)), int(18)),
                            bit_or(
                                shl(
                                    bit_and(
                                        str_byte_at(var("s"), add(var("i"), int(1))),
                                        int(0x3F),
                                    ),
                                    int(12),
                                ),
                                bit_or(
                                    shl(
                                        bit_and(
                                            str_byte_at(var("s"), add(var("i"), int(2))),
                                            int(0x3F),
                                        ),
                                        int(6),
                                    ),
                                    bit_and(
                                        str_byte_at(var("s"), add(var("i"), int(3))),
                                        int(0x3F),
                                    ),
                                ),
                            ),
                        ),
                    ),
                ),
            ),
        ),
    )
}

fn is_cont_byte(b: FrontendExpr) -> FrontendExpr {
    let_(
        "__cb",
        b,
        if_(
            ge(var("__cb"), int(0x80)),
            le(var("__cb"), int(0xBF)),
            bool_lit(false),
        ),
    )
}

fn in_range(b: FrontendExpr, lo: i64, hi: i64) -> FrontendExpr {
    let_(
        "__ir",
        b,
        if_(
            ge(var("__ir"), int(lo)),
            le(var("__ir"), int(hi)),
            bool_lit(false),
        ),
    )
}

/// Validates and decodes UTF-8 bytes into `Maybe String` (`Just` or `Nothing`).
fn build_utf8_decode_strict() -> FrontendFunc {
    func(
        "__emet_utf8_decode_strict",
        &["bs"],
        let_(
            "len",
            bytes_len(var("bs")),
            join(
                "loop",
                &["i", "acc"],
                if_(
                    ge(var("i"), var("len")),
                    just(var("acc")),
                    let_(
                        "b0",
                        bytes_get(var("bs"), var("i")),
                        if_(
                            lt(var("b0"), int(0x80)),
                            jump(
                                "loop",
                                vec![
                                    add(var("i"), int(1)),
                                    str_append(var("acc"), char_to_str(var("b0"))),
                                ],
                            ),
                            if_(
                                in_range(var("b0"), 0xC2, 0xDF),
                                if_(
                                    ge(add(var("i"), int(1)), var("len")),
                                    nothing(),
                                    let_(
                                        "b1",
                                        bytes_get(var("bs"), add(var("i"), int(1))),
                                        if_(
                                            is_cont_byte(var("b1")),
                                            let_(
                                                "cp",
                                                bit_or(
                                                    shl(bit_and(var("b0"), int(0x1F)), int(6)),
                                                    bit_and(var("b1"), int(0x3F)),
                                                ),
                                                jump(
                                                    "loop",
                                                    vec![
                                                        add(var("i"), int(2)),
                                                        str_append(
                                                            var("acc"),
                                                            char_to_str(var("cp")),
                                                        ),
                                                    ],
                                                ),
                                            ),
                                            nothing(),
                                        ),
                                    ),
                                ),
                                if_(
                                    in_range(var("b0"), 0xE0, 0xEF),
                                    if_(
                                        ge(add(var("i"), int(2)), var("len")),
                                        nothing(),
                                        let_(
                                            "b1",
                                            bytes_get(var("bs"), add(var("i"), int(1))),
                                            let_(
                                                "b2",
                                                bytes_get(var("bs"), add(var("i"), int(2))),
                                                let_(
                                                    "b1_ok",
                                                    if_(
                                                        eq(var("b0"), int(0xE0)),
                                                        in_range(var("b1"), 0xA0, 0xBF),
                                                        if_(
                                                            eq(var("b0"), int(0xED)),
                                                            in_range(var("b1"), 0x80, 0x9F),
                                                            is_cont_byte(var("b1")),
                                                        ),
                                                    ),
                                                    if_(
                                                        if_(
                                                            var("b1_ok"),
                                                            is_cont_byte(var("b2")),
                                                            bool_lit(false),
                                                        ),
                                                        let_(
                                                            "cp",
                                                            bit_or(
                                                                shl(
                                                                    bit_and(var("b0"), int(0x0F)),
                                                                    int(12),
                                                                ),
                                                                bit_or(
                                                                    shl(
                                                                        bit_and(
                                                                            var("b1"),
                                                                            int(0x3F),
                                                                        ),
                                                                        int(6),
                                                                    ),
                                                                    bit_and(var("b2"), int(0x3F)),
                                                                ),
                                                            ),
                                                            jump(
                                                                "loop",
                                                                vec![
                                                                    add(var("i"), int(3)),
                                                                    str_append(
                                                                        var("acc"),
                                                                        char_to_str(var("cp")),
                                                                    ),
                                                                ],
                                                            ),
                                                        ),
                                                        nothing(),
                                                    ),
                                                ),
                                            ),
                                        ),
                                    ),
                                    if_(
                                        in_range(var("b0"), 0xF0, 0xF4),
                                        if_(
                                            ge(add(var("i"), int(3)), var("len")),
                                            nothing(),
                                            let_(
                                                "b1",
                                                bytes_get(var("bs"), add(var("i"), int(1))),
                                                let_(
                                                    "b2",
                                                    bytes_get(var("bs"), add(var("i"), int(2))),
                                                    let_(
                                                        "b3",
                                                        bytes_get(var("bs"), add(var("i"), int(3))),
                                                        let_(
                                                            "b1_ok",
                                                            if_(
                                                                eq(var("b0"), int(0xF0)),
                                                                in_range(var("b1"), 0x90, 0xBF),
                                                                if_(
                                                                    eq(var("b0"), int(0xF4)),
                                                                    in_range(var("b1"), 0x80, 0x8F),
                                                                    is_cont_byte(var("b1")),
                                                                ),
                                                            ),
                                                            if_(
                                                                if_(
                                                                    var("b1_ok"),
                                                                    if_(
                                                                        is_cont_byte(var("b2")),
                                                                        is_cont_byte(var("b3")),
                                                                        bool_lit(false),
                                                                    ),
                                                                    bool_lit(false),
                                                                ),
                                                                let_(
                                                                    "cp",
                                                                    bit_or(
                                                                        shl(
                                                                            bit_and(
                                                                                var("b0"),
                                                                                int(0x07),
                                                                            ),
                                                                            int(18),
                                                                        ),
                                                                        bit_or(
                                                                            shl(
                                                                                bit_and(
                                                                                    var("b1"),
                                                                                    int(0x3F),
                                                                                ),
                                                                                int(12),
                                                                            ),
                                                                            bit_or(
                                                                                shl(
                                                                                    bit_and(
                                                                                        var("b2"),
                                                                                        int(0x3F),
                                                                                    ),
                                                                                    int(6),
                                                                                ),
                                                                                bit_and(
                                                                                    var("b3"),
                                                                                    int(0x3F),
                                                                                ),
                                                                            ),
                                                                        ),
                                                                    ),
                                                                    jump(
                                                                        "loop",
                                                                        vec![
                                                                            add(var("i"), int(4)),
                                                                            str_append(
                                                                                var("acc"),
                                                                                char_to_str(var(
                                                                                    "cp",
                                                                                )),
                                                                            ),
                                                                        ],
                                                                    ),
                                                                ),
                                                                nothing(),
                                                            ),
                                                        ),
                                                    ),
                                                ),
                                            ),
                                        ),
                                        nothing(),
                                    ),
                                ),
                            ),
                        ),
                    ),
                ),
                jump("loop", vec![int(0), str_lit("")]),
            ),
        ),
    )
}

/// Decodes UTF-8 bytes into `String`, replacing invalid maximal subparts with `U+FFFD`.
fn build_utf8_decode_lenient() -> FrontendFunc {
    let fffd = char_to_str(int(0xFFFD));
    func(
        "__emet_utf8_decode_lenient",
        &["bs"],
        let_(
            "len",
            bytes_len(var("bs")),
            join(
                "loop",
                &["i", "acc"],
                if_(
                    ge(var("i"), var("len")),
                    var("acc"),
                    let_(
                        "b0",
                        bytes_get(var("bs"), var("i")),
                        if_(
                            lt(var("b0"), int(0x80)),
                            jump(
                                "loop",
                                vec![
                                    add(var("i"), int(1)),
                                    str_append(var("acc"), char_to_str(var("b0"))),
                                ],
                            ),
                            if_(
                                in_range(var("b0"), 0xC2, 0xDF),
                                if_(
                                    ge(add(var("i"), int(1)), var("len")),
                                    jump(
                                        "loop",
                                        vec![add(var("i"), int(1)), str_append(var("acc"), fffd.clone())],
                                    ),
                                    let_(
                                        "b1",
                                        bytes_get(var("bs"), add(var("i"), int(1))),
                                        if_(
                                            is_cont_byte(var("b1")),
                                            let_(
                                                "cp",
                                                bit_or(
                                                    shl(bit_and(var("b0"), int(0x1F)), int(6)),
                                                    bit_and(var("b1"), int(0x3F)),
                                                ),
                                                jump(
                                                    "loop",
                                                    vec![
                                                        add(var("i"), int(2)),
                                                        str_append(var("acc"), char_to_str(var("cp"))),
                                                    ],
                                                ),
                                            ),
                                            jump(
                                                "loop",
                                                vec![add(var("i"), int(1)), str_append(var("acc"), fffd.clone())],
                                            ),
                                        ),
                                    ),
                                ),
                                if_(
                                    in_range(var("b0"), 0xE0, 0xEF),
                                    if_(
                                        ge(add(var("i"), int(1)), var("len")),
                                        jump(
                                            "loop",
                                            vec![add(var("i"), int(1)), str_append(var("acc"), fffd.clone())],
                                        ),
                                        let_(
                                            "b1",
                                            bytes_get(var("bs"), add(var("i"), int(1))),
                                            let_(
                                                "b1_ok",
                                                if_(
                                                    eq(var("b0"), int(0xE0)),
                                                    in_range(var("b1"), 0xA0, 0xBF),
                                                    if_(
                                                        eq(var("b0"), int(0xED)),
                                                        in_range(var("b1"), 0x80, 0x9F),
                                                        is_cont_byte(var("b1")),
                                                    ),
                                                ),
                                                if_(
                                                    var("b1_ok"),
                                                    if_(
                                                        ge(add(var("i"), int(2)), var("len")),
                                                        jump(
                                                            "loop",
                                                            vec![
                                                                add(var("i"), int(2)),
                                                                str_append(var("acc"), fffd.clone()),
                                                            ],
                                                        ),
                                                        let_(
                                                            "b2",
                                                            bytes_get(var("bs"), add(var("i"), int(2))),
                                                            if_(
                                                                is_cont_byte(var("b2")),
                                                                let_(
                                                                    "cp",
                                                                    bit_or(
                                                                        shl(bit_and(var("b0"), int(0x0F)), int(12)),
                                                                        bit_or(
                                                                            shl(bit_and(var("b1"), int(0x3F)), int(6)),
                                                                            bit_and(var("b2"), int(0x3F)),
                                                                        ),
                                                                    ),
                                                                    jump(
                                                                        "loop",
                                                                        vec![
                                                                            add(var("i"), int(3)),
                                                                            str_append(var("acc"), char_to_str(var("cp"))),
                                                                        ],
                                                                    ),
                                                                ),
                                                                jump(
                                                                    "loop",
                                                                    vec![
                                                                        add(var("i"), int(2)),
                                                                        str_append(var("acc"), fffd.clone()),
                                                                    ],
                                                                ),
                                                            ),
                                                        ),
                                                    ),
                                                    jump(
                                                        "loop",
                                                        vec![
                                                            add(var("i"), int(1)),
                                                            str_append(var("acc"), fffd.clone()),
                                                        ],
                                                    ),
                                                ),
                                            ),
                                        ),
                                    ),
                                    if_(
                                        in_range(var("b0"), 0xF0, 0xF4),
                                        if_(
                                            ge(add(var("i"), int(1)), var("len")),
                                            jump(
                                                "loop",
                                                vec![add(var("i"), int(1)), str_append(var("acc"), fffd.clone())],
                                            ),
                                            let_(
                                                "b1",
                                                bytes_get(var("bs"), add(var("i"), int(1))),
                                                let_(
                                                    "b1_ok",
                                                    if_(
                                                        eq(var("b0"), int(0xF0)),
                                                        in_range(var("b1"), 0x90, 0xBF),
                                                        if_(
                                                            eq(var("b0"), int(0xF4)),
                                                            in_range(var("b1"), 0x80, 0x8F),
                                                            is_cont_byte(var("b1")),
                                                        ),
                                                    ),
                                                    if_(
                                                        var("b1_ok"),
                                                        if_(
                                                            ge(add(var("i"), int(2)), var("len")),
                                                            jump(
                                                                "loop",
                                                                vec![
                                                                    add(var("i"), int(2)),
                                                                    str_append(var("acc"), fffd.clone()),
                                                                ],
                                                            ),
                                                            let_(
                                                                "b2",
                                                                bytes_get(var("bs"), add(var("i"), int(2))),
                                                                if_(
                                                                    is_cont_byte(var("b2")),
                                                                    if_(
                                                                        ge(add(var("i"), int(3)), var("len")),
                                                                        jump(
                                                                            "loop",
                                                                            vec![
                                                                                add(var("i"), int(3)),
                                                                                str_append(var("acc"), fffd.clone()),
                                                                            ],
                                                                        ),
                                                                        let_(
                                                                            "b3",
                                                                            bytes_get(var("bs"), add(var("i"), int(3))),
                                                                            if_(
                                                                                is_cont_byte(var("b3")),
                                                                                let_(
                                                                                    "cp",
                                                                                    bit_or(
                                                                                        shl(bit_and(var("b0"), int(0x07)), int(18)),
                                                                                        bit_or(
                                                                                            shl(bit_and(var("b1"), int(0x3F)), int(12)),
                                                                                            bit_or(
                                                                                                shl(bit_and(var("b2"), int(0x3F)), int(6)),
                                                                                                bit_and(var("b3"), int(0x3F)),
                                                                                            ),
                                                                                        ),
                                                                                    ),
                                                                                    jump(
                                                                                        "loop",
                                                                                        vec![
                                                                                            add(var("i"), int(4)),
                                                                                            str_append(var("acc"), char_to_str(var("cp"))),
                                                                                        ],
                                                                                    ),
                                                                                ),
                                                                                jump(
                                                                                    "loop",
                                                                                    vec![
                                                                                        add(var("i"), int(3)),
                                                                                        str_append(var("acc"), fffd.clone()),
                                                                                    ],
                                                                                ),
                                                                            ),
                                                                        ),
                                                                    ),
                                                                    jump(
                                                                        "loop",
                                                                        vec![
                                                                            add(var("i"), int(2)),
                                                                            str_append(var("acc"), fffd.clone()),
                                                                        ],
                                                                    ),
                                                                ),
                                                            ),
                                                        ),
                                                        jump(
                                                            "loop",
                                                            vec![
                                                                add(var("i"), int(1)),
                                                                str_append(var("acc"), fffd.clone()),
                                                            ],
                                                        ),
                                                    ),
                                                ),
                                            ),
                                        ),
                                        jump(
                                            "loop",
                                            vec![add(var("i"), int(1)), str_append(var("acc"), fffd)],
                                        ),
                                    ),
                                ),
                            ),
                        ),
                    ),
                ),
                jump("loop", vec![int(0), str_lit("")]),
            ),
        ),
    )
}

fn build_char_is_whitespace() -> FrontendFunc {
    func(
        "__emet_char_is_whitespace",
        &["cp"],
        if_(
            eq(var("cp"), int(0x20)),
            bool_lit(true),
            if_(
                in_range(var("cp"), 0x09, 0x0D),
                bool_lit(true),
                if_(
                    eq(var("cp"), int(0x85)),
                    bool_lit(true),
                    if_(
                        eq(var("cp"), int(0xA0)),
                        bool_lit(true),
                        if_(
                            eq(var("cp"), int(0x1680)),
                            bool_lit(true),
                            if_(
                                in_range(var("cp"), 0x2000, 0x200A),
                                bool_lit(true),
                                if_(
                                    eq(var("cp"), int(0x2028)),
                                    bool_lit(true),
                                    if_(
                                        eq(var("cp"), int(0x2029)),
                                        bool_lit(true),
                                        if_(
                                            eq(var("cp"), int(0x202F)),
                                            bool_lit(true),
                                            if_(
                                                eq(var("cp"), int(0x205F)),
                                                bool_lit(true),
                                                eq(var("cp"), int(0x3000)),
                                            ),
                                        ),
                                    ),
                                ),
                            ),
                        ),
                    ),
                ),
            ),
        ),
    )
}

fn build_text_show() -> FrontendFunc {
    let hex_digit = |n: FrontendExpr| {
        let_(
            "__hd",
            n,
            if_(
                lt(var("__hd"), int(10)),
                char_to_str(add(int(b'0' as i64), var("__hd"))),
                char_to_str(add(int(b'a' as i64 - 10), var("__hd"))),
            ),
        )
    };
    let hex_escape = join(
        "hex",
        &["v", "acc"],
        let_(
            "d",
            bit_and(var("v"), int(0xF)),
            let_(
                "next",
                str_append(hex_digit(var("d")), var("acc")),
                let_(
                    "q",
                    lshr(var("v"), int(4)),
                    if_(
                        eq(var("q"), int(0)),
                        var("next"),
                        jump("hex", vec![var("q"), var("next")]),
                    ),
                ),
            ),
        ),
        jump("hex", vec![var("ch"), str_lit("")]),
    );

    func(
        "__emet_text_show",
        &["s"],
        let_(
            "len",
            str_len(var("s")),
            let_(
                "body",
                join(
                    "loop",
                    &["i", "acc"],
                    if_(
                        ge(var("i"), var("len")),
                        var("acc"),
                        let_(
                            "w",
                            app(
                                "__emet_utf8_char_width",
                                vec![str_byte_at(var("s"), var("i"))],
                            ),
                            let_(
                                "ch",
                                app("__emet_utf8_decode_at", vec![var("s"), var("i")]),
                                let_(
                                    "esc",
                                    if_(
                                        eq(var("ch"), int(b'"' as i64)),
                                        str_lit("\\\""),
                                        if_(
                                            eq(var("ch"), int(b'\\' as i64)),
                                            str_lit("\\\\"),
                                            if_(
                                                eq(var("ch"), int(b'\n' as i64)),
                                                str_lit("\\n"),
                                                if_(
                                                    eq(var("ch"), int(b'\t' as i64)),
                                                    str_lit("\\t"),
                                                    if_(
                                                        if_(
                                                            lt(var("ch"), int(0x20)),
                                                            bool_lit(true),
                                                            in_range(var("ch"), 0x7F, 0x9F),
                                                        ),
                                                        str_append(
                                                            str_lit("\\u{"),
                                                            str_append(
                                                                hex_escape.clone(),
                                                                str_lit("}"),
                                                            ),
                                                        ),
                                                        str_slice(var("s"), var("i"), var("w")),
                                                    ),
                                                ),
                                            ),
                                        ),
                                    ),
                                    jump(
                                        "loop",
                                        vec![
                                            add(var("i"), var("w")),
                                            str_append(var("acc"), var("esc")),
                                        ],
                                    ),
                                ),
                            ),
                        ),
                    ),
                    jump("loop", vec![int(0), str_lit("")]),
                ),
                str_append(str_lit("\""), str_append(var("body"), str_lit("\""))),
            ),
        ),
    )
}

fn collect_helper_deps(expr: &FrontendExpr, out: &mut BTreeSet<String>) {
    super::mcore_ir::visit_effect_values(expr, &mut |value| collect_helper_deps(value, out));
    match expr {
        FrontendExpr::App { func, args, .. } => {
            if func.starts_with("__emet_") {
                out.insert(func.clone());
            }
            for a in args {
                collect_helper_deps(a, out);
            }
        }
        FrontendExpr::Closure { func, captures } => {
            if func.starts_with("__emet_") {
                out.insert(func.clone());
            }
            for c in captures {
                collect_helper_deps(c, out);
            }
        }
        FrontendExpr::Let { value, body, .. } | FrontendExpr::LetThunk { value, body, .. } => {
            collect_helper_deps(value, out);
            collect_helper_deps(body, out);
        }
        FrontendExpr::LetRec { bindings, body } => {
            for b in bindings {
                collect_helper_deps(&b.value, out);
            }
            collect_helper_deps(body, out);
        }
        FrontendExpr::Force(inner)
        | FrontendExpr::Resume(inner)
        | FrontendExpr::Assume { body: inner, .. }
        | FrontendExpr::Throw(inner) => collect_helper_deps(inner, out),
        FrontendExpr::While { cond, body } => {
            collect_helper_deps(cond, out);
            collect_helper_deps(body, out);
        }
        FrontendExpr::TryCatch { body, handler, .. } => {
            collect_helper_deps(body, out);
            collect_helper_deps(handler, out);
        }
        FrontendExpr::Join { body, cont, .. } => {
            collect_helper_deps(body, out);
            collect_helper_deps(cont, out);
        }
        FrontendExpr::Jump { args, .. }
        | FrontendExpr::Prim { args, .. }
        | FrontendExpr::BuiltinCall { args, .. }
        | FrontendExpr::HostCall { args, .. }
        | FrontendExpr::Perform { args, .. }
        | FrontendExpr::MakeCon { fields: args, .. } => {
            for a in args {
                collect_helper_deps(a, out);
            }
        }
        FrontendExpr::RecordMake { fields } => {
            for (_, value) in fields {
                collect_helper_deps(value, out);
            }
        }
        FrontendExpr::RecordGet { record, .. } => {
            collect_helper_deps(record, out);
        }
        FrontendExpr::RecordSet { record, value, .. } => {
            collect_helper_deps(record, out);
            collect_helper_deps(value, out);
        }
        FrontendExpr::CallClosure { closure, args, .. } => {
            collect_helper_deps(closure, out);
            for a in args {
                collect_helper_deps(a, out);
            }
        }
        FrontendExpr::Case {
            scrutinee,
            alts,
            default,
        } => {
            collect_helper_deps(scrutinee, out);
            for alt in alts {
                collect_helper_deps(&alt.body, out);
            }
            if let Some(def) = default {
                collect_helper_deps(def, out);
            }
        }
        FrontendExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            collect_helper_deps(cond, out);
            collect_helper_deps(then_br, out);
            collect_helper_deps(else_br, out);
        }
        FrontendExpr::Handle {
            body,
            handlers,
            ret,
        } => {
            collect_helper_deps(body, out);
            for h in handlers {
                collect_helper_deps(&h.body, out);
            }
            if let Some((_, r)) = ret {
                collect_helper_deps(r, out);
            }
        }
        FrontendExpr::Var(_)
        | FrontendExpr::IntLit(_)
        | FrontendExpr::BoolLit(_)
        | FrontendExpr::StrLit(_)
        | FrontendExpr::HostOpaqueLit { .. }
        | FrontendExpr::BigIntLit { .. }
        | FrontendExpr::FloatLit(_)
        | FrontendExpr::UnitLit
        | FrontendExpr::Erased
        | FrontendExpr::MakeEffectWitness { .. } => {}
    }
}

fn collect_used_ctors(expr: &FrontendExpr, out: &mut BTreeSet<String>) {
    super::mcore_ir::visit_effect_values(expr, &mut |value| collect_used_ctors(value, out));
    match expr {
        FrontendExpr::MakeCon {
            ctor_name, fields, ..
        } => {
            out.insert(ctor_name.clone());
            for f in fields {
                collect_used_ctors(f, out);
            }
        }
        FrontendExpr::Let { value, body, .. } | FrontendExpr::LetThunk { value, body, .. } => {
            collect_used_ctors(value, out);
            collect_used_ctors(body, out);
        }
        FrontendExpr::LetRec { bindings, body } => {
            for b in bindings {
                collect_used_ctors(&b.value, out);
            }
            collect_used_ctors(body, out);
        }
        FrontendExpr::Force(inner)
        | FrontendExpr::Resume(inner)
        | FrontendExpr::Assume { body: inner, .. }
        | FrontendExpr::Throw(inner) => collect_used_ctors(inner, out),
        FrontendExpr::While { cond, body } => {
            collect_used_ctors(cond, out);
            collect_used_ctors(body, out);
        }
        FrontendExpr::TryCatch { body, handler, .. } => {
            collect_used_ctors(body, out);
            collect_used_ctors(handler, out);
        }
        FrontendExpr::Join { body, cont, .. } => {
            collect_used_ctors(body, out);
            collect_used_ctors(cont, out);
        }
        FrontendExpr::Jump { args, .. }
        | FrontendExpr::Prim { args, .. }
        | FrontendExpr::App { args, .. }
        | FrontendExpr::BuiltinCall { args, .. }
        | FrontendExpr::Closure { captures: args, .. }
        | FrontendExpr::HostCall { args, .. }
        | FrontendExpr::Perform { args, .. } => {
            for a in args {
                collect_used_ctors(a, out);
            }
        }
        FrontendExpr::RecordMake { fields } => {
            for (_, value) in fields {
                collect_used_ctors(value, out);
            }
        }
        FrontendExpr::RecordGet { record, .. } => {
            collect_used_ctors(record, out);
        }
        FrontendExpr::RecordSet { record, value, .. } => {
            collect_used_ctors(record, out);
            collect_used_ctors(value, out);
        }
        FrontendExpr::CallClosure { closure, args, .. } => {
            collect_used_ctors(closure, out);
            for a in args {
                collect_used_ctors(a, out);
            }
        }
        FrontendExpr::Case {
            scrutinee,
            alts,
            default,
        } => {
            collect_used_ctors(scrutinee, out);
            for alt in alts {
                out.insert(alt.ctor_name.clone());
                collect_used_ctors(&alt.body, out);
            }
            if let Some(def) = default {
                collect_used_ctors(def, out);
            }
        }
        FrontendExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            collect_used_ctors(cond, out);
            collect_used_ctors(then_br, out);
            collect_used_ctors(else_br, out);
        }
        FrontendExpr::Handle {
            body,
            handlers,
            ret,
        } => {
            collect_used_ctors(body, out);
            for h in handlers {
                collect_used_ctors(&h.body, out);
            }
            if let Some((_, r)) = ret {
                collect_used_ctors(r, out);
            }
        }
        FrontendExpr::Var(_)
        | FrontendExpr::IntLit(_)
        | FrontendExpr::BoolLit(_)
        | FrontendExpr::StrLit(_)
        | FrontendExpr::HostOpaqueLit { .. }
        | FrontendExpr::BigIntLit { .. }
        | FrontendExpr::FloatLit(_)
        | FrontendExpr::UnitLit
        | FrontendExpr::Erased
        | FrontendExpr::MakeEffectWitness { .. } => {}
    }
}

fn ensure_standard_ctors(module: &mut FrontendCoreModule, used_ctors: &BTreeSet<String>) {
    let mut existing: BTreeMap<String, usize> = module
        .ctors
        .iter()
        .enumerate()
        .map(|(i, c)| (c.name.clone(), i))
        .collect();

    let mut ensure = |ctor: FrontendCtor| {
        if !existing.contains_key(&ctor.name) {
            existing.insert(ctor.name.clone(), module.ctors.len());
            module.ctors.push(ctor);
        }
    };

    if used_ctors.contains("Nil") || used_ctors.contains("Cons") {
        ensure(FrontendCtor {
            name: "Nil".to_owned(),
            tag: 0,
            arity: 0,
            field_names: Vec::new(),
            field_types: Vec::new(),
        });
        ensure(FrontendCtor {
            name: "Cons".to_owned(),
            tag: 1,
            arity: 2,
            field_names: vec!["head".to_owned(), "tail".to_owned()],
            field_types: vec![FrontendValType::Unknown, FrontendValType::HeapPtr],
        });
    }
    if used_ctors.contains("Nothing") || used_ctors.contains("Just") {
        ensure(FrontendCtor {
            name: "Nothing".to_owned(),
            tag: 0,
            arity: 0,
            field_names: Vec::new(),
            field_types: Vec::new(),
        });
        ensure(FrontendCtor {
            name: "Just".to_owned(),
            tag: 1,
            arity: 1,
            field_names: vec!["f0".to_owned()],
            field_types: vec![FrontendValType::Unknown],
        });
    }
    if used_ctors.contains("__Tuple2") {
        ensure(FrontendCtor {
            name: "__Tuple2".to_owned(),
            tag: 0,
            arity: 2,
            field_names: vec!["f0".to_owned(), "f1".to_owned()],
            field_types: vec![FrontendValType::Unknown, FrontendValType::Unknown],
        });
    }
    for (tag, name, arity) in haskell_conversions::constructors() {
        if used_ctors.contains(name) {
            ensure(FrontendCtor {
                name: name.to_owned(),
                tag,
                arity,
                field_names: (0..arity).map(|i| format!("f{i}")).collect(),
                field_types: vec![FrontendValType::Unknown; arity],
            });
        }
    }
    if used_ctors.contains("LT") || used_ctors.contains("EQ") || used_ctors.contains("GT") {
        ensure(FrontendCtor {
            name: "LT".to_owned(),
            tag: 0,
            arity: 0,
            field_names: Vec::new(),
            field_types: Vec::new(),
        });
        ensure(FrontendCtor {
            name: "EQ".to_owned(),
            tag: 1,
            arity: 0,
            field_names: Vec::new(),
            field_types: Vec::new(),
        });
        ensure(FrontendCtor {
            name: "GT".to_owned(),
            tag: 2,
            arity: 0,
            field_names: Vec::new(),
            field_types: Vec::new(),
        });
    }
}
