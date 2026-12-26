//! The names of the Haskell types that every program can write, and the conversions of
//! `std::Haskell` between them and the Emet types (Emet ADR 0153).

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use super::{CompiledHaskellBundle, CompiledHaskellDep, HaskellDataBridge};
use crate::syntax::FloatWidth;
use crate::typesys::{Kind, Ty};

const LIST: &str = "Prelude.List";
const UNIT: &str = "Prelude.Unit";
const FN: &str = "Prelude.Fn";
const TUPLE: &str = "Prelude.Tuple";
const TEXT: &str = "Data.Text.Internal.Text";
const BYTE_STRING: &str = "Data.ByteString.Internal.ByteString";

/// The help for a type mismatch that no function of `std::Haskell` resolves.
const HELP_HASKELL_WRAPPER: &str =
    "Haskell types are distinct from Emet types; write a wrapper in the Haskell module";

fn con(name: &str) -> Ty {
    Ty::Con(name.to_owned())
}

fn app(head: Ty, args: impl IntoIterator<Item = Ty>) -> Ty {
    args.into_iter()
        .fold(head, |f, a| Ty::App(Box::new(f), Box::new(a)))
}

/// The number of parameters of the type constructor whose `Ty::Con` name is `canonical`, when
/// it is a type that Emet knows without compiling a Haskell module.
fn builtin_arity(canonical: &str) -> Option<usize> {
    match canonical {
        "Prelude.Int" | "Prelude.Integer" | "Prelude.Word" | "Prelude.Double" | "Prelude.Float"
        | "Prelude.Char" | "Prelude.Bool" | "Prelude.Ordering" | UNIT | TEXT | BYTE_STRING => {
            Some(0)
        }
        LIST | "Prelude.Maybe" => Some(1),
        FN | "Prelude.Either" => Some(2),
        _ => {
            let digits = canonical.strip_prefix(TUPLE)?;
            let n: usize = digits.parse().ok()?;
            (n >= 2 && n.to_string() == digits).then_some(n)
        }
    }
}

/// The type that `segs`, such as `hs::Prelude::Int`, names without an import.
pub(crate) fn builtin_type(segs: &[String]) -> Option<Ty> {
    let (first, rest) = segs.split_first()?;
    let (name, module) = rest.split_last()?;
    if first != "hs" {
        return None;
    }
    let string = || app(con(LIST), [con("Prelude.Char")]);
    match (module.join(".").as_str(), name.as_str()) {
        // The synonyms of mimoid's `Prelude`.
        ("Prelude", "Rational") => Some(app(con("Prelude.Ratio"), [con("Prelude.Integer")])),
        ("Prelude", "String" | "FilePath") => Some(string()),
        ("Prelude", "ShowS") => Some(app(con(FN), [string(), string()])),
        ("Prelude", _) => {
            let canonical = format!("Prelude.{name}");
            builtin_arity(&canonical).map(|_| Ty::Con(canonical))
        }
        ("Data.Text" | "Data.Text.Internal", "Text") => Some(con(TEXT)),
        ("Data.ByteString" | "Data.ByteString.Internal", "ByteString") => Some(con(BYTE_STRING)),
        _ => None,
    }
}

/// The kind `* -> ... -> *` with `arity` parameters.
pub(crate) fn kind_of_arity(arity: usize) -> Kind {
    (0..arity).fold(Kind::Star, |k, _| {
        Kind::Arrow(Box::new(Kind::Star), Box::new(k))
    })
}

/// The kind of the type that `segs` names without an import.
pub(crate) fn builtin_kind(segs: &[String]) -> Option<Kind> {
    builtin_type(segs).map(|ty| match ty {
        Ty::Con(name) => kind_of_arity(builtin_arity(&name).unwrap_or(0)),
        _ => Kind::Star,
    })
}

/// The name to write for the builtin type `canonical`, such as `hs::Data::Text::Text`.
fn builtin_display(canonical: &str) -> Option<String> {
    builtin_arity(canonical)?;
    let public = canonical.replace(".Internal.", ".");
    Some(format!("hs::{}", public.replace('.', "::")))
}

/// The types of Haskell that a project can name.
#[derive(Debug, Default)]
pub(crate) struct HaskellTypes {
    /// `Ty::Con` names.
    names: BTreeSet<String>,
    /// By the path that Emet writes, such as `hs::Data::Map::Map`.
    by_path: BTreeMap<String, String>,
    kinds: BTreeMap<String, Kind>,
    /// The path to show for each `Ty::Con` name: the one of the module that defines the type.
    shown: BTreeMap<String, String>,
    /// The data types by `Ty::Con` name, with the constructors that any module exports (Emet
    /// ADR 0151).
    data: BTreeMap<String, HaskellDataBridge>,
    /// The names of the Haskell dependencies.
    dependencies: BTreeSet<String>,
}

/// The path of the module of `dep`, such as `hs::Data::Map` or `h::Shape`.
fn module_path(dep: &CompiledHaskellDep) -> String {
    let root = dep.dep_name.split("::").next().unwrap_or("hs");
    format!("{root}::{}", dep.module_name.replace('.', "::"))
}

impl HaskellTypes {
    pub(crate) fn new(bundle: &CompiledHaskellBundle) -> Self {
        let mut out = Self {
            dependencies: bundle.deps.keys().cloned().collect(),
            ..Self::default()
        };
        for dep in bundle.all_deps() {
            out.names.extend(dep.type_names.iter().cloned());
            let mut paths = vec![module_path(dep), dep.dep_name.clone()];
            if let (Some((root, _)), Some(last)) = (
                dep.dep_name.split_once("::"),
                dep.module_name.rsplit('.').next(),
            ) && root != "hs"
            {
                paths.push(format!("{root}::{last}"));
            }
            for data in &dep.data_types {
                out.data
                    .entry(data.qualified_name.clone())
                    .and_modify(|known| known.merge(data))
                    .or_insert_with(|| data.clone());
                out.kinds
                    .insert(data.qualified_name.clone(), data.kind_scheme.kind().clone());
                for path in &paths {
                    out.by_path
                        .entry(format!("{path}::{}", data.name))
                        .or_insert_with(|| data.qualified_name.clone());
                }
            }
        }
        for name in &out.names {
            let (module, _) = name.rsplit_once('.').unwrap_or(("Prelude", name));
            let root = bundle
                .all_deps()
                .filter(|dep| !dep.dep_name.starts_with("hs::"))
                .find(|dep| dep.module_name == module)
                .and_then(|dep| dep.dep_name.split("::").next())
                .unwrap_or("hs");
            out.shown
                .insert(name.clone(), format!("{root}::{}", name.replace('.', "::")));
        }
        out
    }

    pub(crate) fn names(&self) -> &BTreeSet<String> {
        &self.names
    }

    /// The data type with the `Ty::Con` name `name`.
    pub(crate) fn data(&self, name: &str) -> Option<&HaskellDataBridge> {
        self.data.get(name)
    }

    /// The type that the path `segs` names.
    pub(crate) fn resolve(&self, segs: &[String]) -> Option<Ty> {
        builtin_type(segs).or_else(|| self.by_path.get(&segs.join("::")).cloned().map(Ty::Con))
    }

    /// The kind of the type that the path `segs` names.
    pub(crate) fn kind(&self, segs: &[String]) -> Option<Kind> {
        builtin_kind(segs).or_else(|| self.kinds.get(self.by_path.get(&segs.join("::"))?).cloned())
    }

    /// The kind of the type with the `Ty::Con` name `name`.
    pub(crate) fn kind_of(&self, name: &str) -> Option<Kind> {
        builtin_arity(name)
            .map(kind_of_arity)
            .or_else(|| self.kinds.get(name).cloned())
    }

    /// Whether `segs` is a path into a Haskell module.
    pub(crate) fn is_haskell_path(&self, segs: &[String]) -> bool {
        segs.first()
            .is_some_and(|root| root == "hs" || self.dependencies.contains(root))
    }

    /// `text` with the `Ty::Con` names of Haskell types written as Emet writes them. `imported`
    /// holds the paths of the types that the module imports.
    pub(crate) fn render(&self, text: &str, imported: &BTreeMap<String, String>) -> String {
        let is_name = |c: char| c.is_alphanumeric() || matches!(c, '_' | '\'' | '.');
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(start) = rest.find(is_name) {
            out.push_str(&rest[..start]);
            rest = &rest[start..];
            let end = rest.find(|c| !is_name(c)).unwrap_or(rest.len());
            let word = rest[..end].trim_end_matches('.');
            let shown: Cow<'_, str> = imported
                .get(word)
                .map(|s| Cow::Borrowed(s.as_str()))
                .or_else(|| builtin_display(word).map(Cow::Owned))
                .or_else(|| self.shown.get(word).map(|s| Cow::Borrowed(s.as_str())))
                .unwrap_or(Cow::Borrowed(word));
            out.push_str(&shown);
            out.push_str(&rest[word.len()..end]);
            rest = &rest[end..];
        }
        out.push_str(rest);
        out
    }
}

/// The types that `dep` exports, by `Ty::Con` name, with the path through `dep`.
pub(crate) fn exported_paths(
    dep: &CompiledHaskellDep,
) -> impl Iterator<Item = (String, String)> + '_ {
    let module = module_path(dep);
    dep.data_types
        .iter()
        .map(move |d| (d.qualified_name.clone(), format!("{module}::{}", d.name)))
}

/// Whether `ty` is a type of Haskell: a type constructor of Haskell applied to types of
/// Haskell. `names` holds the `Ty::Con` names of the compiled modules, and `is_haskell_var`
/// decides the type variables and inference variables.
pub(crate) fn is_haskell_type(
    ty: &Ty,
    names: &BTreeSet<String>,
    is_haskell_var: &dyn Fn(&Ty) -> bool,
) -> bool {
    match ty {
        Ty::Con(name) => is_haskell_con(name, names),
        Ty::App(f, a) => {
            is_haskell_type(f, names, is_haskell_var) && is_haskell_type(a, names, is_haskell_var)
        }
        Ty::Var(_) | Ty::Skolem { .. } | Ty::Meta { .. } => is_haskell_var(ty),
        _ => false,
    }
}

pub(crate) fn is_haskell_con(name: &str, names: &BTreeSet<String>) -> bool {
    builtin_arity(name).is_some() || names.contains(name)
}

fn head_and_args(ty: &Ty) -> (&Ty, Vec<&Ty>) {
    let mut args = Vec::new();
    let mut head = ty;
    while let Ty::App(f, a) = head {
        args.push(&**a);
        head = f;
    }
    args.reverse();
    (head, args)
}

/// Whether the head of `ty` is a type constructor of Haskell.
pub(crate) fn has_haskell_head(ty: &Ty, names: &BTreeSet<String>) -> bool {
    matches!(head_and_args(ty).0, Ty::Con(name) if is_haskell_con(name, names))
}

/// The part of the name shared by the two conversions of `std::Haskell` for the Haskell type
/// `head`: `Int` for `fromInt` and `toInt`.
fn conversion_of_head(head: &str) -> Option<&'static str> {
    Some(match head {
        "Prelude.Int" => "Int",
        "Prelude.Integer" => "Integer",
        "Prelude.Double" => "Double",
        "Prelude.Float" => "Float",
        "Prelude.Char" => "Char",
        "Prelude.Bool" => "Bool",
        "Prelude.Ordering" => "Ordering",
        UNIT => "Unit",
        TEXT => "Text",
        BYTE_STRING => "ByteString",
        LIST => "List",
        "Prelude.Maybe" => "Maybe",
        "Prelude.Either" => "Either",
        "Prelude.Tuple2" => "Pair",
        "Prelude.Tuple3" => "Triple",
        FN => "Fun",
        _ => return None,
    })
}

/// [`conversion_of_head`] for the conversions between `haskell` and `emet`.
fn conversion(haskell: &Ty, emet: &Ty) -> Option<&'static str> {
    let (Ty::Con(head), args) = head_and_args(haskell) else {
        return None;
    };
    if head == LIST
        && *emet == Ty::String
        && matches!(args.as_slice(), [Ty::Con(c)] if c == "Prelude.Char")
    {
        return Some("String");
    }
    let name = conversion_of_head(head)?;
    let fits = match (name, emet) {
        ("Int" | "Integer" | "Ordering", Ty::Int | Ty::Nat)
        | ("Double", Ty::Floating(FloatWidth::F64))
        | ("Float", Ty::Floating(FloatWidth::F32))
        | ("Char", Ty::Char)
        | ("Bool", Ty::Bool)
        | ("Unit", Ty::Unit)
        | ("List", Ty::List(_))
        | ("Maybe", Ty::Maybe(_))
        | ("Fun", Ty::Fun { .. }) => true,
        ("Text" | "ByteString", Ty::Con(c)) => c == name,
        ("Either", _) => is_either(emet),
        ("Pair", Ty::Tuple(ts)) => ts.len() == 2,
        ("Triple", Ty::Tuple(ts)) => ts.len() == 3,
        _ => false,
    };
    fits.then_some(name)
}

/// The help for a `case` or an equation that lacks a `_` for the values of the Haskell type
/// `name` (Emet ADR 0151). `has_constructors` tells whether Emet can use some constructor.
pub(crate) fn wildcard_help(name: &str, has_constructors: bool) -> String {
    if has_constructors {
        return format!(
            "Haskell type `{name}` has constructors that Emet cannot match; add a `_` branch"
        );
    }
    let convert = conversion_of_head(name)
        .map(|part| format!("Haskell.to{part}"))
        .filter(|function| crate::stdlib::lookup_by_canonical(function).is_some())
        .map_or_else(
            || "add".to_owned(),
            |function| format!("convert with `{function}` from `std::Haskell`, or add"),
        );
    format!("Haskell type `{name}` has no constructors that Emet can match; {convert} a `_` branch")
}

fn is_either(ty: &Ty) -> bool {
    matches!(head_and_args(ty), (Ty::Con(c), args) if c == "Either" && args.len() == 2)
}

/// The help for a value of type `found` where `expected` is needed, when exactly one of them
/// is a type of Haskell.
pub(crate) fn mismatch_help(expected: &Ty, found: &Ty, names: &BTreeSet<String>) -> Option<String> {
    let undecided = |ty: &Ty| matches!(ty, Ty::Meta { .. } | Ty::Skolem { .. } | Ty::Var(_));
    let (haskell, emet, direction) = match (
        has_haskell_head(expected, names),
        has_haskell_head(found, names),
    ) {
        (true, false) => (expected, found, "from"),
        (false, true) => (found, expected, "to"),
        _ => return None,
    };
    if undecided(emet) {
        return None;
    }
    let Some(name) = conversion(haskell, emet)
        .map(|name| format!("Haskell.{direction}{name}"))
        .filter(|name| crate::stdlib::lookup_by_canonical(name).is_some())
    else {
        return Some(HELP_HASKELL_WRAPPER.to_owned());
    };
    if let Ty::List(elem) = emet
        && !has_haskell_head(elem, names)
        && !undecided(elem)
    {
        return Some(format!(
            "Haskell types are distinct from Emet types; convert the elements with `List.map` and the list with `{name}` from `std::Haskell`"
        ));
    }
    Some(convert_with(&name))
}

fn convert_with(function: &str) -> String {
    format!(
        "Haskell types are distinct from Emet types; convert with `{function}` from `std::Haskell`"
    )
}

/// The type of Haskell that corresponds to the Emet type `ty`, for a help.
fn counterpart(ty: &Ty) -> Option<Ty> {
    let list = |elem| app(con(LIST), [elem]);
    Some(match ty {
        Ty::Int | Ty::Nat => con("Prelude.Int"),
        Ty::Floating(FloatWidth::F64) => con("Prelude.Double"),
        Ty::Floating(FloatWidth::F32) => con("Prelude.Float"),
        Ty::Char => con("Prelude.Char"),
        Ty::Bool => con("Prelude.Bool"),
        Ty::Unit => con(UNIT),
        Ty::String => list(con("Prelude.Char")),
        Ty::List(elem) => list(counterpart(elem)?),
        Ty::Maybe(elem) => app(con("Prelude.Maybe"), [counterpart(elem)?]),
        Ty::Tuple(ts) => app(
            Ty::Con(format!("{TUPLE}{}", ts.len())),
            ts.iter().map(counterpart).collect::<Option<Vec<_>>>()?,
        ),
        Ty::Con(name) if name == "Text" => con(TEXT),
        Ty::Con(name) if name == "ByteString" => con(BYTE_STRING),
        _ => return None,
    })
}

/// The help for the Emet type `ty` as a value of a type variable that takes a type of Haskell.
pub(crate) fn conversion_help(ty: &Ty, names: &BTreeSet<String>) -> String {
    counterpart(ty)
        .and_then(|haskell| mismatch_help(&haskell, ty, names))
        .unwrap_or_else(|| HELP_HASKELL_WRAPPER.to_owned())
}

/// The help for the Emet type `ty` as an argument of a type constructor of Haskell.
pub(crate) fn counterpart_help(ty: &Ty) -> String {
    match counterpart(ty) {
        Some(haskell) => format!("write `{haskell}` for a value of Haskell"),
        None => "use a type of Haskell".to_owned(),
    }
}

/// The help for an operand of type `ty`, a type of Haskell or an Emet type with one inside,
/// in an operation that only has Emet types.
pub(crate) fn operand_help(ty: &Ty, names: &BTreeSet<String>) -> Option<String> {
    if !has_haskell_head(ty, names) {
        let inner: Vec<&Ty> = match ty {
            Ty::List(t) | Ty::Maybe(t) => vec![t],
            Ty::Tuple(ts) => ts.iter().collect(),
            Ty::App(f, a) => vec![f, a],
            _ => Vec::new(),
        };
        return inner.into_iter().find_map(|t| operand_help(t, names));
    }
    let candidates = [
        Ty::Int,
        Ty::Floating(FloatWidth::F64),
        Ty::Floating(FloatWidth::F32),
        Ty::Char,
        Ty::Bool,
        Ty::Unit,
        Ty::String,
        con("Text"),
        con("ByteString"),
        Ty::List(Box::new(con("Prelude.Int"))),
        Ty::Maybe(Box::new(con("Prelude.Int"))),
    ];
    candidates
        .iter()
        .filter(|emet| conversion(ty, emet).is_some())
        .find_map(|emet| mismatch_help(emet, ty, names))
        .or_else(|| Some(HELP_HASKELL_WRAPPER.to_owned()))
}
