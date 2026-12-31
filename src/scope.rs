//! Reusable deterministic lexical scope and symbol resolution (`ADR 0020`).
//!
//! Resolves local binders (`FunEq` parameters, `where` bindings, `case` patterns,
//! `handle` return/operation clauses, refinement variables), top-level declarations,
//! qualified/unqualified imports, and built-in symbols in deterministic AST order.
//! Shared between the static linter (`src/lint.rs`) and future LSP features (`ADR 0021`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::diagnostic::ByteRange;
use crate::effects::{BUILTIN_HOST_OPS, BUILTIN_TEST_OPS};
use crate::embed::HostModuleSpec;
use crate::module::{ModuleId, PackageOrigin};
use crate::stdlib::{is_std_module, module_exports, normalize_module_name, prelude_exports};
use crate::syntax::{
    CtorKind, Decl, EffectRowExpr, EqBody, Expr, FunEq, GuardCond, ImportItems, ImportTarget,
    Module, Pattern, Spanned, TypeConstraint, TypeExpr, VisibilitySpec, WhereItem,
};

/// Unique identifier for a local lexical binder within a module.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BinderId(pub usize);

impl BinderId {
    /// Returns the zero-based index of this binder.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0
    }
}

/// Namespace of a symbol or reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Namespace {
    Value,
    Type,
    Constructor,
    Field,
    Class,
    Effect,
    EffectOp,
    Module,
}

/// Syntactic origin of a local lexical binder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BinderKind {
    FunParam,
    CasePattern,
    WhereBinding,
    HandleReturnPattern,
    HandleOpPattern,
    /// A parameter pattern of a lambda (Emet ADR 0079).
    LambdaParam,
    RefinementVar,
    TypeParam,
}

impl BinderKind {
    /// Returns `true` for parameter and pattern variables subject to `E07102`.
    #[must_use]
    pub const fn is_pattern_or_param(self) -> bool {
        matches!(
            self,
            Self::FunParam
                | Self::CasePattern
                | Self::HandleReturnPattern
                | Self::HandleOpPattern
                | Self::LambdaParam
        )
    }
}

/// Metadata recorded for a single local lexical binder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinderInfo {
    pub id: BinderId,
    pub name: String,
    pub kind: BinderKind,
    pub namespace: Namespace,
    pub span: ByteRange,
    pub scope_depth: usize,
}

/// Kind of top-level declaration or member recorded in [`ScopeIndex`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TopLevelKind {
    Function,
    Data,
    Constructor,
    Field,
    TypeAlias,
    Class,
    ClassMethod,
    Effect,
    EffectOp,
}

impl TopLevelKind {
    /// Human-readable label used in `E07103` diagnostics.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Function => "function",
            Self::Data => "data type",
            Self::Constructor => "constructor",
            Self::Field => "record field",
            Self::TypeAlias => "type alias",
            Self::Class => "type class",
            Self::ClassMethod => "class method",
            Self::Effect => "effect",
            Self::EffectOp => "effect operation",
        }
    }
}

/// Identity of a top-level declaration (used to distinguish self-references from external uses).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TopLevelKey {
    Function(String),
    Data(String),
    TypeAlias(String),
    Class(String),
    Effect(String),
    Instance(usize),
    Default(usize),
}

/// Metadata recorded for a top-level declaration or member in the module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopLevelDeclInfo {
    pub index: usize,
    pub key: TopLevelKey,
    pub kind: TopLevelKind,
    pub namespace: Namespace,
    pub name: String,
    pub vis: VisibilitySpec,
    pub span: ByteRange,
    pub parent: Option<usize>,
}

/// Target that a symbol reference resolved to.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ScopeTarget {
    Local(BinderId),
    TopLevel(ModuleId, Namespace, String),
    Imported(ByteRange),
    Builtin(Namespace, String),
    Unresolved(Namespace, String),
}

/// A single symbol occurrence resolved within a module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeRef {
    pub span: ByteRange,
    pub namespace: Namespace,
    pub name: String,
    pub target: ScopeTarget,
    pub import_index: Option<usize>,
    pub owner_decl: Option<TopLevelKey>,
}

/// Usage tracking for one `import` declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportUsage {
    pub import_index: usize,
    pub span: ByteRange,
    pub target: ImportTarget,
    pub resolved_module: Option<ModuleId>,
    pub is_prelude: bool,
    pub is_empty: bool,
    pub qualified_refs: Vec<ByteRange>,
    pub resolved_refs: Vec<ByteRange>,
}

impl ImportUsage {
    /// Returns `true` when any qualified or resolved symbol reference uses this import.
    #[must_use]
    pub fn is_used(&self) -> bool {
        !self.qualified_refs.is_empty() || !self.resolved_refs.is_empty()
    }

    /// Returns a concise display name for diagnostics.
    #[must_use]
    pub fn display_name(&self) -> String {
        match &self.target {
            ImportTarget::ModulePath(segs) => segs.last().cloned().unwrap_or_default(),
            ImportTarget::RelativePath(p) => Path::new(p)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(p)
                .to_owned(),
        }
    }
}

/// Public symbols exported by a module for cross-module scope resolution.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExportedModuleSymbols {
    pub values: BTreeSet<String>,
    pub types: BTreeSet<String>,
    pub constructors: BTreeSet<String>,
    pub fields: BTreeSet<String>,
    pub classes: BTreeSet<String>,
    pub effects: BTreeSet<String>,
    pub effect_ops: BTreeSet<String>,
    pub instances: Vec<(String, Vec<String>)>,
}

impl ExportedModuleSymbols {
    /// Collects all non-private symbols exported by `module`.
    #[must_use]
    pub fn from_module(module_id: Option<&ModuleId>, module: &Module) -> Self {
        let mut out = Self::default();
        let deps = BTreeSet::new();
        for decl in &module.decls {
            Self::collect_decl(&mut out, &decl.node, module_id, None, &deps);
        }
        out
    }

    /// Collects symbols exported by `module` in `owner` that are visible from `caller`.
    #[must_use]
    pub fn from_module_for_caller(
        owner: &ModuleId,
        caller: &ModuleId,
        module: &Module,
        declared_deps: &BTreeSet<String>,
    ) -> Self {
        let mut out = Self::default();
        for decl in &module.decls {
            Self::collect_decl(
                &mut out,
                &decl.node,
                Some(owner),
                Some(caller),
                declared_deps,
            );
        }
        out
    }

    fn collect_decl(
        out: &mut Self,
        decl: &Decl,
        owner: Option<&ModuleId>,
        caller: Option<&ModuleId>,
        declared_deps: &BTreeSet<String>,
    ) {
        let visible = |vis: &VisibilitySpec| -> bool {
            match (owner, caller) {
                (Some(o), Some(c)) => is_visibility_visible(vis, o, c, declared_deps),
                _ => *vis != VisibilitySpec::Private,
            }
        };
        match decl {
            Decl::Data {
                vis, name, ctors, ..
            } if visible(vis) => {
                out.types.insert(name.clone());
                for ctor in ctors {
                    out.constructors.insert(ctor.node.name.clone());
                    if let CtorKind::Record(fields) = &ctor.node.kind {
                        for field in fields {
                            if visible(&field.node.vis) {
                                out.fields.insert(field.node.name.clone());
                            }
                        }
                    }
                }
            }
            Decl::TypeAlias { vis, name, .. } if visible(vis) => {
                out.types.insert(name.clone());
            }
            Decl::Class {
                vis, name, methods, ..
            } if visible(vis) => {
                out.classes.insert(name.clone());
                for m in methods {
                    out.values.insert(m.node.name.clone());
                }
            }
            Decl::Effect { vis, name, ops, .. } if visible(vis) => {
                out.effects.insert(name.clone());
                for op in ops {
                    out.effect_ops.insert(op.node.name.clone());
                }
            }
            Decl::TypeSig { vis, name, .. } if visible(vis) => {
                out.values.insert(name.clone());
            }
            Decl::Instance {
                class_name, args, ..
            } => {
                let heads = args
                    .iter()
                    .filter_map(|a| head_type_con_name(&a.node))
                    .collect();
                out.instances.push((class_name.clone(), heads));
            }
            _ => {}
        }
    }

    /// Builds exported symbols for a host-registered module specification (ADR 0035).
    #[must_use]
    pub fn from_host_module(spec: &HostModuleSpec) -> Self {
        let mut out = Self::default();
        for opaque in &spec.opaque_types {
            out.types.insert(opaque.name.clone());
        }
        for eff in &spec.effects {
            out.effects.insert(eff.name.clone());
            for op in &eff.ops {
                out.effect_ops.insert(op.op.clone());
            }
        }
        for func in &spec.functions {
            out.values.insert(func.name.clone());
        }
        out
    }

    /// Builds exported symbols for a built-in `std::*` module path.
    #[must_use]
    pub fn from_std_module(segments: &[String]) -> Option<Self> {
        let sub = if segments.first().is_some_and(|s| s == "std") {
            &segments[1..]
        } else {
            segments
        };
        if sub.is_empty() || !is_std_module(sub) {
            return None;
        }
        let joined = sub.join(".");
        let norm = normalize_module_name(&joined);
        let mut out = Self::default();
        for sig in module_exports(norm) {
            out.values.insert(sig.name.to_owned());
        }
        let typeclassopedia = crate::stdlib::TYPECLASSOPEDIA_MODULES;
        if typeclassopedia.contains(&norm)
            && let Some(module) = crate::stdlib::parsed_stdlib_module(norm)
        {
            for decl in &module.decls {
                Self::collect_decl(&mut out, &decl.node, None, None, &BTreeSet::new());
            }
        }
        match norm {
            "Applicative" | "Monad" => {
                out.classes.insert(norm.to_owned());
                out.classes.insert(
                    if norm == "Applicative" {
                        "Alternative"
                    } else {
                        "MonadPlus"
                    }
                    .to_owned(),
                );
            }
            "Eq" | "Show" | "Read" | "Enum" | "Bounded" | "Num" | "Real" | "Integral"
            | "Fractional" | "RealFrac" | "Semigroup" | "Monoid" | "Functor" | "MonadFail"
            | "Foldable" | "Traversable" => {
                out.classes.insert(norm.to_owned());
            }
            "Ord" => {
                out.classes.insert("Ord".to_owned());
                out.types.insert("Ordering".to_owned());
                out.types.insert("Down".to_owned());
                for c in ["LT", "EQ", "GT", "Down"] {
                    out.constructors.insert(c.to_owned());
                }
            }
            "List" | "Map" | "Set" | "IntMap" | "IntSet" | "Char" | "String" | "Symbol"
            | "Bytes" => {
                out.types.insert(norm.to_owned());
            }
            "Sequence" => {
                out.types.insert("Seq".to_owned());
                out.types.insert("ViewL".to_owned());
                out.types.insert("ViewR".to_owned());
                for c in ["EmptyL", "ConsL", "EmptyR", "SnocR"] {
                    out.constructors.insert(c.to_owned());
                }
            }
            "Tree" => {
                out.types.insert("Tree".to_owned());
                out.types.insert("Forest".to_owned());
                out.constructors.insert("Node".to_owned());
            }
            "Graph" => {
                for t in ["Graph", "Vertex", "Edge", "Bounds"] {
                    out.types.insert(t.to_owned());
                }
            }
            "Ix" => {
                out.classes.insert("Ix".to_owned());
            }
            "Array" => {
                out.types.insert("Array".to_owned());
                out.types.insert("DenseArray".to_owned());
            }
            "ST" => {
                out.effects.insert("ST".to_owned());
                out.types.insert("STRef".to_owned());
                out.types.insert("STArray".to_owned());
            }
            "Mut" => {
                out.effects.insert("Mut".to_owned());
                out.types.insert("MutRef".to_owned());
                out.types.insert("MutArray".to_owned());
            }
            "Vec" => {
                out.types.insert("Vec".to_owned());
                out.constructors.insert("Nil".to_owned());
                out.constructors.insert("Cons".to_owned());
            }
            "Fin" => {
                out.types.insert("Fin".to_owned());
                out.types.insert("SNat".to_owned());
                out.constructors.insert("FZ".to_owned());
                out.constructors.insert("FS".to_owned());
                out.constructors.insert("SZ".to_owned());
                out.constructors.insert("SS".to_owned());
            }
            "Proxy" => {
                out.types.insert("Proxy".to_owned());
                out.constructors.insert("Proxy".to_owned());
            }
            "Type.Equality" => {
                out.types.insert("EqType".to_owned());
                out.constructors.insert("Refl".to_owned());
            }
            "NonEmpty" => {
                out.types.insert("NonEmpty".to_owned());
                out.constructors.insert("NonEmpty".to_owned());
            }
            "Maybe" => {
                out.types.insert("Maybe".to_owned());
                out.constructors.insert("Nothing".to_owned());
                out.constructors.insert("Just".to_owned());
            }
            "Either" => {
                out.types.insert("Either".to_owned());
                out.constructors.insert("Left".to_owned());
                out.constructors.insert("Right".to_owned());
            }
            "Bool" => {
                out.types.insert("Bool".to_owned());
                out.constructors.insert("True".to_owned());
                out.constructors.insert("False".to_owned());
            }
            "Void" => {
                out.types.insert("Void".to_owned());
            }
            "Effect" => {
                for eff in ["Reader", "State", "Writer", "Except"] {
                    out.effects.insert(eff.to_owned());
                }
                for op in ["ask", "get", "put", "tell", "throwError"] {
                    out.effect_ops.insert(op.to_owned());
                }
            }
            "Int" => {
                for t in ["Int", "Int8", "Int16", "Int32", "Int64"] {
                    out.types.insert(t.to_owned());
                }
            }
            "Word" => {
                for t in ["Word", "Word8", "Word16", "Word32", "Word64"] {
                    out.types.insert(t.to_owned());
                }
            }
            "Ratio" => {
                out.types.insert("Ratio".to_owned());
                out.types.insert("Rat".to_owned());
            }
            "Float" | "Double" => {
                out.types.insert(norm.to_owned());
            }
            "Test" => {
                out.types.insert("TestTree".to_owned());
                out.types.insert("DependencyType".to_owned());
                out.constructors.insert("AllSucceed".to_owned());
                out.constructors.insert("AllFinish".to_owned());
            }
            "Test.Golden" => {
                out.types.insert("DeleteOutput".to_owned());
                for c in ["Never", "OnPass", "Always"] {
                    out.constructors.insert(c.to_owned());
                }
            }
            "Test.Prop" => {
                out.types.insert("Gen".to_owned());
                out.types.insert("Range".to_owned());
            }
            "Test.Prop.StateMachine" => {
                out.types.insert("StateCommand".to_owned());
            }
            "File" | "Dir" | "Path" | "Env" | "Exit" | "Timeout" | "Process" | "Time" | "Net"
            | "Console" | "Clock" => {
                out.effects.insert(norm.to_owned());
                for spec in BUILTIN_HOST_OPS {
                    if spec.effect == norm {
                        out.effect_ops.insert(spec.op.to_owned());
                        out.values.insert(spec.op.to_owned());
                    }
                }
            }
            _ => {}
        }
        Some(out)
    }

    fn contains_in(&self, ns: Namespace, name: &str) -> bool {
        match ns {
            Namespace::Value => self.values.contains(name),
            Namespace::Type => self.types.contains(name),
            Namespace::Constructor => self.constructors.contains(name),
            Namespace::Field => self.fields.contains(name),
            Namespace::Class => self.classes.contains(name),
            Namespace::Effect => self.effects.contains(name),
            Namespace::EffectOp => self.effect_ops.contains(name),
            Namespace::Module => false,
        }
    }

    fn contains_any(&self, name: &str) -> Option<Namespace> {
        if self.values.contains(name) {
            Some(Namespace::Value)
        } else if self.constructors.contains(name) {
            Some(Namespace::Constructor)
        } else if self.types.contains(name) {
            Some(Namespace::Type)
        } else if self.classes.contains(name) {
            Some(Namespace::Class)
        } else if self.effects.contains(name) {
            Some(Namespace::Effect)
        } else if self.effect_ops.contains(name) {
            Some(Namespace::EffectOp)
        } else if self.fields.contains(name) {
            Some(Namespace::Field)
        } else {
            None
        }
    }
}

/// Complete lexical scope and symbol-resolution index for one module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeIndex {
    pub module_id: ModuleId,
    pub binders: Vec<BinderInfo>,
    pub top_levels: Vec<TopLevelDeclInfo>,
    pub refs: Vec<ScopeRef>,
    pub imports: Vec<ImportUsage>,
    pub binder_ref_counts: Vec<usize>,
    pub top_level_external_refs: Vec<usize>,
    sorted_refs: Vec<usize>,
    ref_prefix_max_end: Vec<usize>,
    sorted_binders: Vec<usize>,
    binder_prefix_max_end: Vec<usize>,
    dep_effect_arg_spans: BTreeSet<(usize, usize)>,
}

impl ScopeIndex {
    /// Creates an empty [`ScopeIndex`] for `module_id`.
    #[must_use]
    pub fn empty(module_id: ModuleId) -> Self {
        Self {
            module_id,
            binders: Vec::new(),
            top_levels: Vec::new(),
            refs: Vec::new(),
            imports: Vec::new(),
            binder_ref_counts: Vec::new(),
            top_level_external_refs: Vec::new(),
            sorted_refs: Vec::new(),
            ref_prefix_max_end: Vec::new(),
            sorted_binders: Vec::new(),
            binder_prefix_max_end: Vec::new(),
            dep_effect_arg_spans: BTreeSet::new(),
        }
    }

    /// Returns `true` when `span` is a dependent parameter written as the argument of an
    /// effect row element (`<File path>`, ADR 0064).
    #[must_use]
    pub fn is_dep_effect_arg(&self, span: ByteRange) -> bool {
        self.dep_effect_arg_spans.contains(&(span.start, span.end))
    }

    /// Returns reference indices sorted by `(span.start, span.end, original_index)`.
    #[must_use]
    pub fn sorted_ref_indices(&self) -> &[usize] {
        &self.sorted_refs
    }

    /// Returns all binders whose span contains UTF-8 byte `offset`, ordered by `BinderId`.
    #[must_use]
    pub fn binders_containing(&self, offset: usize) -> Vec<&BinderInfo> {
        let hi = self
            .sorted_binders
            .partition_point(|&i| self.binders[i].span.start <= offset);
        let mut out = Vec::new();
        for j in (0..hi).rev() {
            if self.binder_prefix_max_end[j] <= offset {
                break;
            }
            let idx = self.sorted_binders[j];
            let b = &self.binders[idx];
            if offset < b.span.end {
                out.push(b);
            }
        }
        out.sort_by_key(|b| b.id.0);
        out
    }
    /// Returns unused local parameter or pattern binders (excluding `_`-prefixed names).
    #[must_use]
    pub fn unused_local_binders(&self) -> Vec<&BinderInfo> {
        self.binders
            .iter()
            .filter(|b| {
                b.kind.is_pattern_or_param()
                    && !b.name.starts_with('_')
                    && self.binder_ref_counts.get(b.id.0).copied().unwrap_or(0) == 0
            })
            .collect()
    }

    /// Returns unused `import` declarations (excluding `Prelude` and empty `()` imports).
    #[must_use]
    pub fn unused_imports(&self) -> Vec<&ImportUsage> {
        self.imports
            .iter()
            .filter(|imp| !imp.is_prelude && !imp.is_empty && !imp.is_used())
            .collect()
    }

    /// Returns unused `VisibilitySpec::Private` top-level declarations, exempting `main`
    /// and bindings in `test_bindings`.
    #[must_use]
    pub fn unused_private_top_levels(
        &self,
        test_bindings: &BTreeSet<String>,
    ) -> Vec<&TopLevelDeclInfo> {
        self.top_levels
            .iter()
            .filter(|d| {
                d.parent.is_none()
                    && matches!(
                        d.kind,
                        TopLevelKind::Function
                            | TopLevelKind::Data
                            | TopLevelKind::TypeAlias
                            | TopLevelKind::Class
                            | TopLevelKind::Effect
                    )
                    && d.vis == VisibilitySpec::Private
                    && !(d.kind == TopLevelKind::Function
                        && (d.name == "main" || test_bindings.contains(&d.name)))
                    && self
                        .top_level_external_refs
                        .get(d.index)
                        .copied()
                        .unwrap_or(0)
                        == 0
            })
            .collect()
    }

    /// Looks up local binder metadata by [`BinderId`].
    #[must_use]
    pub fn binder(&self, id: BinderId) -> Option<&BinderInfo> {
        self.binders.get(id.0)
    }

    /// Returns all references resolving to `id`.
    #[must_use]
    pub fn refs_to_binder(&self, id: BinderId) -> Vec<&ScopeRef> {
        self.refs
            .iter()
            .filter(|r| r.target == ScopeTarget::Local(id))
            .collect()
    }

    /// Finds the innermost reference whose span contains UTF-8 byte `offset`.
    #[must_use]
    pub fn ref_at_offset(&self, offset: usize) -> Option<&ScopeRef> {
        let hi = self
            .sorted_refs
            .partition_point(|&i| self.refs[i].span.start <= offset);
        let mut best: Option<(usize, usize)> = None;
        for j in (0..hi).rev() {
            if self.ref_prefix_max_end[j] <= offset {
                break;
            }
            let idx = self.sorted_refs[j];
            let r = &self.refs[idx];
            if offset < r.span.end {
                let len = r.span.end.saturating_sub(r.span.start);
                if best.is_none_or(|(blen, bidx)| (len, idx) < (blen, bidx)) {
                    best = Some((len, idx));
                }
            }
        }
        best.map(|(_, idx)| &self.refs[idx])
    }

    /// Finds the innermost local binder whose span contains UTF-8 byte `offset`.
    #[must_use]
    pub fn binder_at_offset(&self, offset: usize) -> Option<&BinderInfo> {
        let hi = self
            .sorted_binders
            .partition_point(|&i| self.binders[i].span.start <= offset);
        let mut best: Option<(usize, usize)> = None;
        for j in (0..hi).rev() {
            if self.binder_prefix_max_end[j] <= offset {
                break;
            }
            let idx = self.sorted_binders[j];
            let b = &self.binders[idx];
            if offset < b.span.end {
                let len = b.span.end.saturating_sub(b.span.start);
                if best.is_none_or(|(blen, bidx)| (len, idx) < (blen, bidx)) {
                    best = Some((len, idx));
                }
            }
        }
        best.map(|(_, idx)| &self.binders[idx])
    }

    /// Finds the top-level declaration whose span contains UTF-8 byte `offset`.
    #[must_use]
    pub fn top_level_at_offset(&self, offset: usize) -> Option<&TopLevelDeclInfo> {
        self.top_levels
            .iter()
            .filter(|t| t.span.start <= offset && offset < t.span.end)
            .min_by_key(|t| t.span.end.saturating_sub(t.span.start))
    }
}

/// Resolves all lexical scopes, local binders, top-level declarations, and imports in `module`.
#[must_use]
pub fn resolve_module_scope(
    module_id: &ModuleId,
    source: Option<&str>,
    module: &Module,
    external_exports: &BTreeMap<ModuleId, ExportedModuleSymbols>,
) -> ScopeIndex {
    let empty_deps = BTreeSet::new();
    resolve_module_scope_with_deps(module_id, source, module, external_exports, &empty_deps)
}

/// Resolves scopes with explicit declared dependency package names from `emet.toml`.
#[must_use]
pub fn resolve_module_scope_with_deps(
    module_id: &ModuleId,
    source: Option<&str>,
    module: &Module,
    external_exports: &BTreeMap<ModuleId, ExportedModuleSymbols>,
    declared_deps: &BTreeSet<String>,
) -> ScopeIndex {
    let empty_rel = BTreeMap::new();
    resolve_module_scope_with_deps_and_rel(
        module_id,
        source,
        module,
        external_exports,
        declared_deps,
        &empty_rel,
    )
}

/// Builds `(ModuleId, ExportedModuleSymbols)` entries for registered host modules (ADR 0122).
#[must_use]
pub(crate) fn host_module_exports(
    host_modules: &[HostModuleSpec],
) -> Vec<(ModuleId, ExportedModuleSymbols)> {
    host_modules
        .iter()
        .map(|spec| {
            let segs: Vec<String> = spec.module_name.split("::").map(str::to_owned).collect();
            (
                ModuleId::new(PackageOrigin::Host, segs),
                ExportedModuleSymbols::from_host_module(spec),
            )
        })
        .collect()
}

/// Resolves scopes with declared dependencies and resolved relative path targets.
#[must_use]
pub fn resolve_module_scope_with_deps_and_rel(
    module_id: &ModuleId,
    source: Option<&str>,
    module: &Module,
    external_exports: &BTreeMap<ModuleId, ExportedModuleSymbols>,
    declared_deps: &BTreeSet<String>,
    relative_targets: &BTreeMap<String, ModuleId>,
) -> ScopeIndex {
    let empty_hosts = BTreeSet::new();
    resolve_module_scope_with_deps_rel_and_host(
        module_id,
        source,
        module,
        external_exports,
        declared_deps,
        relative_targets,
        &empty_hosts,
    )
}

/// Resolves scopes with declared dependencies, relative path targets, and
/// registered host module names (ADR 0122).
#[must_use]
pub fn resolve_module_scope_with_deps_rel_and_host(
    module_id: &ModuleId,
    source: Option<&str>,
    module: &Module,
    external_exports: &BTreeMap<ModuleId, ExportedModuleSymbols>,
    declared_deps: &BTreeSet<String>,
    relative_targets: &BTreeMap<String, ModuleId>,
    host_modules: &BTreeSet<String>,
) -> ScopeIndex {
    let mut resolver = ScopeResolver::new(module_id.clone());
    resolver.collect_imports(
        source,
        module,
        external_exports,
        declared_deps,
        relative_targets,
        host_modules,
    );
    resolver.collect_top_levels(module);
    resolver.resolve_decls(module);
    resolver.finish()
}

/// The names of types that a module sees, without the occurrences in its declarations.
pub(crate) struct TypeNames(ScopeResolver);

impl TypeNames {
    /// The arguments are those of [`resolve_module_scope_with_deps_rel_and_host`].
    pub(crate) fn new(
        module_id: &ModuleId,
        source: &str,
        module: &Module,
        external_exports: &BTreeMap<ModuleId, ExportedModuleSymbols>,
        declared_deps: &BTreeSet<String>,
        relative_targets: &BTreeMap<String, ModuleId>,
        host_modules: &BTreeSet<String>,
    ) -> Self {
        let mut resolver = ScopeResolver::new(module_id.clone());
        resolver.collect_imports(
            Some(source),
            module,
            external_exports,
            declared_deps,
            relative_targets,
            host_modules,
        );
        resolver.collect_top_levels(module);
        Self(resolver)
    }

    /// The module that declares the type `name`, written with the qualifier `quals`.
    pub(crate) fn module_of(&self, quals: &[String], name: &str) -> Option<ModuleId> {
        let imported = if quals.is_empty() {
            let own = (Namespace::Type, name.to_owned());
            if self.0.top_by_ns.contains_key(&own) {
                return Some(self.0.module_id.clone());
            }
            self.0.find_unqualified_import(Namespace::Type, name)
        } else {
            self.0
                .find_qualified_import(quals, Some(Namespace::Type), name)
        };
        match imported {
            Some((_, ScopeTarget::TopLevel(module, Namespace::Type, _))) => Some(module),
            _ => None,
        }
    }
}

struct PreparedImport {
    import_index: usize,
    span: ByteRange,
    target_module: Option<ModuleId>,
    is_empty: bool,
    aliases: Vec<String>,
    named_items: Option<BTreeSet<String>>,
    exports: ExportedModuleSymbols,
    has_known_exports: bool,
}

#[derive(Debug, Clone, Copy)]
enum TypeContext {
    Type,
    EffectHead,
}

struct ScopeResolver {
    module_id: ModuleId,
    dep_effect_arg_spans: BTreeSet<(usize, usize)>,
    binders: Vec<BinderInfo>,
    binder_ref_counts: Vec<usize>,
    top_levels: Vec<TopLevelDeclInfo>,
    top_level_external_refs: Vec<usize>,
    /// `(Namespace, name)` -> indices into `top_levels`.
    top_by_ns: BTreeMap<(Namespace, String), Vec<usize>>,
    /// Effect operation lookup `(effect_opt, op)` -> indices into `top_levels`.
    top_effect_ops: BTreeMap<String, Vec<(String, usize)>>,
    refs: Vec<ScopeRef>,
    imports: Vec<ImportUsage>,
    prepared_imports: Vec<PreparedImport>,
    /// Stack of lexical scopes mapping value identifier -> `BinderId`.
    value_scopes: Vec<BTreeMap<String, BinderId>>,
    /// Stack of type/index variable scopes.
    type_var_scopes: Vec<BTreeMap<String, BinderId>>,
    builtin_values: BTreeSet<String>,
    builtin_types: BTreeSet<String>,
    builtin_ctors: BTreeSet<String>,
    builtin_classes: BTreeSet<String>,
    builtin_effects: BTreeSet<String>,
    builtin_effect_ops: BTreeMap<String, Vec<String>>,
    current_owner: Option<TopLevelKey>,
}

impl ScopeResolver {
    fn new(module_id: ModuleId) -> Self {
        let mut builtin_values: BTreeSet<String> = prelude_exports()
            .into_iter()
            .map(|e| e.name.to_owned())
            .collect();
        for extra in ["not", "eq", "compare", "show", "otherwise"] {
            builtin_values.insert(extra.to_owned());
        }

        let builtin_types: BTreeSet<String> = [
            "Nat",
            "Int",
            "Rat",
            "Float",
            "Double",
            "Bool",
            "Unit",
            "Char",
            "String",
            "Symbol",
            "Ordering",
            "Bytes",
            "ByteString",
            "Text",
            "Word",
            "Word8",
            "Word16",
            "Word32",
            "Word64",
            "Int8",
            "Int16",
            "Int32",
            "Int64",
            "Ratio",
            "List",
            "Maybe",
            "NonEmpty",
            "Set",
            "Either",
            "Map",
            "Gen",
            "Range",
            "StateCommand",
            "TestTree",
            "DependencyType",
            "DeleteOutput",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();

        let builtin_ctors: BTreeSet<String> = [
            "True",
            "False",
            "Nothing",
            "Just",
            "Left",
            "Right",
            "LT",
            "EQ",
            "GT",
            "NonEmpty",
            "AllSucceed",
            "AllFinish",
            "Never",
            "OnPass",
            "Always",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();

        let builtin_classes: BTreeSet<String> = [
            "Eq",
            "Ord",
            "Ix",
            "Show",
            "Read",
            "Enum",
            "Bounded",
            "Num",
            "Real",
            "Integral",
            "Fractional",
            "RealFrac",
            "Semigroup",
            "Monoid",
            "Functor",
            "Applicative",
            "Monad",
            "MonadFail",
            "Foldable",
            "Traversable",
        ]
        .into_iter()
        .chain(crate::stdlib::TYPECLASSOPEDIA_CLASS_NAMES.iter().copied())
        .map(str::to_owned)
        .collect();

        let mut builtin_effects = BTreeSet::new();
        let mut builtin_effect_ops: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for eff in ["ST", "Mut"] {
            builtin_effects.insert(eff.to_owned());
        }
        for spec in BUILTIN_HOST_OPS.iter().chain(BUILTIN_TEST_OPS.iter()) {
            builtin_effects.insert(spec.effect.to_owned());
            builtin_effect_ops
                .entry(spec.op.to_owned())
                .or_default()
                .push(spec.effect.to_owned());
        }

        Self {
            module_id,
            dep_effect_arg_spans: BTreeSet::new(),
            binders: Vec::new(),
            binder_ref_counts: Vec::new(),
            top_levels: Vec::new(),
            top_level_external_refs: Vec::new(),
            top_by_ns: BTreeMap::new(),
            top_effect_ops: BTreeMap::new(),
            refs: Vec::new(),
            imports: Vec::new(),
            prepared_imports: Vec::new(),
            value_scopes: Vec::new(),
            type_var_scopes: Vec::new(),
            builtin_values,
            builtin_types,
            builtin_ctors,
            builtin_classes,
            builtin_effects,
            builtin_effect_ops,
            current_owner: None,
        }
    }

    fn collect_imports(
        &mut self,
        source: Option<&str>,
        module: &Module,
        external_exports: &BTreeMap<ModuleId, ExportedModuleSymbols>,
        declared_deps: &BTreeSet<String>,
        relative_targets: &BTreeMap<String, ModuleId>,
        host_modules: &BTreeSet<String>,
    ) {
        for decl in &module.decls {
            let Decl::Import {
                target,
                items,
                empty,
                ..
            } = &decl.node
            else {
                continue;
            };
            let is_empty = *empty || matches!(items, ImportItems::Empty);
            let import_index = self.imports.len();
            let named_items = if is_empty {
                None
            } else if let ImportItems::Named(names) = items {
                Some(names.iter().cloned().collect())
            } else {
                source.and_then(|src| parse_import_named_items(src, decl.span))
            };

            let (resolved_module, is_prelude, aliases, exports, has_known_exports) = if is_empty {
                let resolved = match target {
                    ImportTarget::ModulePath(segs) => {
                        self.module_id
                            .resolve_import_with_host(segs, declared_deps, host_modules)
                    }
                    ImportTarget::RelativePath(p) => relative_targets.get(p).cloned(),
                };
                (
                    resolved,
                    false,
                    Vec::new(),
                    ExportedModuleSymbols::default(),
                    true,
                )
            } else {
                match target {
                    ImportTarget::ModulePath(segs) => {
                        let is_prelude =
                            segs.as_slice() == ["std", "Prelude"] || segs.as_slice() == ["Prelude"];
                        let resolved = self.module_id.resolve_import_with_host(
                            segs,
                            declared_deps,
                            host_modules,
                        );
                        let mut aliases = build_module_aliases(segs, resolved.as_ref());

                        let (exports, has_known_exports) = if resolved
                            .as_ref()
                            .is_some_and(|m| m.package == PackageOrigin::Std)
                        {
                            if let Some(std_exp) = ExportedModuleSymbols::from_std_module(segs) {
                                (std_exp, true)
                            } else {
                                (ExportedModuleSymbols::default(), false)
                            }
                        } else if let Some(ref dep_id) = resolved
                            && let Some(ext) = external_exports.get(dep_id)
                        {
                            (ext.clone(), true)
                        } else {
                            (ExportedModuleSymbols::default(), false)
                        };

                        if segs.first().is_some_and(|s| s == "std") && segs.len() >= 2 {
                            let joined = segs[1..].join(".");
                            let norm = normalize_module_name(&joined);
                            if !aliases.iter().any(|a| a == norm) {
                                aliases.push(norm.to_owned());
                            }
                        }

                        (resolved, is_prelude, aliases, exports, has_known_exports)
                    }
                    ImportTarget::RelativePath(p) => {
                        let resolved = relative_targets.get(p).cloned();
                        let (exports, has_known_exports) = if let Some(ref dep_id) = resolved
                            && let Some(ext) = external_exports.get(dep_id)
                        {
                            (ext.clone(), true)
                        } else {
                            (ExportedModuleSymbols::default(), false)
                        };
                        let stem = Path::new(p)
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or(p);
                        let is_prelude = stem == "Prelude";
                        let mut aliases = vec![stem.to_owned()];
                        let cap = capitalize_first(stem);
                        if cap != stem {
                            aliases.push(cap);
                        }
                        (resolved, is_prelude, aliases, exports, has_known_exports)
                    }
                }
            };

            self.imports.push(ImportUsage {
                import_index,
                span: decl.span,
                target: target.clone(),
                resolved_module: resolved_module.clone(),
                is_prelude,
                is_empty,
                qualified_refs: Vec::new(),
                resolved_refs: Vec::new(),
            });
            self.prepared_imports.push(PreparedImport {
                import_index,
                span: decl.span,
                target_module: resolved_module,
                is_empty,
                aliases,
                named_items,
                exports,
                has_known_exports,
            });
        }
    }

    fn collect_top_levels(&mut self, module: &Module) {
        let mut fn_indices: BTreeMap<String, usize> = BTreeMap::new();

        // First register `Data`, `TypeAlias`, `Class`, `Effect`, and explicit `TypeSig`s
        // so function visibility comes from `TypeSig` when present.
        for decl in &module.decls {
            match &decl.node {
                Decl::Data {
                    vis, name, ctors, ..
                } => {
                    let data_idx = self.push_top_level(
                        TopLevelKey::Data(name.clone()),
                        TopLevelKind::Data,
                        Namespace::Type,
                        name.clone(),
                        vis.clone(),
                        decl.span,
                        None,
                    );
                    for ctor in ctors {
                        self.push_top_level(
                            TopLevelKey::Data(name.clone()),
                            TopLevelKind::Constructor,
                            Namespace::Constructor,
                            ctor.node.name.clone(),
                            vis.clone(),
                            ctor.span,
                            Some(data_idx),
                        );
                        if let CtorKind::Record(fields) = &ctor.node.kind {
                            for field in fields {
                                self.push_top_level(
                                    TopLevelKey::Data(name.clone()),
                                    TopLevelKind::Field,
                                    Namespace::Field,
                                    field.node.name.clone(),
                                    field.node.vis.clone(),
                                    field.span,
                                    Some(data_idx),
                                );
                            }
                        }
                    }
                }
                Decl::TypeAlias { vis, name, .. } => {
                    self.push_top_level(
                        TopLevelKey::TypeAlias(name.clone()),
                        TopLevelKind::TypeAlias,
                        Namespace::Type,
                        name.clone(),
                        vis.clone(),
                        decl.span,
                        None,
                    );
                }
                Decl::Class {
                    vis, name, methods, ..
                } => {
                    let cls_idx = self.push_top_level(
                        TopLevelKey::Class(name.clone()),
                        TopLevelKind::Class,
                        Namespace::Class,
                        name.clone(),
                        vis.clone(),
                        decl.span,
                        None,
                    );
                    for m in methods {
                        self.push_top_level(
                            TopLevelKey::Class(name.clone()),
                            TopLevelKind::ClassMethod,
                            Namespace::Value,
                            m.node.name.clone(),
                            vis.clone(),
                            m.span,
                            Some(cls_idx),
                        );
                    }
                }
                Decl::Effect { vis, name, ops, .. } => {
                    let eff_idx = self.push_top_level(
                        TopLevelKey::Effect(name.clone()),
                        TopLevelKind::Effect,
                        Namespace::Effect,
                        name.clone(),
                        vis.clone(),
                        decl.span,
                        None,
                    );
                    for op in ops {
                        let op_idx = self.push_top_level(
                            TopLevelKey::Effect(name.clone()),
                            TopLevelKind::EffectOp,
                            Namespace::EffectOp,
                            op.node.name.clone(),
                            vis.clone(),
                            op.span,
                            Some(eff_idx),
                        );
                        self.top_effect_ops
                            .entry(op.node.name.clone())
                            .or_default()
                            .push((name.clone(), op_idx));
                    }
                }
                Decl::TypeSig { vis, name, .. } if !fn_indices.contains_key(name) => {
                    let idx = self.push_top_level(
                        TopLevelKey::Function(name.clone()),
                        TopLevelKind::Function,
                        Namespace::Value,
                        name.clone(),
                        vis.clone(),
                        decl.span,
                        None,
                    );
                    fn_indices.insert(name.clone(), idx);
                }
                _ => {}
            }
        }

        // Register functions defined only by `FunEq` (missing `TypeSig`) as Private.
        for decl in &module.decls {
            if let Decl::FunEq(eq) = &decl.node
                && !fn_indices.contains_key(&eq.name)
            {
                let idx = self.push_top_level(
                    TopLevelKey::Function(eq.name.clone()),
                    TopLevelKind::Function,
                    Namespace::Value,
                    eq.name.clone(),
                    VisibilitySpec::Private,
                    decl.span,
                    None,
                );
                fn_indices.insert(eq.name.clone(), idx);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_top_level(
        &mut self,
        key: TopLevelKey,
        kind: TopLevelKind,
        namespace: Namespace,
        name: String,
        vis: VisibilitySpec,
        span: ByteRange,
        parent: Option<usize>,
    ) -> usize {
        let index = self.top_levels.len();
        self.top_levels.push(TopLevelDeclInfo {
            index,
            key,
            kind,
            namespace,
            name: name.clone(),
            vis,
            span,
            parent,
        });
        self.top_level_external_refs.push(0);
        self.top_by_ns
            .entry((namespace, name))
            .or_default()
            .push(index);
        index
    }

    fn resolve_decls(&mut self, module: &Module) {
        let mut idx = 0usize;
        while idx < module.decls.len() {
            let decl = &module.decls[idx];
            match &decl.node {
                Decl::Import { .. } => {
                    idx += 1;
                }
                Decl::Data {
                    name,
                    params,
                    ctors,
                    deriving,
                    ..
                } => {
                    self.current_owner = Some(TopLevelKey::Data(name.clone()));
                    let tvars: Vec<(String, ByteRange)> =
                        params.iter().map(|p| (p.name.clone(), decl.span)).collect();
                    self.push_type_var_scope(tvars);
                    for ctor in ctors {
                        match &ctor.node.kind {
                            CtorKind::Positional(tys) => {
                                for t in tys {
                                    self.resolve_type_expr(&t.node, t.span, TypeContext::Type);
                                }
                            }
                            CtorKind::Record(fields) => {
                                for f in fields {
                                    self.resolve_type_expr(
                                        &f.node.ty.node,
                                        f.node.ty.span,
                                        TypeContext::Type,
                                    );
                                }
                            }
                            CtorKind::Gadt(t) => {
                                let mut gadt_vars = BTreeSet::new();
                                collect_type_expr_vars(&t.node, &mut gadt_vars);
                                self.push_type_var_scope(
                                    gadt_vars.into_iter().map(|v| (v, t.span)),
                                );
                                self.resolve_type_expr(&t.node, t.span, TypeContext::Type);
                                self.type_var_scopes.pop();
                            }
                        }
                    }
                    self.type_var_scopes.pop();
                    for cls in deriving {
                        self.resolve_named_ref(Namespace::Class, cls, decl.span);
                    }
                    self.current_owner = None;
                    idx += 1;
                }
                Decl::TypeAlias {
                    name, params, ty, ..
                } => {
                    self.current_owner = Some(TopLevelKey::TypeAlias(name.clone()));
                    let tvars: Vec<(String, ByteRange)> =
                        params.iter().map(|p| (p.name.clone(), decl.span)).collect();
                    self.push_type_var_scope(tvars);
                    self.resolve_type_expr(&ty.node, ty.span, TypeContext::Type);
                    self.type_var_scopes.pop();
                    self.current_owner = None;
                    idx += 1;
                }
                Decl::Class {
                    supers,
                    name,
                    params,
                    methods,
                    defaults,
                    ..
                } => {
                    self.current_owner = Some(TopLevelKey::Class(name.clone()));
                    let tvars: Vec<(String, ByteRange)> =
                        params.iter().map(|p| (p.name.clone(), decl.span)).collect();
                    self.push_type_var_scope(tvars);
                    for sup in supers {
                        self.resolve_constraint(&sup.node, sup.span);
                    }
                    for m in methods {
                        let mut mvars = BTreeSet::new();
                        collect_type_expr_vars(&m.node.ty.node, &mut mvars);
                        self.push_type_var_scope(mvars.into_iter().map(|v| (v, m.node.ty.span)));
                        self.resolve_type_expr(&m.node.ty.node, m.node.ty.span, TypeContext::Type);
                        self.type_var_scopes.pop();
                    }
                    self.type_var_scopes.pop();
                    for d in defaults {
                        self.resolve_single_fun_eq(&d.node);
                    }
                    self.current_owner = None;
                    idx += 1;
                }
                Decl::Effect {
                    name, params, ops, ..
                } => {
                    self.current_owner = Some(TopLevelKey::Effect(name.clone()));
                    let tvars: Vec<(String, ByteRange)> =
                        params.iter().map(|p| (p.name.clone(), decl.span)).collect();
                    self.push_type_var_scope(tvars);
                    for op in ops {
                        let mut ovars = BTreeSet::new();
                        collect_type_expr_vars(&op.node.ty.node, &mut ovars);
                        self.push_type_var_scope(ovars.into_iter().map(|v| (v, op.node.ty.span)));
                        self.resolve_type_expr(
                            &op.node.ty.node,
                            op.node.ty.span,
                            TypeContext::Type,
                        );
                        self.type_var_scopes.pop();
                    }
                    self.type_var_scopes.pop();
                    self.current_owner = None;
                    idx += 1;
                }
                Decl::Instance {
                    constraints,
                    class_name,
                    args,
                    methods,
                    ..
                } => {
                    self.current_owner = Some(TopLevelKey::Instance(idx));
                    let mut ivars = BTreeSet::new();
                    for c in constraints {
                        for a in &c.node.args {
                            collect_type_expr_vars(&a.node, &mut ivars);
                        }
                    }
                    for a in args {
                        collect_type_expr_vars(&a.node, &mut ivars);
                    }
                    self.push_type_var_scope(ivars.into_iter().map(|v| (v, decl.span)));
                    for c in constraints {
                        self.resolve_constraint(&c.node, c.span);
                    }
                    self.resolve_named_ref(Namespace::Class, class_name, decl.span);
                    for a in args {
                        self.resolve_type_expr(&a.node, a.span, TypeContext::Type);
                    }
                    self.type_var_scopes.pop();

                    for m in methods {
                        self.resolve_single_fun_eq(&m.node);
                    }
                    self.current_owner = None;
                    idx += 1;
                }
                Decl::Default { types, .. } => {
                    self.current_owner = Some(TopLevelKey::Default(idx));
                    for t in types {
                        self.resolve_type_expr(&t.node, t.span, TypeContext::Type);
                    }
                    self.current_owner = None;
                    idx += 1;
                }
                Decl::TypeSig { name, ty, .. } => {
                    self.current_owner = Some(TopLevelKey::Function(name.clone()));
                    let mut tvars = BTreeSet::new();
                    collect_type_expr_vars(&ty.node, &mut tvars);
                    self.push_type_var_scope(tvars.into_iter().map(|v| (v, ty.span)));
                    self.resolve_type_expr(&ty.node, ty.span, TypeContext::Type);
                    self.type_var_scopes.pop();
                    self.current_owner = None;
                    idx += 1;
                }
                Decl::FunEq(first_eq) => {
                    let fn_name = first_eq.name.clone();
                    let mut group = Vec::new();
                    let mut scan = idx;
                    while scan < module.decls.len() {
                        if let Decl::FunEq(eq) = &module.decls[scan].node
                            && eq.name == fn_name
                        {
                            group.push(eq);
                            scan += 1;
                        } else {
                            break;
                        }
                    }
                    self.current_owner = Some(TopLevelKey::Function(fn_name));
                    self.resolve_fun_group(&group);
                    self.current_owner = None;
                    idx = scan;
                }
            }
        }
    }

    fn resolve_single_fun_eq(&mut self, eq: &FunEq) {
        self.resolve_fun_group(&[eq]);
    }

    fn resolve_fun_group(&mut self, group: &[&FunEq]) {
        // `where` bindings are shared across all equations in the group,
        // while equation parameters are NOT visible inside `where`.
        let mut where_scope: BTreeMap<String, BinderId> = BTreeMap::new();
        let mut where_eqs: Vec<&FunEq> = Vec::new();
        let mut where_sigs: Vec<(&str, &Spanned<TypeExpr>)> = Vec::new();

        for eq in group {
            for block in &eq.where_clauses {
                for item in &block.node {
                    match &item.node {
                        WhereItem::Sig { name, ty, .. } => {
                            if !where_scope.contains_key(name) {
                                let id = self.alloc_binder(
                                    name.clone(),
                                    BinderKind::WhereBinding,
                                    Namespace::Value,
                                    item.span,
                                );
                                where_scope.insert(name.clone(), id);
                            }
                            where_sigs.push((name.as_str(), ty));
                        }
                        WhereItem::Eq(weq) => {
                            if !where_scope.contains_key(&weq.name) {
                                let id = self.alloc_binder(
                                    weq.name.clone(),
                                    BinderKind::WhereBinding,
                                    Namespace::Value,
                                    item.span,
                                );
                                where_scope.insert(weq.name.clone(), id);
                            }
                            where_eqs.push(weq);
                        }
                    }
                }
            }
        }

        let pushed_where = !where_scope.is_empty();
        if pushed_where {
            self.value_scopes.push(where_scope);
        }

        for (_, ty) in where_sigs {
            let mut tvars = BTreeSet::new();
            collect_type_expr_vars(&ty.node, &mut tvars);
            self.push_type_var_scope(tvars.into_iter().map(|v| (v, ty.span)));
            self.resolve_type_expr(&ty.node, ty.span, TypeContext::Type);
            self.type_var_scopes.pop();
        }

        for weq in where_eqs {
            self.resolve_fun_group(&[weq]);
        }

        for eq in group {
            let mut param_scope = BTreeMap::new();
            for pat in &eq.params {
                self.bind_pattern(&pat.node, pat.span, BinderKind::FunParam, &mut param_scope);
            }
            self.value_scopes.push(param_scope);
            self.resolve_eq_body(&eq.body);
            self.value_scopes.pop();
        }

        if pushed_where {
            self.value_scopes.pop();
        }
    }

    fn resolve_eq_body(&mut self, body: &EqBody) {
        match body {
            EqBody::Simple(e) => self.resolve_expr(&e.node, e.span),
            EqBody::With {
                scrutinee,
                branches,
            } => {
                self.resolve_expr(&scrutinee.node, scrutinee.span);
                for br in branches {
                    let mut scope = BTreeMap::new();
                    self.bind_pattern(
                        &br.node.pat.node,
                        br.node.pat.span,
                        BinderKind::CasePattern,
                        &mut scope,
                    );
                    self.value_scopes.push(scope);
                    self.resolve_eq_body(&br.node.body);
                    self.value_scopes.pop();
                }
            }
            EqBody::Guarded(branches) => {
                for br in branches {
                    if let GuardCond::Expr(cond) = &br.node.cond.node {
                        self.resolve_expr(&cond.node, cond.span);
                    }
                    self.resolve_expr(&br.node.body.node, br.node.body.span);
                }
            }
        }
    }

    fn resolve_expr(&mut self, expr: &Expr, span: ByteRange) {
        match expr {
            Expr::Var(name) => {
                self.resolve_value_var(name, span);
            }
            Expr::Qualified(segs) => {
                self.resolve_qualified_expr(segs, span);
            }
            Expr::Con(name) => {
                self.resolve_named_ref(Namespace::Constructor, name, span);
            }
            Expr::Tuple(elems) | Expr::List(elems) => {
                for e in elems {
                    self.resolve_expr(&e.node, e.span);
                }
            }
            Expr::Record { name, fields } => {
                self.resolve_named_ref(Namespace::Constructor, name, span);
                for (fname, fexpr) in fields {
                    self.resolve_named_ref(Namespace::Field, fname, fexpr.span);
                    self.resolve_expr(&fexpr.node, fexpr.span);
                }
            }
            Expr::AnonRecord { fields } => {
                for (_, fexpr) in fields {
                    self.resolve_expr(&fexpr.node, fexpr.span);
                }
            }
            Expr::RecordUpdate { base, ops } => {
                self.resolve_expr(&base.node, base.span);
                for op in ops {
                    self.resolve_expr(&op.value.node, op.value.span);
                }
            }
            Expr::FieldAccess { target, field } => {
                self.resolve_expr(&target.node, target.span);
                self.resolve_named_ref(Namespace::Field, field, span);
            }
            Expr::Neg(inner) | Expr::Lazy(inner) => {
                self.resolve_expr(&inner.node, inner.span);
            }
            Expr::App(f, a) => {
                self.resolve_expr(&f.node, f.span);
                self.resolve_expr(&a.node, a.span);
            }
            Expr::BinOp { lhs, rhs, .. } => {
                self.resolve_expr(&lhs.node, lhs.span);
                self.resolve_expr(&rhs.node, rhs.span);
            }
            Expr::Ternary {
                cond,
                then_br,
                else_br,
            } => {
                self.resolve_expr(&cond.node, cond.span);
                self.resolve_expr(&then_br.node, then_br.span);
                self.resolve_expr(&else_br.node, else_br.span);
            }
            Expr::Case {
                scrutinee,
                branches,
            } => {
                self.resolve_expr(&scrutinee.node, scrutinee.span);
                for br in branches {
                    let mut branch_scope = BTreeMap::new();
                    self.bind_pattern(
                        &br.node.pat.node,
                        br.node.pat.span,
                        BinderKind::CasePattern,
                        &mut branch_scope,
                    );
                    self.value_scopes.push(branch_scope);
                    self.resolve_eq_body(&br.node.body);
                    self.value_scopes.pop();
                }
            }
            Expr::Assume { cond, body } => {
                self.resolve_expr(&cond.node, cond.span);
                self.resolve_expr(&body.node, body.span);
            }
            Expr::Lambda { params, body } => {
                let mut lambda_scope = BTreeMap::new();
                for p in params {
                    self.bind_pattern(&p.node, p.span, BinderKind::LambdaParam, &mut lambda_scope);
                }
                self.value_scopes.push(lambda_scope);
                self.resolve_expr(&body.node, body.span);
                self.value_scopes.pop();
            }
            Expr::Perform { effect, op, args } => {
                self.resolve_effect_op_ref(effect.as_deref(), op, span);
                for arg in args {
                    self.resolve_expr(&arg.node, arg.span);
                }
            }
            Expr::Handle {
                body,
                return_clauses,
                op_clauses,
            } => {
                self.resolve_expr(&body.node, body.span);
                for rc in return_clauses {
                    let mut ret_scope = BTreeMap::new();
                    self.bind_pattern(
                        &rc.node.pat.node,
                        rc.node.pat.span,
                        BinderKind::HandleReturnPattern,
                        &mut ret_scope,
                    );
                    self.value_scopes.push(ret_scope);
                    self.resolve_expr(&rc.node.body.node, rc.node.body.span);
                    self.value_scopes.pop();
                }
                for oc in op_clauses {
                    self.resolve_effect_op_ref(oc.node.effect.as_deref(), &oc.node.op, oc.span);
                    let mut op_scope = BTreeMap::new();
                    for p in &oc.node.params {
                        self.bind_pattern(
                            &p.node,
                            p.span,
                            BinderKind::HandleOpPattern,
                            &mut op_scope,
                        );
                    }
                    self.value_scopes.push(op_scope);
                    self.resolve_expr(&oc.node.body.node, oc.node.body.span);
                    self.value_scopes.pop();
                }
            }
            Expr::Unit
            | Expr::Nat(_)
            | Expr::Rat(_)
            | Expr::Char(_)
            | Expr::String(_)
            | Expr::Symbol(_)
            | Expr::Resume => {}
        }
    }

    fn resolve_constraint(&mut self, constraint: &TypeConstraint, span: ByteRange) {
        self.resolve_named_ref(Namespace::Class, &constraint.class_name, span);
        for arg in &constraint.args {
            self.resolve_type_expr(&arg.node, arg.span, TypeContext::Type);
        }
    }

    fn resolve_effect_row(&mut self, row: &EffectRowExpr) {
        for eff in &row.effects {
            // ADR 0064: `E x` with a dependent parameter `x` refers to that parameter.
            if let TypeExpr::App(f, a) = &eff.node
                && let TypeExpr::Var(v) = &a.node
                && self.is_dep_param_in_scope(v)
            {
                self.resolve_type_expr(&f.node, f.span, TypeContext::EffectHead);
                self.dep_effect_arg_spans.insert((a.span.start, a.span.end));
                self.resolve_value_var(v, a.span);
                continue;
            }
            self.resolve_type_expr(&eff.node, eff.span, TypeContext::EffectHead);
        }
        if let Some(tail) = &row.tail {
            self.resolve_type_var(&tail.node, tail.span);
        }
    }

    fn is_dep_param_in_scope(&self, name: &str) -> bool {
        self.value_scopes
            .iter()
            .rev()
            .find_map(|scope| scope.get(name))
            .and_then(|id| self.binders.get(id.0))
            .is_some_and(|b| b.kind == BinderKind::RefinementVar)
    }

    fn push_type_var_scope(&mut self, names: impl IntoIterator<Item = (String, ByteRange)>) {
        let mut scope = BTreeMap::new();
        for (name, span) in names {
            if self.type_var_scopes.iter().any(|s| s.contains_key(&name))
                || scope.contains_key(&name)
            {
                continue;
            }
            let id = self.alloc_binder(name.clone(), BinderKind::TypeParam, Namespace::Type, span);
            scope.insert(name, id);
        }
        self.type_var_scopes.push(scope);
    }

    fn resolve_type_var(&mut self, name: &str, span: ByteRange) {
        for scope in self.type_var_scopes.iter().rev() {
            if let Some(&id) = scope.get(name) {
                if let Some(count) = self.binder_ref_counts.get_mut(id.0) {
                    *count += 1;
                }
                self.refs.push(ScopeRef {
                    span,
                    namespace: Namespace::Type,
                    name: name.to_owned(),
                    target: ScopeTarget::Local(id),
                    import_index: None,
                    owner_decl: self.current_owner.clone(),
                });
                return;
            }
        }
    }

    fn resolve_type_expr(&mut self, ty: &TypeExpr, span: ByteRange, ctx: TypeContext) {
        match ty {
            TypeExpr::Con(name) => {
                let ns = match ctx {
                    TypeContext::Type => Namespace::Type,
                    TypeContext::EffectHead => Namespace::Effect,
                };
                self.resolve_named_ref(ns, name, span);
            }
            TypeExpr::QualifiedCon(segs) => {
                self.resolve_qualified_type(segs, span, ctx);
            }
            TypeExpr::App(f, a) => {
                self.resolve_type_expr(&f.node, f.span, ctx);
                self.resolve_type_expr(&a.node, a.span, TypeContext::Type);
            }
            TypeExpr::Tuple(elems) => {
                for t in elems {
                    self.resolve_type_expr(&t.node, t.span, TypeContext::Type);
                }
            }
            TypeExpr::Fun {
                param, effect, ret, ..
            } => {
                self.resolve_type_expr(&param.node, param.span, TypeContext::Type);
                if let Some(row) = effect {
                    self.resolve_effect_row(row);
                }
                self.resolve_type_expr(&ret.node, ret.span, TypeContext::Type);
            }
            TypeExpr::DepFun {
                param_name,
                param,
                effect,
                ret,
                ..
            } => {
                self.resolve_type_expr(&param.node, param.span, TypeContext::Type);
                let mut scope = BTreeMap::new();
                let id = self.alloc_binder(
                    param_name.clone(),
                    BinderKind::RefinementVar,
                    Namespace::Value,
                    param.span,
                );
                scope.insert(param_name.clone(), id);
                self.value_scopes.push(scope);
                if let Some(row) = effect {
                    self.resolve_effect_row(row);
                }
                self.resolve_type_expr(&ret.node, ret.span, TypeContext::Type);
                self.value_scopes.pop();
            }
            TypeExpr::EffectAnnotated { effect, ty } => {
                self.resolve_effect_row(effect);
                self.resolve_type_expr(&ty.node, ty.span, TypeContext::Type);
            }
            // A row argument (Emet ADR 0077).
            TypeExpr::RowArg(row) => self.resolve_effect_row(row),
            TypeExpr::Record { fields, tail } => {
                for (_, fty) in fields {
                    self.resolve_type_expr(&fty.node, fty.span, TypeContext::Type);
                }
                if let Some(t) = tail {
                    self.resolve_type_var(&t.node, t.span);
                }
            }
            TypeExpr::Constrained { constraints, ty } => {
                for c in constraints {
                    self.resolve_constraint(&c.node, c.span);
                }
                self.resolve_type_expr(&ty.node, ty.span, TypeContext::Type);
            }
            TypeExpr::Refined { var, base, pred } => {
                self.resolve_type_expr(&base.node, base.span, TypeContext::Type);
                let mut scope = BTreeMap::new();
                let id = self.alloc_binder(
                    var.clone(),
                    BinderKind::RefinementVar,
                    Namespace::Value,
                    base.span,
                );
                scope.insert(var.clone(), id);
                self.value_scopes.push(scope);
                self.resolve_expr(&pred.node, pred.span);
                self.value_scopes.pop();
            }
            TypeExpr::Arith { lhs, rhs, .. } => {
                self.resolve_type_expr(&lhs.node, lhs.span, TypeContext::Type);
                self.resolve_type_expr(&rhs.node, rhs.span, TypeContext::Type);
            }
            TypeExpr::Lazy(inner) => {
                self.resolve_type_expr(&inner.node, inner.span, TypeContext::Type);
            }
            TypeExpr::Var(name) => {
                self.resolve_type_var(name, span);
            }
            // The binders of `forall` scope over its body (Emet ADR 0076).
            TypeExpr::Forall { binders, ty: inner } => {
                let mut scope = BTreeMap::new();
                for b in binders {
                    let id = self.alloc_binder(
                        b.name.clone(),
                        BinderKind::TypeParam,
                        Namespace::Type,
                        span,
                    );
                    scope.insert(b.name.clone(), id);
                }
                self.type_var_scopes.push(scope);
                self.resolve_type_expr(&inner.node, inner.span, TypeContext::Type);
                self.type_var_scopes.pop();
            }
            TypeExpr::Unit | TypeExpr::IntLit(_) | TypeExpr::Lit(_) => {}
        }
    }

    fn bind_pattern(
        &mut self,
        pat: &Pattern,
        span: ByteRange,
        kind: BinderKind,
        scope: &mut BTreeMap<String, BinderId>,
    ) {
        match pat {
            Pattern::Var(name) => {
                let id = self.alloc_binder(name.clone(), kind, Namespace::Value, span);
                scope.insert(name.clone(), id);
            }
            Pattern::Lazy(inner) => self.bind_pattern(&inner.node, inner.span, kind, scope),
            Pattern::Tuple(xs) | Pattern::List(xs) | Pattern::Or(xs) => {
                for x in xs {
                    self.bind_pattern(&x.node, x.span, kind, scope);
                }
            }
            Pattern::Cons(h, t) => {
                self.bind_pattern(&h.node, h.span, kind, scope);
                self.bind_pattern(&t.node, t.span, kind, scope);
            }
            Pattern::Con { name, args } => {
                self.resolve_named_ref(Namespace::Constructor, name, span);
                for a in args {
                    self.bind_pattern(&a.node, a.span, kind, scope);
                }
            }
            Pattern::Record { name, fields } => {
                self.resolve_named_ref(Namespace::Constructor, name, span);
                for (fname, fpat) in fields {
                    self.resolve_named_ref(Namespace::Field, fname, fpat.span);
                    self.bind_pattern(&fpat.node, fpat.span, kind, scope);
                }
            }
            Pattern::AnonRecord { fields, rest } => {
                for (_, fpat) in fields {
                    self.bind_pattern(&fpat.node, fpat.span, kind, scope);
                }
                if let Some(r) = rest {
                    let id = self.alloc_binder(r.clone(), kind, Namespace::Value, span);
                    scope.insert(r.clone(), id);
                }
            }
            Pattern::Wildcard
            | Pattern::Unit
            | Pattern::Bool(_)
            | Pattern::Nat(_)
            | Pattern::NegNat(_)
            | Pattern::Rat(_)
            | Pattern::NegRat(_)
            | Pattern::Char(_)
            | Pattern::String(_)
            | Pattern::Symbol(_) => {}
        }
    }

    fn alloc_binder(
        &mut self,
        name: String,
        kind: BinderKind,
        namespace: Namespace,
        span: ByteRange,
    ) -> BinderId {
        let id = BinderId(self.binders.len());
        self.binders.push(BinderInfo {
            id,
            name,
            kind,
            namespace,
            span,
            scope_depth: self.value_scopes.len(),
        });
        self.binder_ref_counts.push(0);
        id
    }

    fn resolve_value_var(&mut self, name: &str, span: ByteRange) {
        for scope in self.value_scopes.iter().rev() {
            if let Some(&id) = scope.get(name) {
                if let Some(count) = self.binder_ref_counts.get_mut(id.0) {
                    *count += 1;
                }
                self.refs.push(ScopeRef {
                    span,
                    namespace: Namespace::Value,
                    name: name.to_owned(),
                    target: ScopeTarget::Local(id),
                    import_index: None,
                    owner_decl: self.current_owner.clone(),
                });
                return;
            }
        }
        self.resolve_named_ref(Namespace::Value, name, span);
    }

    fn resolve_named_ref(&mut self, ns: Namespace, name: &str, span: ByteRange) {
        if let Some(indices) = self.top_by_ns.get(&(ns, name.to_owned())).cloned() {
            for idx in &indices {
                self.record_top_level_use(*idx);
            }
            self.refs.push(ScopeRef {
                span,
                namespace: ns,
                name: name.to_owned(),
                target: ScopeTarget::TopLevel(self.module_id.clone(), ns, name.to_owned()),
                import_index: None,
                owner_decl: self.current_owner.clone(),
            });
            return;
        }

        // Check explicit imports before falling back to Prelude builtins so
        // explicit `import std::List` (for `List` or `map`) is tracked accurately.
        if let Some((imp_idx, target)) = self.find_unqualified_import(ns, name) {
            self.imports[imp_idx].resolved_refs.push(span);
            self.refs.push(ScopeRef {
                span,
                namespace: ns,
                name: name.to_owned(),
                target,
                import_index: Some(imp_idx),
                owner_decl: self.current_owner.clone(),
            });
            return;
        }

        let target = if self.is_builtin(ns, name) {
            ScopeTarget::Builtin(ns, name.to_owned())
        } else {
            ScopeTarget::Unresolved(ns, name.to_owned())
        };
        self.refs.push(ScopeRef {
            span,
            namespace: ns,
            name: name.to_owned(),
            target,
            import_index: None,
            owner_decl: self.current_owner.clone(),
        });
    }

    fn resolve_effect_op_ref(&mut self, effect: Option<&str>, op: &str, span: ByteRange) {
        if let Some(eff_name) = effect {
            self.resolve_named_ref(Namespace::Effect, eff_name, span);
            if let Some(entries) = self.top_effect_ops.get(op).cloned() {
                for (e_name, idx) in entries {
                    if e_name == eff_name {
                        self.record_top_level_use(idx);
                    }
                }
            }
            if let Some((imp_idx, target)) =
                self.find_qualified_import(&[eff_name.to_owned()], Some(Namespace::EffectOp), op)
            {
                self.imports[imp_idx].qualified_refs.push(span);
                self.refs.push(ScopeRef {
                    span,
                    namespace: Namespace::EffectOp,
                    name: format!("{eff_name}.{op}"),
                    target,
                    import_index: Some(imp_idx),
                    owner_decl: self.current_owner.clone(),
                });
                return;
            }
            let target = if self.is_builtin(Namespace::EffectOp, op) {
                ScopeTarget::Builtin(Namespace::EffectOp, format!("{eff_name}.{op}"))
            } else {
                ScopeTarget::TopLevel(self.module_id.clone(), Namespace::EffectOp, op.to_owned())
            };
            self.refs.push(ScopeRef {
                span,
                namespace: Namespace::EffectOp,
                name: format!("{eff_name}.{op}"),
                target,
                import_index: None,
                owner_decl: self.current_owner.clone(),
            });
            return;
        }

        if let Some(entries) = self.top_effect_ops.get(op).cloned() {
            for (_, idx) in entries {
                self.record_top_level_use(idx);
            }
            self.refs.push(ScopeRef {
                span,
                namespace: Namespace::EffectOp,
                name: op.to_owned(),
                target: ScopeTarget::TopLevel(
                    self.module_id.clone(),
                    Namespace::EffectOp,
                    op.to_owned(),
                ),
                import_index: None,
                owner_decl: self.current_owner.clone(),
            });
            return;
        }

        if let Some((imp_idx, target)) = self.find_unqualified_import(Namespace::EffectOp, op) {
            self.imports[imp_idx].resolved_refs.push(span);
            self.refs.push(ScopeRef {
                span,
                namespace: Namespace::EffectOp,
                name: op.to_owned(),
                target,
                import_index: Some(imp_idx),
                owner_decl: self.current_owner.clone(),
            });
            return;
        }

        let target = if self.is_builtin(Namespace::EffectOp, op) {
            ScopeTarget::Builtin(Namespace::EffectOp, op.to_owned())
        } else {
            ScopeTarget::Unresolved(Namespace::EffectOp, op.to_owned())
        };
        self.refs.push(ScopeRef {
            span,
            namespace: Namespace::EffectOp,
            name: op.to_owned(),
            target,
            import_index: None,
            owner_decl: self.current_owner.clone(),
        });
    }

    fn resolve_qualified_expr(&mut self, segs: &[String], span: ByteRange) {
        if segs.len() < 2 {
            if let Some(one) = segs.first() {
                self.resolve_named_ref(Namespace::Constructor, one, span);
            }
            return;
        }
        let mod_segs = &segs[..segs.len() - 1];
        let sym = segs[segs.len() - 1].as_str();

        if let Some((imp_idx, target)) = self.find_qualified_import(mod_segs, None, sym) {
            self.imports[imp_idx].qualified_refs.push(span);
            self.refs.push(ScopeRef {
                span,
                namespace: Namespace::Value,
                name: segs.join("."),
                target,
                import_index: Some(imp_idx),
                owner_decl: self.current_owner.clone(),
            });
            return;
        }

        let target = if crate::stdlib::lookup_qualified_segs(segs).is_some() {
            ScopeTarget::Builtin(Namespace::Value, segs.join("."))
        } else {
            ScopeTarget::Unresolved(Namespace::Value, segs.join("."))
        };
        self.refs.push(ScopeRef {
            span,
            namespace: Namespace::Value,
            name: segs.join("."),
            target,
            import_index: None,
            owner_decl: self.current_owner.clone(),
        });
    }

    fn resolve_qualified_type(&mut self, segs: &[String], span: ByteRange, ctx: TypeContext) {
        let ns = match ctx {
            TypeContext::Type => Namespace::Type,
            TypeContext::EffectHead => Namespace::Effect,
        };
        if segs.len() < 2 {
            if let Some(one) = segs.first() {
                self.resolve_named_ref(ns, one, span);
            }
            return;
        }
        let mod_segs = &segs[..segs.len() - 1];
        let sym = segs[segs.len() - 1].as_str();

        if let Some((imp_idx, target)) = self.find_qualified_import(mod_segs, Some(ns), sym) {
            self.imports[imp_idx].qualified_refs.push(span);
            self.refs.push(ScopeRef {
                span,
                namespace: ns,
                name: segs.join("."),
                target,
                import_index: Some(imp_idx),
                owner_decl: self.current_owner.clone(),
            });
            return;
        }

        self.refs.push(ScopeRef {
            span,
            namespace: ns,
            name: segs.join("."),
            target: ScopeTarget::Unresolved(ns, segs.join(".")),
            import_index: None,
            owner_decl: self.current_owner.clone(),
        });
    }

    fn find_unqualified_import(&self, ns: Namespace, name: &str) -> Option<(usize, ScopeTarget)> {
        // Iterate in reverse import order (last matching import shadows earlier ones, matching TypeEnv).
        for imp in self.prepared_imports.iter().rev() {
            if imp.is_empty {
                continue;
            }
            if let Some(items) = &imp.named_items
                && !items.contains(name)
            {
                continue;
            }
            if imp.has_known_exports && imp.exports.contains_in(ns, name) {
                let target = imp
                    .target_module
                    .as_ref()
                    .map_or(ScopeTarget::Imported(imp.span), |m| {
                        ScopeTarget::TopLevel(m.clone(), ns, name.to_owned())
                    });
                return Some((imp.import_index, target));
            }
        }
        None
    }

    fn find_qualified_import(
        &self,
        mod_segs: &[String],
        expected_ns: Option<Namespace>,
        sym: &str,
    ) -> Option<(usize, ScopeTarget)> {
        let dot_prefix = mod_segs.join(".");
        let colon_prefix = mod_segs.join("::");
        let stripped_std_dot = if mod_segs.first().is_some_and(|s| s == "std") {
            Some(mod_segs[1..].join("."))
        } else {
            None
        };
        let norm_std = stripped_std_dot.as_deref().unwrap_or(&dot_prefix);
        let norm_name = normalize_module_name(norm_std);

        for imp in self.prepared_imports.iter().rev() {
            if imp.is_empty {
                continue;
            }
            let matches_alias = imp.aliases.iter().any(|a| {
                a == &dot_prefix
                    || a == &colon_prefix
                    || a == norm_name
                    || (mod_segs.len() == 1 && a == &mod_segs[0])
            });
            if !matches_alias {
                continue;
            }
            if let Some(items) = &imp.named_items
                && !items.contains(sym)
            {
                continue;
            }
            let resolved_ns = if imp.has_known_exports {
                if let Some(ns) = expected_ns {
                    if imp.exports.contains_in(ns, sym) {
                        Some(ns)
                    } else {
                        imp.exports.contains_any(sym)
                    }
                } else {
                    imp.exports.contains_any(sym)
                }
            } else {
                Some(expected_ns.unwrap_or(Namespace::Value))
            };
            let Some(ns) = resolved_ns else {
                continue;
            };
            let target = imp
                .target_module
                .as_ref()
                .map_or(ScopeTarget::Imported(imp.span), |m| {
                    ScopeTarget::TopLevel(m.clone(), ns, sym.to_owned())
                });
            return Some((imp.import_index, target));
        }
        None
    }

    fn record_top_level_use(&mut self, index: usize) {
        let Some(decl) = self.top_levels.get(index) else {
            return;
        };
        if self.current_owner.as_ref() == Some(&decl.key) {
            return;
        }
        self.top_level_external_refs[index] += 1;
        if let Some(parent_idx) = decl.parent
            && let Some(parent_decl) = self.top_levels.get(parent_idx)
            && self.current_owner.as_ref() != Some(&parent_decl.key)
        {
            self.top_level_external_refs[parent_idx] += 1;
        }
    }

    fn is_builtin(&self, ns: Namespace, name: &str) -> bool {
        match ns {
            Namespace::Value => self.builtin_values.contains(name),
            Namespace::Type => self.builtin_types.contains(name),
            Namespace::Constructor => self.builtin_ctors.contains(name),
            Namespace::Class => self.builtin_classes.contains(name),
            Namespace::Effect => self.builtin_effects.contains(name),
            Namespace::EffectOp => self.builtin_effect_ops.contains_key(name),
            Namespace::Field | Namespace::Module => false,
        }
    }

    fn finish(self) -> ScopeIndex {
        let mut sorted_refs: Vec<usize> = (0..self.refs.len()).collect();
        sorted_refs.sort_by_key(|&i| (self.refs[i].span.start, self.refs[i].span.end, i));
        let mut ref_prefix_max_end = Vec::with_capacity(sorted_refs.len());
        let mut max_end = 0usize;
        for &i in &sorted_refs {
            max_end = max_end.max(self.refs[i].span.end);
            ref_prefix_max_end.push(max_end);
        }

        let mut sorted_binders: Vec<usize> = (0..self.binders.len()).collect();
        sorted_binders.sort_by_key(|&i| (self.binders[i].span.start, self.binders[i].span.end, i));
        let mut binder_prefix_max_end = Vec::with_capacity(sorted_binders.len());
        let mut max_b_end = 0usize;
        for &i in &sorted_binders {
            max_b_end = max_b_end.max(self.binders[i].span.end);
            binder_prefix_max_end.push(max_b_end);
        }

        ScopeIndex {
            module_id: self.module_id,
            binders: self.binders,
            top_levels: self.top_levels,
            refs: self.refs,
            imports: self.imports,
            binder_ref_counts: self.binder_ref_counts,
            top_level_external_refs: self.top_level_external_refs,
            sorted_refs,
            ref_prefix_max_end,
            sorted_binders,
            binder_prefix_max_end,
            dep_effect_arg_spans: self.dep_effect_arg_spans,
        }
    }
}

fn is_visibility_visible(
    vis: &VisibilitySpec,
    owner: &ModuleId,
    caller: &ModuleId,
    declared_deps: &BTreeSet<String>,
) -> bool {
    match vis {
        VisibilitySpec::Private => owner.is_ancestor_of(caller),
        VisibilitySpec::Pub => true,
        VisibilitySpec::PubPackage => owner.package == caller.package,
        VisibilitySpec::PubSuper => owner.parent().is_some_and(|p| p.is_ancestor_of(caller)),
        VisibilitySpec::PubIn(segs) => owner
            .resolve_import(segs, declared_deps)
            .is_some_and(|target| target.is_ancestor_of(caller)),
    }
}

fn parse_import_named_items(source: &str, span: ByteRange) -> Option<BTreeSet<String>> {
    let snippet = source.get(span.start..span.end)?;
    if let Some(open) = snippet.find("::{")
        && let Some(rel_close) = snippet[open + 3..].find('}')
    {
        let inner = &snippet[open + 3..open + 3 + rel_close];
        let set: BTreeSet<String> = inner
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        return Some(set);
    }
    None
}

fn build_module_aliases(raw_segs: &[String], resolved: Option<&ModuleId>) -> Vec<String> {
    let mut aliases = Vec::new();
    let mut push_unique = |s: String| {
        if !s.is_empty() && !aliases.contains(&s) {
            aliases.push(s);
        }
    };

    if let Some(last) = raw_segs.last() {
        push_unique(last.clone());
        push_unique(capitalize_first(last));
    }
    push_unique(raw_segs.join("::"));
    push_unique(raw_segs.join("."));

    if raw_segs
        .first()
        .is_some_and(|s| s == "std" || s == "package")
        && raw_segs.len() > 1
    {
        let rest = &raw_segs[1..];
        push_unique(rest.join("::"));
        push_unique(rest.join("."));
    }

    if let Some(mod_id) = resolved {
        if let Some(last) = mod_id.segments.last() {
            push_unique(last.clone());
            push_unique(capitalize_first(last));
        }
        if !mod_id.segments.is_empty() {
            push_unique(mod_id.segments.join("::"));
            push_unique(mod_id.segments.join("."));
        }
        push_unique(mod_id.to_string());
    }

    aliases
}

fn capitalize_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

fn head_type_con_name(ty: &TypeExpr) -> Option<String> {
    match ty {
        TypeExpr::Unit => Some("Unit".to_owned()),
        TypeExpr::Con(c) => Some(c.clone()),
        TypeExpr::QualifiedCon(segs) => segs.last().cloned(),
        TypeExpr::App(f, _) => head_type_con_name(&f.node),
        TypeExpr::Lazy(inner) | TypeExpr::EffectAnnotated { ty: inner, .. } => {
            head_type_con_name(&inner.node)
        }
        TypeExpr::Refined { base, .. } => head_type_con_name(&base.node),
        _ => None,
    }
}

fn collect_type_expr_vars(ty: &TypeExpr, out: &mut BTreeSet<String>) {
    match ty {
        TypeExpr::Var(v) => {
            out.insert(v.clone());
        }
        TypeExpr::App(f, a) => {
            collect_type_expr_vars(&f.node, out);
            collect_type_expr_vars(&a.node, out);
        }
        TypeExpr::Tuple(xs) => {
            for x in xs {
                collect_type_expr_vars(&x.node, out);
            }
        }
        TypeExpr::Fun {
            param, effect, ret, ..
        }
        | TypeExpr::DepFun {
            param, effect, ret, ..
        } => {
            collect_type_expr_vars(&param.node, out);
            if let Some(row) = effect {
                for e in &row.effects {
                    collect_type_expr_vars(&e.node, out);
                }
            }
            collect_type_expr_vars(&ret.node, out);
        }
        TypeExpr::EffectAnnotated { effect, ty } => {
            for e in &effect.effects {
                collect_type_expr_vars(&e.node, out);
            }
            collect_type_expr_vars(&ty.node, out);
        }
        TypeExpr::RowArg(row) => {
            for e in &row.effects {
                collect_type_expr_vars(&e.node, out);
            }
        }
        TypeExpr::Record { fields, tail } => {
            for (_, t) in fields {
                collect_type_expr_vars(&t.node, out);
            }
            if let Some(t) = tail {
                out.insert(t.node.clone());
            }
        }
        TypeExpr::Constrained { constraints, ty } => {
            for c in constraints {
                for a in &c.node.args {
                    collect_type_expr_vars(&a.node, out);
                }
            }
            collect_type_expr_vars(&ty.node, out);
        }
        TypeExpr::Refined { base, .. } | TypeExpr::Lazy(base) => {
            collect_type_expr_vars(&base.node, out);
        }
        TypeExpr::Arith { lhs, rhs, .. } => {
            collect_type_expr_vars(&lhs.node, out);
            collect_type_expr_vars(&rhs.node, out);
        }
        TypeExpr::Forall { binders, ty } => {
            let mut inner = BTreeSet::new();
            collect_type_expr_vars(&ty.node, &mut inner);
            for b in binders {
                inner.remove(&b.name);
            }
            out.extend(inner);
        }
        TypeExpr::Unit
        | TypeExpr::Con(_)
        | TypeExpr::QualifiedCon(_)
        | TypeExpr::IntLit(_)
        | TypeExpr::Lit(_) => {}
    }
}
