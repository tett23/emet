//! Decoder for `tett23/peg-hs` rc7 `{ cst, ast, errors }` JSON output
//! (`tett23/peg-hs ADR 0105`).

use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, Span};
use crate::json::{JsonValue, parse_json};
use crate::numeric::{BigInt, BigNat, BigRat};
use crate::syntax::{
    BinOp, CaseBranch, ClassMethodSig, CtorKind, DataCtor, Decl, EffectOpSig, EffectRowExpr,
    EqBody, Expr, FunEq, GuardBranch, GuardCond, HandleOpClause, HandleReturnClause, ImportTarget,
    KindExpr, Module, Pattern, RecordField, Spanned, TypeArithOp, TypeConstraint, TypeExpr,
    TypeParam, VisibilitySpec, WhereItem,
};

/// Source coordinate in `peg-hs` JSON (`offset` 0-based UTF-8 bytes, 1-based line/column).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PegPos {
    pub offset: usize,
    pub line: usize,
    pub column: usize,
}

/// Half-open byte range in `peg-hs` JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PegRange {
    pub start: PegPos,
    pub end: PegPos,
}

impl PegRange {
    fn to_span(self, file: &str) -> Span {
        Span::new(
            file,
            self.start.line,
            self.start.column,
            ByteRange::new(self.start.offset, self.end.offset),
        )
    }
}

/// Element kind of a CST entry in `peg-hs` JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CstElementType {
    Rule,
    Error,
    Token,
}

/// Concrete Syntax Tree element from `peg-hs` JSON.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CstNode {
    pub node_type: CstElementType,
    pub kind: String,
    pub label: Option<String>,
    pub range: PegRange,
    pub children: Vec<CstNode>,
    pub text: Option<String>,
}

/// Expected token item inside a `peg-hs` syntax error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PegExpected {
    pub kind: String,
    pub text: Option<String>,
}

/// Syntax error item reported in `peg-hs` `errors` array.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PegSyntaxError {
    pub range: PegRange,
    pub label: Option<String>,
    pub message: Option<String>,
    pub expected: Vec<PegExpected>,
    pub rendered: String,
}

/// Abstract Syntax Tree value decoded from `peg-hs` rc7 JSON.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AstValue {
    Null,
    Text(String),
    List(Vec<AstValue>),
    Node {
        ty: String,
        constructor: String,
        fields: Vec<AstValue>,
    },
}

/// Top-level `peg-hs parse --format json` payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PegParseOutput {
    pub cst: CstNode,
    pub ast: Option<AstValue>,
    pub errors: Vec<PegSyntaxError>,
}

/// Decodes a `peg-hs` rc7 JSON string into [`PegParseOutput`].
pub fn decode_peg_json(json_str: &str) -> Result<PegParseOutput, DiagnosticBag> {
    let mut bag = DiagnosticBag::new();
    let root = match parse_json(json_str) {
        Ok(v) => v,
        Err(err) => {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E01012"),
                Span::new(
                    "<peg-json>",
                    err.line,
                    err.column,
                    ByteRange::new(err.offset, err.offset),
                ),
                format!("invalid JSON: {}", err.message),
            ));
            return Err(bag);
        }
    };

    match decode_root(&root) {
        Ok(out) => Ok(out),
        Err(msg) => {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E01012"),
                Span::new("<peg-json>", 1, 1, ByteRange::new(0, 0)),
                msg,
            ));
            Err(bag)
        }
    }
}

fn decode_root(root: &JsonValue) -> Result<PegParseOutput, String> {
    let cst_val = root.get("cst").ok_or("missing top-level `cst` member")?;
    let ast_val = root.get("ast").ok_or("missing top-level `ast` member")?;
    let errs_val = root
        .get("errors")
        .and_then(JsonValue::as_array)
        .ok_or("missing or non-array top-level `errors` member")?;

    let cst = decode_cst(cst_val)?;
    let ast = if ast_val.is_null() {
        None
    } else {
        Some(decode_ast(ast_val)?)
    };
    let mut errors = Vec::with_capacity(errs_val.len());
    for err in errs_val {
        errors.push(decode_syntax_error(err)?);
    }

    Ok(PegParseOutput { cst, ast, errors })
}

fn decode_pos(val: &JsonValue) -> Result<PegPos, String> {
    let offset = val
        .get("offset")
        .and_then(JsonValue::as_u64)
        .ok_or("missing `offset` in position")? as usize;
    let line = val
        .get("line")
        .and_then(JsonValue::as_u64)
        .ok_or("missing `line` in position")? as usize;
    let column = val
        .get("column")
        .and_then(JsonValue::as_u64)
        .ok_or("missing `column` in position")? as usize;
    Ok(PegPos {
        offset,
        line,
        column,
    })
}

fn decode_range(val: &JsonValue) -> Result<PegRange, String> {
    let start = val
        .get("start")
        .ok_or_else(|| "missing `start` in range".to_owned())
        .and_then(decode_pos)?;
    let end = val
        .get("end")
        .ok_or_else(|| "missing `end` in range".to_owned())
        .and_then(decode_pos)?;
    Ok(PegRange { start, end })
}

fn decode_opt_str(val: Option<&JsonValue>, field: &str) -> Result<Option<String>, String> {
    match val {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::String(s)) => Ok(Some(s.clone())),
        _ => Err(format!("expected string or null for `{field}`")),
    }
}

fn decode_cst(val: &JsonValue) -> Result<CstNode, String> {
    let ty_str = val
        .get("type")
        .and_then(JsonValue::as_str)
        .ok_or("missing CST `type`")?;
    let node_type = match ty_str {
        "rule" => CstElementType::Rule,
        "error" => CstElementType::Error,
        "token" => CstElementType::Token,
        other => return Err(format!("unknown CST element type `{other}`")),
    };
    let kind = val
        .get("kind")
        .and_then(JsonValue::as_str)
        .ok_or("missing CST `kind`")?
        .to_owned();
    let label = decode_opt_str(val.get("label"), "label")?;
    let range = val
        .get("range")
        .ok_or_else(|| "missing CST `range`".to_owned())
        .and_then(decode_range)?;

    let (children, text) = match node_type {
        CstElementType::Rule | CstElementType::Error => {
            let arr = val
                .get("children")
                .and_then(JsonValue::as_array)
                .ok_or("missing `children` on CST node")?;
            let mut kids = Vec::with_capacity(arr.len());
            for k in arr {
                kids.push(decode_cst(k)?);
            }
            (kids, None)
        }
        CstElementType::Token => {
            let txt = val
                .get("text")
                .and_then(JsonValue::as_str)
                .ok_or("missing `text` on CST token")?
                .to_owned();
            (Vec::new(), Some(txt))
        }
    };

    Ok(CstNode {
        node_type,
        kind,
        label,
        range,
        children,
        text,
    })
}

fn decode_syntax_error(val: &JsonValue) -> Result<PegSyntaxError, String> {
    let range = val
        .get("range")
        .ok_or_else(|| "missing `range` in peg error".to_owned())
        .and_then(decode_range)?;
    let label = decode_opt_str(val.get("label"), "label")?;
    let message = decode_opt_str(val.get("message"), "message")?;
    let rendered = val
        .get("rendered")
        .and_then(JsonValue::as_str)
        .ok_or("missing `rendered` in peg error")?
        .to_owned();
    let exp_arr = val
        .get("expected")
        .and_then(JsonValue::as_array)
        .ok_or("missing `expected` array in peg error")?;
    let mut expected = Vec::with_capacity(exp_arr.len());
    for item in exp_arr {
        let kind = item
            .get("kind")
            .and_then(JsonValue::as_str)
            .ok_or("missing `kind` in expected item")?
            .to_owned();
        let text = decode_opt_str(item.get("text"), "text")?;
        expected.push(PegExpected { kind, text });
    }
    Ok(PegSyntaxError {
        range,
        label,
        message,
        expected,
        rendered,
    })
}

fn decode_ast(val: &JsonValue) -> Result<AstValue, String> {
    match val {
        JsonValue::Null => Ok(AstValue::Null),
        JsonValue::String(s) => Ok(AstValue::Text(s.clone())),
        JsonValue::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(decode_ast(item)?);
            }
            Ok(AstValue::List(out))
        }
        JsonValue::Object(_) => {
            let ty = val
                .get("type")
                .and_then(JsonValue::as_str)
                .ok_or("missing `type` in AST node")?
                .to_owned();
            let constructor = val
                .get("constructor")
                .and_then(JsonValue::as_str)
                .ok_or("missing `constructor` in AST node")?
                .to_owned();
            let fields_arr = val
                .get("fields")
                .and_then(JsonValue::as_array)
                .ok_or("missing `fields` array in AST node")?;
            let mut fields = Vec::with_capacity(fields_arr.len());
            for f in fields_arr {
                fields.push(decode_ast(f)?);
            }
            Ok(AstValue::Node {
                ty,
                constructor,
                fields,
            })
        }
        other => Err(format!("unexpected JSON value in AST: {other:?}")),
    }
}

/// Converts a decoded [`PegParseOutput`] into Emet's core [`Module`] AST.
pub fn peg_ast_to_module(
    file: &str,
    peg: &PegParseOutput,
    bag: &mut DiagnosticBag,
) -> Option<Module> {
    if !peg.errors.is_empty() {
        for err in &peg.errors {
            let msg = err.message.clone().unwrap_or_else(|| err.rendered.clone());
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E01009"),
                err.range.to_span(file),
                msg,
            ));
        }
        return None;
    }

    let Some(ast) = &peg.ast else {
        bag.push(Diagnostic::error(
            DiagnosticCode::from_static("E01012"),
            peg.cst.range.to_span(file),
            "peg-hs JSON has empty `ast` despite no syntax errors",
        ));
        return None;
    };

    match convert_module(ast, bag, file) {
        Ok(m) => Some(m),
        Err(msg) => {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E01012"),
                peg.cst.range.to_span(file),
                msg,
            ));
            None
        }
    }
}

fn zero_span() -> ByteRange {
    ByteRange::new(0, 0)
}

fn ast_text(v: &AstValue) -> Result<&str, String> {
    match v {
        AstValue::Text(s) => Ok(s.as_str()),
        _ => Err(format!("expected AST text, found {v:?}")),
    }
}

fn ast_list(v: &AstValue) -> Result<&[AstValue], String> {
    match v {
        AstValue::List(xs) => Ok(xs.as_slice()),
        _ => Err(format!("expected AST list, found {v:?}")),
    }
}

fn convert_module(ast: &AstValue, bag: &mut DiagnosticBag, file: &str) -> Result<Module, String> {
    match ast {
        AstValue::Node {
            constructor,
            fields,
            ..
        } if constructor == "Module" => {
            let decls_val = fields.first().ok_or("Module node missing decls field")?;
            let mut decls = Vec::new();
            for d in ast_list(decls_val)? {
                decls.push(Spanned::new(convert_decl(d, bag, file)?, zero_span()));
            }
            Ok(Module { decls })
        }
        _ => Err(format!("expected Module AST node, found {ast:?}")),
    }
}

fn convert_vis(v: Option<&AstValue>) -> VisibilitySpec {
    match v {
        Some(AstValue::Text(s)) => match s.as_str() {
            "pub" => VisibilitySpec::Pub,
            "pub(package)" => VisibilitySpec::PubPackage,
            "pub(super)" => VisibilitySpec::PubSuper,
            _ => VisibilitySpec::Private,
        },
        _ => VisibilitySpec::Private,
    }
}

fn convert_decl(v: &AstValue, bag: &mut DiagnosticBag, file: &str) -> Result<Decl, String> {
    let AstValue::Node {
        constructor,
        fields,
        ..
    } = v
    else {
        return Err(format!("expected Decl node, found {v:?}"));
    };

    match constructor.as_str() {
        "ImportDecl" => {
            let path = ast_text(fields.first().ok_or("ImportDecl missing path")?)?;
            Ok(Decl::Import {
                vis: convert_vis(fields.get(1)),
                target: ImportTarget::RelativePath(path.to_owned()),
            })
        }
        "TypeAliasDecl" => {
            let name = ast_text(fields.first().ok_or("TypeAliasDecl missing name")?)?.to_owned();
            let params_arr = ast_list(fields.get(1).ok_or("TypeAliasDecl missing params")?)?;
            let params = params_arr
                .iter()
                .map(convert_type_param)
                .collect::<Result<Vec<_>, _>>()?;
            let ty = convert_type(fields.get(2).ok_or("TypeAliasDecl missing ty")?)?;
            Ok(Decl::TypeAlias {
                vis: convert_vis(fields.get(3)),
                name,
                params,
                ty: Spanned::new(ty, zero_span()),
            })
        }
        "DataDecl" => {
            let name = ast_text(fields.first().ok_or("DataDecl missing name")?)?.to_owned();
            let params_arr = ast_list(fields.get(1).ok_or("DataDecl missing params")?)?;
            let params = params_arr
                .iter()
                .map(convert_type_param)
                .collect::<Result<Vec<_>, _>>()?;
            let ctors_arr = ast_list(fields.get(2).ok_or("DataDecl missing ctors")?)?;
            let mut ctors = Vec::with_capacity(ctors_arr.len());
            for c in ctors_arr {
                ctors.push(Spanned::new(convert_data_ctor(c, bag, file)?, zero_span()));
            }
            let deriving = match fields.get(4) {
                Some(v) => ast_list(v)?
                    .iter()
                    .map(|d| ast_text(d).map(str::to_owned))
                    .collect::<Result<Vec<_>, _>>()?,
                None => Vec::new(),
            };
            Ok(Decl::Data {
                vis: convert_vis(fields.get(3)),
                name,
                params,
                ctors,
                deriving,
            })
        }
        "ClassDecl" => {
            let supers = ast_list(fields.first().ok_or("ClassDecl missing supers")?)?
                .iter()
                .map(|c| convert_constraint(c).map(|tc| Spanned::new(tc, zero_span())))
                .collect::<Result<Vec<_>, _>>()?;
            let name = ast_text(fields.get(1).ok_or("ClassDecl missing name")?)?.to_owned();
            let params = ast_list(fields.get(2).ok_or("ClassDecl missing params")?)?
                .iter()
                .map(convert_type_param)
                .collect::<Result<Vec<_>, _>>()?;
            let methods = ast_list(fields.get(3).ok_or("ClassDecl missing methods")?)?
                .iter()
                .map(|m| {
                    let pair = ast_list(m)?;
                    let mname = ast_text(pair.first().ok_or("Method missing name")?)?.to_owned();
                    let mty = convert_type(pair.get(1).ok_or("Method missing type")?)?;
                    Ok(Spanned::new(
                        ClassMethodSig {
                            name: mname,
                            ty: Spanned::new(mty, zero_span()),
                        },
                        zero_span(),
                    ))
                })
                .collect::<Result<Vec<_>, String>>()?;
            let vis = convert_vis(fields.get(4));
            Ok(Decl::Class {
                vis,
                supers,
                name,
                params,
                methods,
                defaults: Vec::new(),
            })
        }
        "EffectDecl" => {
            let name = ast_text(fields.first().ok_or("EffectDecl missing name")?)?.to_owned();
            let params = ast_list(fields.get(1).ok_or("EffectDecl missing params")?)?
                .iter()
                .map(convert_type_param)
                .collect::<Result<Vec<_>, _>>()?;
            let ops = ast_list(fields.get(2).ok_or("EffectDecl missing ops")?)?
                .iter()
                .map(|op| {
                    let pair = ast_list(op)?;
                    let op_name =
                        ast_text(pair.first().ok_or("EffectOp missing name")?)?.to_owned();
                    let op_ty = convert_type(pair.get(1).ok_or("EffectOp missing type")?)?;
                    Ok(Spanned::new(
                        EffectOpSig {
                            name: op_name,
                            ty: Spanned::new(op_ty, zero_span()),
                        },
                        zero_span(),
                    ))
                })
                .collect::<Result<Vec<_>, String>>()?;
            let vis = convert_vis(fields.get(3));
            Ok(Decl::Effect {
                vis,
                name,
                params,
                ops,
            })
        }
        "InstanceDecl" => {
            let constraints = ast_list(fields.first().ok_or("InstanceDecl missing constraints")?)?
                .iter()
                .map(|c| convert_constraint(c).map(|tc| Spanned::new(tc, zero_span())))
                .collect::<Result<Vec<_>, _>>()?;
            let class_name =
                ast_text(fields.get(1).ok_or("InstanceDecl missing class")?)?.to_owned();
            let args = ast_list(fields.get(2).ok_or("InstanceDecl missing args")?)?
                .iter()
                .map(|a| convert_type(a).map(|t| Spanned::new(t, zero_span())))
                .collect::<Result<Vec<_>, _>>()?;
            let methods_arr = ast_list(fields.get(3).ok_or("InstanceDecl missing methods")?)?;
            let mut methods = Vec::with_capacity(methods_arr.len());
            for m in methods_arr {
                let AstValue::Node {
                    fields: mfields, ..
                } = m
                else {
                    return Err(format!("expected FunEqDecl in InstanceDecl, found {m:?}"));
                };
                methods.push(Spanned::new(
                    convert_fun_eq(mfields, bag, file)?,
                    zero_span(),
                ));
            }
            Ok(Decl::Instance {
                constraints,
                class_name,
                args,
                methods,
            })
        }
        "DefaultDecl" => {
            let types = ast_list(fields.first().ok_or("DefaultDecl missing types")?)?
                .iter()
                .map(|t| convert_type(t).map(|ty| Spanned::new(ty, zero_span())))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Decl::Default { types })
        }
        "TypeSigDecl" => {
            let name = ast_text(fields.first().ok_or("TypeSigDecl missing name")?)?.to_owned();
            let ty = convert_type(fields.get(1).ok_or("TypeSigDecl missing ty")?)?;
            let vis = convert_vis(fields.get(2));
            Ok(Decl::TypeSig {
                vis,
                name,
                is_lazy: false,
                ty: Spanned::new(ty, zero_span()),
            })
        }
        "FunEqDecl" => Ok(Decl::FunEq(convert_fun_eq(fields, bag, file)?)),
        other => Err(format!("unknown Decl constructor `{other}`")),
    }
}

fn convert_data_ctor(
    v: &AstValue,
    bag: &mut DiagnosticBag,
    file: &str,
) -> Result<DataCtor, String> {
    let AstValue::Node {
        constructor,
        fields,
        ..
    } = v
    else {
        return Err(format!("expected DataCtor node, found {v:?}"));
    };
    match constructor.as_str() {
        "PositionalCtor" => {
            let name = ast_text(fields.first().ok_or("PositionalCtor missing name")?)?.to_owned();
            let args = ast_list(fields.get(1).ok_or("PositionalCtor missing args")?)?
                .iter()
                .map(|a| convert_type(a).map(|t| Spanned::new(t, zero_span())))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(DataCtor {
                name,
                kind: CtorKind::Positional(args),
            })
        }
        "RecordCtor" => {
            let name = ast_text(fields.first().ok_or("RecordCtor missing name")?)?.to_owned();
            let f_arr = ast_list(fields.get(1).ok_or("RecordCtor missing fields")?)?;
            if f_arr.is_empty() {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E01011"),
                    Span::new(file, 1, 1, zero_span()),
                    format!("empty record constructor `{name} {{}}` is not allowed"),
                ));
            }
            let mut rec_fields = Vec::with_capacity(f_arr.len());
            for f in f_arr {
                let AstValue::Node { fields: ff, .. } = f else {
                    return Err(format!("expected Field node, found {f:?}"));
                };
                let fname = ast_text(ff.first().ok_or("Field missing name")?)?.to_owned();
                let fty = convert_type(ff.get(1).ok_or("Field missing type")?)?;
                rec_fields.push(Spanned::new(
                    RecordField {
                        vis: convert_vis(ff.get(2)),
                        name: fname,
                        ty: Spanned::new(fty, zero_span()),
                    },
                    zero_span(),
                ));
            }
            Ok(DataCtor {
                name,
                kind: CtorKind::Record(rec_fields),
            })
        }
        "GadtCtor" => {
            let name = ast_text(fields.first().ok_or("GadtCtor missing name")?)?.to_owned();
            let ty = convert_type(fields.get(1).ok_or("GadtCtor missing type")?)?;
            Ok(DataCtor {
                name,
                kind: CtorKind::Gadt(Spanned::new(ty, zero_span())),
            })
        }
        other => Err(format!("unknown DataCtor constructor `{other}`")),
    }
}

fn convert_fun_eq(
    fields: &[AstValue],
    bag: &mut DiagnosticBag,
    file: &str,
) -> Result<FunEq, String> {
    let name = ast_text(fields.first().ok_or("FunEqDecl missing name")?)?.to_owned();
    let params = ast_list(fields.get(1).ok_or("FunEqDecl missing params")?)?
        .iter()
        .map(|p| convert_pat(p).map(|pat| Spanned::new(pat, zero_span())))
        .collect::<Result<Vec<_>, _>>()?;
    let body_val = fields.get(2).ok_or("FunEqDecl missing body")?;
    let body = convert_body(body_val)?;
    let where_val = fields.get(3).ok_or("FunEqDecl missing where")?;
    let where_list = ast_list(where_val)?;
    let mut where_clauses = Vec::new();
    if !where_list.is_empty() {
        let mut items = Vec::with_capacity(where_list.len());
        for w in where_list {
            items.push(Spanned::new(convert_where_item(w, bag, file)?, zero_span()));
        }
        where_clauses.push(Spanned::new(items, zero_span()));
    }
    Ok(FunEq {
        name,
        is_lazy: false,
        params,
        body,
        where_clauses,
    })
}

fn convert_body(v: &AstValue) -> Result<EqBody, String> {
    if let AstValue::Node {
        constructor,
        fields,
        ..
    } = v
        && constructor == "GuardedBody"
    {
        let branches = ast_list(fields.first().ok_or("GuardedBody missing branches")?)?;
        let mut out = Vec::with_capacity(branches.len());
        for b in branches {
            let pair = ast_list(b)?;
            let cond = match pair.first() {
                Some(AstValue::Text(s)) if s == "otherwise" => GuardCond::Otherwise,
                Some(e) => GuardCond::Expr(Spanned::new(convert_expr(e)?, zero_span())),
                None => return Err("missing guard condition".to_owned()),
            };
            let rhs = convert_expr(pair.get(1).ok_or("missing guard rhs")?)?;
            out.push(Spanned::new(
                GuardBranch {
                    cond: Spanned::new(cond, zero_span()),
                    body: Spanned::new(rhs, zero_span()),
                },
                zero_span(),
            ));
        }
        return Ok(EqBody::Guarded(out));
    }
    Ok(EqBody::Simple(Spanned::new(convert_expr(v)?, zero_span())))
}

fn convert_where_item(
    v: &AstValue,
    bag: &mut DiagnosticBag,
    file: &str,
) -> Result<WhereItem, String> {
    let AstValue::Node {
        constructor,
        fields,
        ..
    } = v
    else {
        return Err(format!("expected WhereBind node, found {v:?}"));
    };
    match constructor.as_str() {
        "WhereSig" => {
            let name = ast_text(fields.first().ok_or("WhereSig missing name")?)?.to_owned();
            let ty = convert_type(fields.get(1).ok_or("WhereSig missing ty")?)?;
            Ok(WhereItem::Sig {
                name,
                is_lazy: false,
                ty: Spanned::new(ty, zero_span()),
            })
        }
        "WhereEq" | "WhereLazyEq" => {
            let name = ast_text(fields.first().ok_or("WhereEq missing name")?)?.to_owned();
            let params = ast_list(fields.get(1).ok_or("WhereEq missing params")?)?
                .iter()
                .map(|p| convert_pat(p).map(|pat| Spanned::new(pat, zero_span())))
                .collect::<Result<Vec<_>, _>>()?;
            let body = convert_body(fields.get(2).ok_or("WhereEq missing body")?)?;
            if let Some(nested) = fields.get(3)
                && !ast_list(nested)?.is_empty()
            {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E01008"),
                    Span::new(file, 1, 1, zero_span()),
                    "nested `where` inside a `where` binding is not allowed",
                ));
            }
            Ok(WhereItem::Eq(FunEq {
                name,
                is_lazy: constructor == "WhereLazyEq",
                params,
                body,
                where_clauses: Vec::new(),
            }))
        }
        other => Err(format!("unknown WhereBind constructor `{other}`")),
    }
}

fn convert_type_param(v: &AstValue) -> Result<TypeParam, String> {
    match v {
        AstValue::Text(s) => Ok(TypeParam::unannotated(s)),
        AstValue::Node {
            constructor,
            fields,
            ..
        } if constructor == "TypeParam" => {
            let name = ast_text(fields.first().ok_or("TypeParam missing name")?)?.to_owned();
            let kind = match fields.get(1) {
                Some(AstValue::Null) | None => None,
                Some(kv) => Some(Spanned::new(convert_kind(kv)?, zero_span())),
            };
            Ok(TypeParam { name, kind })
        }
        other => Err(format!("expected TypeParam, found {other:?}")),
    }
}

fn convert_kind(v: &AstValue) -> Result<KindExpr, String> {
    let AstValue::Node {
        constructor,
        fields,
        ..
    } = v
    else {
        return Err(format!("expected Kind node, found {v:?}"));
    };
    match constructor.as_str() {
        "KindStar" => Ok(KindExpr::Star),
        "KindValue" => Ok(KindExpr::Value(
            ast_text(fields.first().ok_or("KindValue missing name")?)?.to_owned(),
        )),
        "KindArrow" => {
            let l = convert_kind(fields.first().ok_or("KindArrow missing lhs")?)?;
            let r = convert_kind(fields.get(1).ok_or("KindArrow missing rhs")?)?;
            Ok(KindExpr::Arrow(
                Box::new(Spanned::new(l, zero_span())),
                Box::new(Spanned::new(r, zero_span())),
            ))
        }
        other => Err(format!("unknown Kind constructor `{other}`")),
    }
}

fn convert_constraint(v: &AstValue) -> Result<TypeConstraint, String> {
    let AstValue::Node {
        constructor,
        fields,
        ..
    } = v
    else {
        return Err(format!("expected Constraint node, found {v:?}"));
    };
    if constructor != "Constraint" {
        return Err(format!("unknown Constraint constructor `{constructor}`"));
    }
    let class_name = ast_text(fields.first().ok_or("Constraint missing class")?)?.to_owned();
    let args = ast_list(fields.get(1).ok_or("Constraint missing args")?)?
        .iter()
        .map(|a| convert_type(a).map(|t| Spanned::new(t, zero_span())))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(TypeConstraint { class_name, args })
}

fn convert_type(v: &AstValue) -> Result<TypeExpr, String> {
    let AstValue::Node {
        constructor,
        fields,
        ..
    } = v
    else {
        return Err(format!("expected Type node, found {v:?}"));
    };
    match constructor.as_str() {
        "TyUnit" => Ok(TypeExpr::Unit),
        "TyCon" => {
            let name = ast_text(fields.first().ok_or("TyCon missing name")?)?;
            if name == "Unit" {
                Ok(TypeExpr::Unit)
            } else {
                Ok(TypeExpr::Con(name.to_owned()))
            }
        }
        "TyVar" => Ok(TypeExpr::Var(
            ast_text(fields.first().ok_or("TyVar missing name")?)?.to_owned(),
        )),
        "TyApp" => {
            let f = convert_type(fields.first().ok_or("TyApp missing fun")?)?;
            let a = convert_type(fields.get(1).ok_or("TyApp missing arg")?)?;
            Ok(TypeExpr::App(
                Box::new(Spanned::new(f, zero_span())),
                Box::new(Spanned::new(a, zero_span())),
            ))
        }
        "TyTuple" => {
            let elems = ast_list(fields.first().ok_or("TyTuple missing elems")?)?
                .iter()
                .map(|e| convert_type(e).map(|t| Spanned::new(t, zero_span())))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(TypeExpr::Tuple(elems))
        }
        "TyFun" => {
            let p = convert_type(fields.first().ok_or("TyFun missing param")?)?;
            let r = convert_type(fields.get(1).ok_or("TyFun missing ret")?)?;
            let effect = match fields.get(2) {
                Some(AstValue::Null) | None => None,
                Some(ev) => Some(convert_effect_row(ev)?),
            };
            Ok(TypeExpr::Fun {
                param: Box::new(Spanned::new(p, zero_span())),
                effect,
                ret: Box::new(Spanned::new(r, zero_span())),
            })
        }
        "TyDepFun" => {
            let param_name =
                ast_text(fields.first().ok_or("TyDepFun missing param_name")?)?.to_owned();
            let p = convert_type(fields.get(1).ok_or("TyDepFun missing param")?)?;
            let r = convert_type(fields.get(2).ok_or("TyDepFun missing ret")?)?;
            let effect = match fields.get(3) {
                Some(AstValue::Null) | None => None,
                Some(ev) => Some(convert_effect_row(ev)?),
            };
            Ok(TypeExpr::DepFun {
                param_name,
                param: Box::new(Spanned::new(p, zero_span())),
                effect,
                ret: Box::new(Spanned::new(r, zero_span())),
            })
        }
        "TyEffectAnnotated" => {
            let row = convert_effect_row(fields.first().ok_or("TyEffectAnnotated missing row")?)?;
            let inner = convert_type(fields.get(1).ok_or("TyEffectAnnotated missing ty")?)?;
            Ok(TypeExpr::EffectAnnotated {
                effect: row,
                ty: Box::new(Spanned::new(inner, zero_span())),
            })
        }
        "TyConstrained" => {
            let constraints = ast_list(fields.first().ok_or("TyConstrained missing constraints")?)?
                .iter()
                .map(|c| convert_constraint(c).map(|tc| Spanned::new(tc, zero_span())))
                .collect::<Result<Vec<_>, _>>()?;
            let ty = convert_type(fields.get(1).ok_or("TyConstrained missing ty")?)?;
            Ok(TypeExpr::Constrained {
                constraints,
                ty: Box::new(Spanned::new(ty, zero_span())),
            })
        }
        "TyRefined" | "TyRefinement" => {
            let var = ast_text(fields.first().ok_or("TyRefined missing var")?)?.to_owned();
            let base = convert_type(fields.get(1).ok_or("TyRefined missing base")?)?;
            let pred = convert_expr(fields.get(2).ok_or("TyRefined missing pred")?)?;
            Ok(TypeExpr::Refined {
                var,
                base: Box::new(Spanned::new(base, zero_span())),
                pred: Box::new(Spanned::new(pred, zero_span())),
            })
        }
        "TyIntLit" => {
            let raw = ast_text(fields.first().ok_or("TyIntLit missing val")?)?;
            let n = BigInt::from_decimal(raw).map_err(|e| e.to_string())?;
            Ok(TypeExpr::IntLit(n))
        }
        "TyArith" => {
            let op = match ast_text(fields.first().ok_or("TyArith missing op")?)? {
                "+" => TypeArithOp::Add,
                "-" => TypeArithOp::Sub,
                "*" => TypeArithOp::Mul,
                other => return Err(format!("unknown TyArith op `{other}`")),
            };
            let lhs = convert_type(fields.get(1).ok_or("TyArith missing lhs")?)?;
            let rhs = convert_type(fields.get(2).ok_or("TyArith missing rhs")?)?;
            Ok(TypeExpr::Arith {
                op,
                lhs: Box::new(Spanned::new(lhs, zero_span())),
                rhs: Box::new(Spanned::new(rhs, zero_span())),
            })
        }
        "TyLazy" => {
            let inner = convert_type(fields.first().ok_or("TyLazy missing inner")?)?;
            Ok(TypeExpr::Lazy(Box::new(Spanned::new(inner, zero_span()))))
        }
        other => Err(format!("unknown Type constructor `{other}`")),
    }
}

fn convert_pat(v: &AstValue) -> Result<Pattern, String> {
    let AstValue::Node {
        constructor,
        fields,
        ..
    } = v
    else {
        return Err(format!("expected Pat node, found {v:?}"));
    };
    match constructor.as_str() {
        "PatWildcard" => Ok(Pattern::Wildcard),
        "PatUnit" => Ok(Pattern::Unit),
        "PatVar" => Ok(Pattern::Var(
            ast_text(fields.first().ok_or("PatVar missing name")?)?.to_owned(),
        )),
        "PatLazy" => Ok(Pattern::Lazy(Box::new(Spanned::new(
            convert_pat(fields.first().ok_or("PatLazy missing inner")?)?,
            zero_span(),
        )))),
        "PatBool" => match ast_text(fields.first().ok_or("PatBool missing value")?)? {
            "True" => Ok(Pattern::Bool(true)),
            "False" => Ok(Pattern::Bool(false)),
            other => Err(format!("invalid PatBool `{other}`")),
        },
        "PatNat" => {
            let raw = ast_text(fields.first().ok_or("PatNat missing digits")?)?;
            let n = BigNat::from_decimal(raw).map_err(|e| e.to_string())?;
            Ok(Pattern::Nat(n))
        }
        "PatRat" => {
            let raw = ast_text(fields.first().ok_or("PatRat missing literal")?)?;
            let r = BigRat::from_literal(raw).map_err(|e| e.to_string())?;
            Ok(Pattern::Rat(r))
        }
        "PatString" => Ok(Pattern::String(
            ast_text(fields.first().ok_or("PatString missing text")?)?.to_owned(),
        )),
        "PatSymbol" => Ok(Pattern::Symbol(
            ast_text(fields.first().ok_or("PatSymbol missing name")?)?.to_owned(),
        )),
        "PatTuple" => {
            let elems = ast_list(fields.first().ok_or("PatTuple missing elems")?)?
                .iter()
                .map(|e| convert_pat(e).map(|p| Spanned::new(p, zero_span())))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Pattern::Tuple(elems))
        }
        "PatList" => {
            let elems = ast_list(fields.first().ok_or("PatList missing elems")?)?
                .iter()
                .map(|e| convert_pat(e).map(|p| Spanned::new(p, zero_span())))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Pattern::List(elems))
        }
        "PatCon" => {
            let name = ast_text(fields.first().ok_or("PatCon missing name")?)?.to_owned();
            let args = ast_list(fields.get(1).ok_or("PatCon missing args")?)?
                .iter()
                .map(|a| convert_pat(a).map(|p| Spanned::new(p, zero_span())))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Pattern::Con { name, args })
        }
        "PatRecord" => {
            let name = ast_text(fields.first().ok_or("PatRecord missing name")?)?.to_owned();
            let pair_list = ast_list(fields.get(1).ok_or("PatRecord missing fields")?)?;
            let mut out = Vec::with_capacity(pair_list.len());
            for pair_val in pair_list {
                let pair = ast_list(pair_val)?;
                let fname =
                    ast_text(pair.first().ok_or("PatRecord field missing name")?)?.to_owned();
                let fpat = convert_pat(pair.get(1).ok_or("PatRecord field missing pat")?)?;
                out.push((fname, Spanned::new(fpat, zero_span())));
            }
            Ok(Pattern::Record { name, fields: out })
        }
        other => Err(format!("unknown Pat constructor `{other}`")),
    }
}

fn convert_expr(v: &AstValue) -> Result<Expr, String> {
    let AstValue::Node {
        constructor,
        fields,
        ..
    } = v
    else {
        return Err(format!("expected Expr node, found {v:?}"));
    };
    match constructor.as_str() {
        "ExprUnit" => Ok(Expr::Unit),
        "ExprVar" => Ok(Expr::Var(
            ast_text(fields.first().ok_or("ExprVar missing name")?)?.to_owned(),
        )),
        "ExprCon" => Ok(Expr::Con(
            ast_text(fields.first().ok_or("ExprCon missing name")?)?.to_owned(),
        )),
        "ExprNat" => {
            let raw = ast_text(fields.first().ok_or("ExprNat missing digits")?)?;
            Ok(Expr::Nat(
                BigNat::from_decimal(raw).map_err(|e| e.to_string())?,
            ))
        }
        "ExprRat" => {
            let raw = ast_text(fields.first().ok_or("ExprRat missing literal")?)?;
            Ok(Expr::Rat(
                BigRat::from_literal(raw).map_err(|e| e.to_string())?,
            ))
        }
        "ExprString" => Ok(Expr::String(
            ast_text(fields.first().ok_or("ExprString missing text")?)?.to_owned(),
        )),
        "ExprSymbol" => Ok(Expr::Symbol(
            ast_text(fields.first().ok_or("ExprSymbol missing name")?)?.to_owned(),
        )),
        "ExprNeg" => Ok(Expr::Neg(Box::new(Spanned::new(
            convert_expr(fields.first().ok_or("ExprNeg missing inner")?)?,
            zero_span(),
        )))),
        "ExprLazy" => Ok(Expr::Lazy(Box::new(Spanned::new(
            convert_expr(fields.first().ok_or("ExprLazy missing inner")?)?,
            zero_span(),
        )))),
        "ExprApp" => {
            let f = convert_expr(fields.first().ok_or("ExprApp missing fun")?)?;
            let a = convert_expr(fields.get(1).ok_or("ExprApp missing arg")?)?;
            Ok(Expr::App(
                Box::new(Spanned::new(f, zero_span())),
                Box::new(Spanned::new(a, zero_span())),
            ))
        }
        "ExprBinOp" => {
            let op_str = ast_text(fields.first().ok_or("ExprBinOp missing op")?)?;
            let op = match op_str {
                "**" => BinOp::Pow,
                "*" => BinOp::Mul,
                "/" => BinOp::Div,
                "%" => BinOp::Mod,
                "+" => BinOp::Add,
                "-" => BinOp::Sub,
                "++" => BinOp::Concat,
                ":" => BinOp::Cons,
                "==" => BinOp::Eq,
                "/=" => BinOp::Ne,
                "<" => BinOp::Lt,
                "<=" => BinOp::Le,
                ">" => BinOp::Gt,
                ">=" => BinOp::Ge,
                "&&" => BinOp::And,
                "||" => BinOp::Or,
                other => return Err(format!("unknown binary operator `{other}`")),
            };
            let lhs = convert_expr(fields.get(1).ok_or("ExprBinOp missing lhs")?)?;
            let rhs = convert_expr(fields.get(2).ok_or("ExprBinOp missing rhs")?)?;
            Ok(Expr::BinOp {
                op,
                lhs: Box::new(Spanned::new(lhs, zero_span())),
                rhs: Box::new(Spanned::new(rhs, zero_span())),
            })
        }
        "ExprTernary" => {
            let cond = convert_expr(fields.first().ok_or("ExprTernary missing cond")?)?;
            let then_br = convert_expr(fields.get(1).ok_or("ExprTernary missing then")?)?;
            let else_br = convert_expr(fields.get(2).ok_or("ExprTernary missing else")?)?;
            Ok(Expr::Ternary {
                cond: Box::new(Spanned::new(cond, zero_span())),
                then_br: Box::new(Spanned::new(then_br, zero_span())),
                else_br: Box::new(Spanned::new(else_br, zero_span())),
            })
        }
        "ExprTuple" => {
            let elems = ast_list(fields.first().ok_or("ExprTuple missing elems")?)?
                .iter()
                .map(|e| convert_expr(e).map(|ex| Spanned::new(ex, zero_span())))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Expr::Tuple(elems))
        }
        "ExprList" => {
            let elems = ast_list(fields.first().ok_or("ExprList missing elems")?)?
                .iter()
                .map(|e| convert_expr(e).map(|ex| Spanned::new(ex, zero_span())))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Expr::List(elems))
        }
        "ExprRecord" => {
            let name = ast_text(fields.first().ok_or("ExprRecord missing name")?)?.to_owned();
            let pair_list = ast_list(fields.get(1).ok_or("ExprRecord missing fields")?)?;
            let mut out = Vec::with_capacity(pair_list.len());
            for pair_val in pair_list {
                let pair = ast_list(pair_val)?;
                let fname =
                    ast_text(pair.first().ok_or("ExprRecord field missing name")?)?.to_owned();
                let fval = convert_expr(pair.get(1).ok_or("ExprRecord field missing expr")?)?;
                out.push((fname, Spanned::new(fval, zero_span())));
            }
            Ok(Expr::Record { name, fields: out })
        }
        "ExprCase" => {
            let scrutinee = convert_expr(fields.first().ok_or("ExprCase missing scrutinee")?)?;
            let branch_list = ast_list(fields.get(1).ok_or("ExprCase missing branches")?)?;
            let mut branches = Vec::with_capacity(branch_list.len());
            for b in branch_list {
                let pair = ast_list(b)?;
                let pat = convert_pat(pair.first().ok_or("CaseBranch missing pat")?)?;
                let body = convert_body(pair.get(1).ok_or("CaseBranch missing body")?)?;
                branches.push(Spanned::new(
                    CaseBranch {
                        pat: Spanned::new(pat, zero_span()),
                        body,
                    },
                    zero_span(),
                ));
            }
            Ok(Expr::Case {
                scrutinee: Box::new(Spanned::new(scrutinee, zero_span())),
                branches,
            })
        }
        "ExprAssume" => {
            let cond = convert_expr(fields.first().ok_or("ExprAssume missing cond")?)?;
            let body = convert_expr(fields.get(1).ok_or("ExprAssume missing body")?)?;
            Ok(Expr::Assume {
                cond: Box::new(Spanned::new(cond, zero_span())),
                body: Box::new(Spanned::new(body, zero_span())),
            })
        }
        "ExprPerform" => {
            let effect = match fields.first() {
                Some(AstValue::Null) | None => None,
                Some(v) => Some(ast_text(v)?.to_owned()),
            };
            let op = ast_text(fields.get(1).ok_or("ExprPerform missing op")?)?.to_owned();
            let args = ast_list(fields.get(2).ok_or("ExprPerform missing args")?)?
                .iter()
                .map(|a| convert_expr(a).map(|e| Spanned::new(e, zero_span())))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Expr::Perform { effect, op, args })
        }
        "ExprHandle" => {
            let body = convert_expr(fields.first().ok_or("ExprHandle missing body")?)?;
            let ret_arr = ast_list(fields.get(1).ok_or("ExprHandle missing return_clauses")?)?;
            let mut return_clauses = Vec::with_capacity(ret_arr.len());
            for rc in ret_arr {
                let pair = ast_list(rc)?;
                let pat = convert_pat(pair.first().ok_or("ReturnClause missing pat")?)?;
                let rbody = convert_expr(pair.get(1).ok_or("ReturnClause missing body")?)?;
                return_clauses.push(Spanned::new(
                    HandleReturnClause {
                        pat: Spanned::new(pat, zero_span()),
                        body: Spanned::new(rbody, zero_span()),
                    },
                    zero_span(),
                ));
            }
            let op_arr = ast_list(fields.get(2).ok_or("ExprHandle missing op_clauses")?)?;
            let mut op_clauses = Vec::with_capacity(op_arr.len());
            for oc in op_arr {
                let items = ast_list(oc)?;
                let eff = match items.first() {
                    Some(AstValue::Null) | None => None,
                    Some(v) => Some(ast_text(v)?.to_owned()),
                };
                let op = ast_text(items.get(1).ok_or("OpClause missing op")?)?.to_owned();
                let params = ast_list(items.get(2).ok_or("OpClause missing params")?)?
                    .iter()
                    .map(|p| convert_pat(p).map(|pat| Spanned::new(pat, zero_span())))
                    .collect::<Result<Vec<_>, _>>()?;
                let obody = convert_expr(items.get(3).ok_or("OpClause missing body")?)?;
                op_clauses.push(Spanned::new(
                    HandleOpClause {
                        effect: eff,
                        op,
                        params,
                        body: Spanned::new(obody, zero_span()),
                    },
                    zero_span(),
                ));
            }
            Ok(Expr::Handle {
                body: Box::new(Spanned::new(body, zero_span())),
                return_clauses,
                op_clauses,
            })
        }
        "ExprResume" => Ok(Expr::Resume),
        other => Err(format!("unknown Expr constructor `{other}`")),
    }
}

fn convert_effect_row(v: &AstValue) -> Result<EffectRowExpr, String> {
    let AstValue::Node {
        constructor,
        fields,
        ..
    } = v
    else {
        return Err(format!("expected EffRow node, found {v:?}"));
    };
    if constructor != "EffRow" {
        return Err(format!("unknown EffRow constructor `{constructor}`"));
    }
    let effs = ast_list(fields.first().ok_or("EffRow missing effects")?)?
        .iter()
        .map(|e| convert_type(e).map(|t| Spanned::new(t, zero_span())))
        .collect::<Result<Vec<_>, _>>()?;
    let tail = match fields.get(1) {
        Some(AstValue::Null) | None => None,
        Some(tv) => Some(Spanned::new(ast_text(tv)?.to_owned(), zero_span())),
    };
    Ok(EffectRowExpr {
        effects: effs,
        tail,
        bare_vars: Vec::new(),
    })
}
