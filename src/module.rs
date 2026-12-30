//! Rust-style module graph, path resolution, cycle detection, and `pub` visibility checking.
//!
//! Implements ADR 0002 rules:
//! - 1-file-1-module tree anchored at `emet.toml` (`<name>.emet` or `<name>/mod.emet`).
//! - `package::...`, `super::...`, `self::...`, `std::...`, and declared dependencies.
//! - Deterministic cycle detection on the directed module dependency graph (`E03001`).
//! - Rust-style visibility (`Private`, `pub`, `pub(package)`, `pub(super)`, `pub(in <path>)`)
//!   for declarations, constructors, and record fields (`E03002`, `E03007`, `E03008`).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use crate::diagnostic::{
    ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, RelatedSpan, SourceMap, Span,
};
use crate::embed::HostModuleSpec;
use crate::haskell_import::{HaskellDepSources, collect_haskell_dep_sources};
use crate::manifest::{DependencyLang, EmetManifest, find_manifest_root_with_provider};
use crate::scope::ExportedModuleSymbols;
use crate::syntax::{Decl, ImportTarget, Module, parse_module_shared};
use crate::vfs::{
    OsSourceProvider, SourceProvider, display_path_slashes, has_windows_drive_prefix,
    normalize_fs_path,
};

const CODE_CYCLIC_MODULE: DiagnosticCode = DiagnosticCode::from_static("E03001");
const CODE_VISIBILITY_VIOLATION: DiagnosticCode = DiagnosticCode::from_static("E03002");
const CODE_UNRESOLVED_MODULE: DiagnosticCode = DiagnosticCode::from_static("E03006");
const CODE_INVALID_VISIBILITY: DiagnosticCode = DiagnosticCode::from_static("E03007");
const CODE_PRIVATE_IN_PUBLIC: DiagnosticCode = DiagnosticCode::from_static("E03008");
const CODE_DUPLICATE_IMPORT: DiagnosticCode = DiagnosticCode::from_static("E03009");
const CODE_CONFLICTING_IMPORT: DiagnosticCode = DiagnosticCode::from_static("E03010");
const CODE_IMPORT_COLLISION: DiagnosticCode = DiagnosticCode::from_static("E03011");
const CODE_LOCAL_IMPORT_COLLISION: DiagnosticCode = DiagnosticCode::from_static("E03012");

/// Origin package of a module.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PackageOrigin {
    /// Current root package (`package::...`).
    Current,
    /// Built-in standard library (`std::...`).
    Std,
    /// Built-in mimoid Haskell standard library (`hs::...`).
    HsStd,
    /// Host-registered module (`HostModuleSpec`, ADR 0024).
    Host,
    /// Declared external dependency package (`<dep>::...`).
    Dependency(String),
}

/// Canonical identifier for a module in the resolved project graph.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModuleId {
    pub package: PackageOrigin,
    pub segments: Vec<String>,
}

impl ModuleId {
    /// Returns the root module of `package`.
    #[must_use]
    pub const fn root(package: PackageOrigin) -> Self {
        Self {
            package,
            segments: Vec::new(),
        }
    }

    /// Creates a module identifier from a package origin and path segments.
    #[must_use]
    pub const fn new(package: PackageOrigin, segments: Vec<String>) -> Self {
        Self { package, segments }
    }

    /// Returns a child submodule identifier beneath `self`.
    #[must_use]
    pub fn child(&self, segment: impl Into<String>) -> Self {
        let mut segments = self.segments.clone();
        segments.push(segment.into());
        Self {
            package: self.package.clone(),
            segments,
        }
    }

    /// Returns the parent module identifier, or `None` if `self` is a package root.
    #[must_use]
    pub fn parent(&self) -> Option<Self> {
        let (_, prefix) = self.segments.split_last()?;
        Some(Self {
            package: self.package.clone(),
            segments: prefix.to_vec(),
        })
    }

    /// Returns `true` when `self` and `other` are in the same package and `self`
    /// is an ancestor of (or identical to) `other`.
    #[must_use]
    pub fn is_ancestor_of(&self, other: &Self) -> bool {
        self.package == other.package
            && self.segments.len() <= other.segments.len()
            && other.segments.starts_with(&self.segments)
    }

    /// Resolves a `::`-delimited import path relative to `self` and `declared_deps`.
    #[must_use]
    pub fn resolve_import(
        &self,
        segments: &[String],
        declared_deps: &BTreeSet<String>,
    ) -> Option<Self> {
        self.resolve_import_with_host(segments, declared_deps, &BTreeSet::new())
    }

    /// Resolves a `::`-delimited import path relative to `self`, `declared_deps`, and `host_modules`.
    #[must_use]
    pub fn resolve_import_with_host(
        &self,
        segments: &[String],
        declared_deps: &BTreeSet<String>,
        host_modules: &BTreeSet<String>,
    ) -> Option<Self> {
        let (first, rest) = segments.split_first()?;
        match first.as_str() {
            "package" => Some(Self::new(self.package.clone(), rest.to_vec())),
            "self" => {
                let mut segs = self.segments.clone();
                segs.extend(rest.iter().cloned());
                Some(Self::new(self.package.clone(), segs))
            }
            "super" => {
                let mut segs = self.segments.clone();
                let mut idx = 0usize;
                while idx < segments.len() && segments[idx] == "super" {
                    segs.pop()?;
                    idx += 1;
                }
                segs.extend(segments[idx..].iter().cloned());
                Some(Self::new(self.package.clone(), segs))
            }
            "std" => Some(Self::new(PackageOrigin::Std, rest.to_vec())),
            "hs" => crate::haskell_import::resolve_hs_std_segments(rest)
                .map(|m| Self::new(PackageOrigin::HsStd, m.module_segments)),
            other if declared_deps.contains(other) => Some(Self::new(
                PackageOrigin::Dependency(other.to_owned()),
                rest.to_vec(),
            )),
            _ if host_modules.contains(&segments.join("::")) => {
                Some(Self::new(PackageOrigin::Host, segments.to_vec()))
            }
            _ => {
                let mut segs = self.segments.clone();
                segs.extend(segments.iter().cloned());
                Some(Self::new(self.package.clone(), segs))
            }
        }
    }
}

impl fmt::Display for ModuleId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.package == PackageOrigin::Host && !self.segments.is_empty() {
            return f.write_str(&self.segments.join("::"));
        }
        let root_name = match &self.package {
            PackageOrigin::Current => "package",
            PackageOrigin::Std => "std",
            PackageOrigin::HsStd => "hs",
            PackageOrigin::Host => "host",
            PackageOrigin::Dependency(name) => name.as_str(),
        };
        f.write_str(root_name)?;
        for seg in &self.segments {
            f.write_str("::")?;
            f.write_str(seg)?;
        }
        Ok(())
    }
}

/// Parsed `::`-delimited module path prior to resolution.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModulePath {
    pub segments: Vec<String>,
}

impl ModulePath {
    /// Parses a `::`-delimited module path, rejecting filesystem syntax and `crate`.
    pub fn parse(input: &str) -> Result<Self, String> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err("module path must not be empty".to_owned());
        }
        if trimmed.contains('/') || trimmed.contains('\\') || trimmed.ends_with(".emet") {
            return Err(format!(
                "invalid module path `{trimmed}` (use `::`-separated identifiers, not file paths)"
            ));
        }

        let mut segments = Vec::new();
        for raw_seg in trimmed.split("::") {
            let seg = raw_seg.trim();
            if seg.is_empty() {
                return Err(format!("empty segment in module path `{trimmed}`"));
            }
            if !is_valid_module_segment(seg) {
                return Err(format!(
                    "invalid module segment `{seg}` in path `{trimmed}`"
                ));
            }
            segments.push(seg.to_owned());
        }

        if segments.first().is_some_and(|s| s == "crate") {
            return Err("`crate` is not used in Emet; use `package` instead".to_owned());
        }

        Ok(Self { segments })
    }
}

impl fmt::Display for ModulePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.segments.join("::"))
    }
}

/// Rust-style visibility modifier on a declaration, constructor, or record field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Visibility {
    /// Default private visibility (visible in declaring module and descendants).
    Private,
    /// `pub`: visible everywhere, including external packages.
    Public,
    /// `pub(package)`: visible anywhere inside the declaring package.
    Package,
    /// `pub(super)`: visible in the parent module and its descendants.
    Super,
    /// `pub(in <path>)`: visible inside the specified ancestor module subtree.
    In(ModulePath),
}

impl Visibility {
    /// Parses a visibility modifier (`pub`, `pub(package)`, `pub(super)`, `pub(in <path>)`).
    pub fn parse(input: &str) -> Result<Self, String> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Ok(Self::Private);
        }
        if trimmed == "pub" {
            return Ok(Self::Public);
        }
        let Some(rest) = trimmed.strip_prefix("pub") else {
            return Err(format!("invalid visibility modifier `{trimmed}`"));
        };
        let rest = rest.trim();
        let Some(inner) = rest.strip_prefix('(').and_then(|s| s.strip_suffix(')')) else {
            return Err(format!("malformed visibility modifier `{trimmed}`"));
        };
        let scope = inner.trim();
        match scope {
            "package" => Ok(Self::Package),
            "super" => Ok(Self::Super),
            "crate" => Err("`pub(crate)` is not supported in Emet; use `pub(package)`".to_owned()),
            _ if scope.starts_with("in") => {
                let after_in = scope.strip_prefix("in").unwrap_or("");
                if !after_in.starts_with(char::is_whitespace) {
                    return Err(format!("expected whitespace after `in` in `{trimmed}`"));
                }
                let path = ModulePath::parse(after_in.trim())?;
                Ok(Self::In(path))
            }
            other => Err(format!("unknown visibility scope `pub({other})`")),
        }
    }
}

/// Visibility resolved against a concrete `ModuleId`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedVisibility {
    Public,
    Package(PackageOrigin),
    Private(ModuleId),
    Restricted(ModuleId),
}

impl ResolvedVisibility {
    /// Returns `true` if `caller` is permitted to access an item with this visibility.
    #[must_use]
    pub fn is_visible_from(&self, caller: &ModuleId) -> bool {
        match self {
            Self::Public => true,
            Self::Package(pkg) => &caller.package == pkg,
            Self::Private(owner) | Self::Restricted(owner) => owner.is_ancestor_of(caller),
        }
    }

    /// Returns `true` if `self` is at least as visible as `required` (no private-in-public leak).
    #[must_use]
    pub fn is_contained_within(&self, enclosing: &Self) -> bool {
        match (enclosing, self) {
            (_, Self::Public) => true,
            (Self::Public, _) => false,
            (Self::Package(p1), Self::Package(p2)) => p1 == p2,
            (Self::Package(_), Self::Private(_) | Self::Restricted(_)) => false,
            (Self::Private(m1) | Self::Restricted(m1), Self::Package(p2)) => &m1.package == p2,
            (
                Self::Private(m1) | Self::Restricted(m1),
                Self::Private(m2) | Self::Restricted(m2),
            ) => m2.is_ancestor_of(m1),
        }
    }

    fn describe(&self) -> String {
        match self {
            Self::Public => "`pub`".to_owned(),
            Self::Package(_) => "`pub(package)`".to_owned(),
            Self::Private(m) => format!("private to `{m}`"),
            Self::Restricted(m) => format!("restricted to `{m}`"),
        }
    }
}

/// A declared record field on a `data` constructor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldDecl {
    pub name: String,
    pub visibility: Visibility,
    pub span: Span,
    pub type_refs: Vec<TypeRef>,
}

/// A constructor on a `data` declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConstructorDecl {
    pub name: String,
    pub visibility: Visibility,
    pub span: Span,
    pub fields: Vec<FieldDecl>,
    pub payload_type_refs: Vec<TypeRef>,
}

/// A type reference used in signatures, `type` aliases, or `data` definitions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeRef {
    pub module: Option<ModulePath>,
    pub name: String,
    pub span: Span,
}

/// Kind of top-level declaration inside a module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeclKind {
    Function { type_refs: Vec<TypeRef> },
    TypeAlias { type_refs: Vec<TypeRef> },
    Data { constructors: Vec<ConstructorDecl> },
    Class,
    Effect,
}

/// Top-level declaration parsed from a module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleDecl {
    pub name: String,
    pub visibility: Visibility,
    pub span: Span,
    pub kind: DeclKind,
}

/// Items imported by an `import` statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportItems {
    Module,
    Named(Vec<(String, Span)>),
    All,
    Empty,
}

/// Parsed `import` declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportDecl {
    pub path: ModulePath,
    pub relative_path: Option<String>,
    pub resolved_module: Option<ModuleId>,
    pub items: ImportItems,
    pub span: Span,
}

/// A cross-module symbol or record constructor reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolAccess {
    pub target_module: Option<ModulePath>,
    pub symbol: String,
    pub constructor: Option<String>,
    pub fields: Vec<(String, Span)>,
    pub span: Span,
}

/// Parsed representation of one `.emet` module file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleUnit {
    pub id: ModuleId,
    pub file_path: String,
    pub imports: Vec<ImportDecl>,
    pub decls: Vec<ModuleDecl>,
    pub accesses: Vec<SymbolAccess>,
    pub(crate) ast: Option<Arc<Module>>,
}

/// Directed module dependency graph with deterministic sorted edges.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ModuleGraph {
    nodes: BTreeSet<ModuleId>,
    edges: BTreeMap<ModuleId, BTreeMap<ModuleId, Vec<Span>>>,
}

impl ModuleGraph {
    /// Creates an empty module dependency graph.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a module node in the graph.
    pub fn add_module(&mut self, id: ModuleId) {
        self.nodes.insert(id.clone());
        self.edges.entry(id).or_default();
    }

    /// Adds a directed dependency edge `from -> to` attributed to `span`.
    pub fn add_edge(&mut self, from: ModuleId, to: ModuleId, span: Span) {
        self.nodes.insert(from.clone());
        self.nodes.insert(to.clone());
        self.edges
            .entry(from)
            .or_default()
            .entry(to)
            .or_default()
            .push(span);
    }

    /// Returns `true` if `id` is present in the graph.
    #[must_use]
    pub fn contains_module(&self, id: &ModuleId) -> bool {
        self.nodes.contains(id)
    }

    /// Returns all registered module identifiers in sorted order.
    #[must_use]
    pub fn modules(&self) -> &BTreeSet<ModuleId> {
        &self.nodes
    }

    /// Returns direct dependencies of `id` in sorted order.
    #[must_use]
    pub fn dependencies_of(&self, id: &ModuleId) -> Vec<&ModuleId> {
        self.edges
            .get(id)
            .map(|targets| targets.keys().collect())
            .unwrap_or_default()
    }

    /// Detects all directed cycles deterministically and records `E03001` diagnostics.
    pub fn check_cycles(&self, bag: &mut DiagnosticBag) {
        let cycles = self.find_cycles();
        for cycle in cycles {
            if cycle.is_empty() {
                continue;
            }
            let mut chain: Vec<String> = cycle.iter().map(|(m, _)| m.to_string()).collect();
            chain.push(cycle[0].0.to_string());
            let primary_span = cycle[0].1.clone();
            let mut diag = Diagnostic::error(
                CODE_CYCLIC_MODULE,
                primary_span,
                format!("cyclic module dependency detected: {}", chain.join(" -> ")),
            )
            .with_help(
                "break the import cycle by extracting shared definitions into a separate module",
            );

            for (idx, (from_mod, span)) in cycle.iter().enumerate().skip(1) {
                let to_mod = &cycle[(idx + 1) % cycle.len()].0;
                diag = diag.with_related(RelatedSpan::new(
                    span.clone(),
                    format!("`{from_mod}` imports `{to_mod}` here"),
                ));
            }
            bag.push(diag);
        }
    }

    /// Computes a deterministic topological order (dependencies first) if the graph is acyclic.
    #[must_use]
    pub fn topological_order(&self) -> Option<Vec<ModuleId>> {
        let mut indegree: BTreeMap<ModuleId, usize> =
            self.nodes.iter().map(|n| (n.clone(), 0)).collect();
        let mut reverse_adj: BTreeMap<ModuleId, BTreeSet<ModuleId>> = BTreeMap::new();

        for (from, targets) in &self.edges {
            for to in targets.keys() {
                if from == to {
                    return None;
                }
                *indegree.entry(from.clone()).or_insert(0) += 1;
                reverse_adj
                    .entry(to.clone())
                    .or_default()
                    .insert(from.clone());
            }
        }

        let mut ready: BTreeSet<ModuleId> = indegree
            .iter()
            .filter_map(|(node, &deg)| if deg == 0 { Some(node.clone()) } else { None })
            .collect();
        let mut order = Vec::with_capacity(self.nodes.len());

        while let Some(next) = ready.pop_first() {
            order.push(next.clone());
            if let Some(dependents) = reverse_adj.get(&next) {
                for dep in dependents {
                    if let Some(deg) = indegree.get_mut(dep) {
                        *deg -= 1;
                        if *deg == 0 {
                            ready.insert(dep.clone());
                        }
                    }
                }
            }
        }

        if order.len() == self.nodes.len() {
            Some(order)
        } else {
            None
        }
    }

    fn find_cycles(&self) -> Vec<Vec<(ModuleId, Span)>> {
        let mut seen_signatures: BTreeSet<Vec<ModuleId>> = BTreeSet::new();
        let mut detected: Vec<Vec<(ModuleId, Span)>> = Vec::new();

        for start in &self.nodes {
            if let Some(spans) = self.edges.get(start).and_then(|m| m.get(start))
                && let Some(span) = spans.first()
            {
                let sig = vec![start.clone()];
                if seen_signatures.insert(sig) {
                    detected.push(vec![(start.clone(), span.clone())]);
                }
            }

            let mut stack: Vec<(ModuleId, Span)> = Vec::new();
            let mut on_stack: BTreeSet<ModuleId> = BTreeSet::new();
            let mut blocked: BTreeSet<ModuleId> = BTreeSet::new();
            self.dfs_cycles(
                start,
                start,
                &mut stack,
                &mut on_stack,
                &mut blocked,
                &mut seen_signatures,
                &mut detected,
            );
        }

        detected
    }

    #[allow(clippy::too_many_arguments)]
    fn dfs_cycles(
        &self,
        origin: &ModuleId,
        current: &ModuleId,
        stack: &mut Vec<(ModuleId, Span)>,
        on_stack: &mut BTreeSet<ModuleId>,
        visited_from_origin: &mut BTreeSet<ModuleId>,
        seen_signatures: &mut BTreeSet<Vec<ModuleId>>,
        detected: &mut Vec<Vec<(ModuleId, Span)>>,
    ) {
        let Some(neighbors) = self.edges.get(current) else {
            return;
        };

        for (next, spans) in neighbors {
            let Some(edge_span) = spans.first() else {
                continue;
            };
            if next < origin || next == current {
                continue;
            }
            if next == origin && !stack.is_empty() {
                let mut cycle = Vec::with_capacity(stack.len() + 1);
                cycle.extend(stack.iter().cloned());
                cycle.push((current.clone(), edge_span.clone()));
                let canonical = canonicalize_cycle(cycle);
                let sig: Vec<ModuleId> = canonical.iter().map(|(m, _)| m.clone()).collect();
                if seen_signatures.insert(sig) {
                    detected.push(canonical);
                }
            } else if !on_stack.contains(next) && visited_from_origin.insert(next.clone()) {
                on_stack.insert(current.clone());
                stack.push((current.clone(), edge_span.clone()));
                self.dfs_cycles(
                    origin,
                    next,
                    stack,
                    on_stack,
                    visited_from_origin,
                    seen_signatures,
                    detected,
                );
                stack.pop();
                on_stack.remove(current);
            }
        }
    }
}

fn canonicalize_cycle(mut cycle: Vec<(ModuleId, Span)>) -> Vec<(ModuleId, Span)> {
    if let Some((min_idx, _)) = cycle.iter().enumerate().min_by_key(|(_, (m, _))| m) {
        cycle.rotate_left(min_idx);
    }
    cycle
}

/// Complete output of resolving a project directory anchored at `emet.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectResolution {
    pub manifest_root: Option<PathBuf>,
    pub manifest: EmetManifest,
    pub entry_module: ModuleId,
    pub graph: ModuleGraph,
    pub topological_order: Option<Vec<ModuleId>>,
    pub diagnostics: DiagnosticBag,
    pub sources: SourceMap,
    pub module_files: BTreeMap<ModuleId, String>,
    pub module_paths: BTreeMap<ModuleId, PathBuf>,
    pub module_imports: BTreeMap<ModuleId, Vec<ImportDecl>>,
    pub haskell_deps: BTreeMap<String, HaskellDepSources>,
    pub hs_std_modules: BTreeSet<String>,
    pub(crate) roots: RootLoad,
}

/// What loading a project from a list of root files leaves behind (Emet ADR 0145).
/// Empty when the project was loaded from its entry.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct RootLoad {
    /// The module of each root file, by its normalized path.
    pub(crate) ids: BTreeMap<PathBuf, ModuleId>,
    /// The modules that parsed without errors.
    pub(crate) asts: BTreeMap<ModuleId, Module>,
    pub(crate) parsed_modules: usize,
    pub(crate) parse_us: u64,
}

impl ProjectResolution {
    /// Resolves `imp` (module path or relative file path) in `caller_mod` using pre-resolved
    /// module IDs when available and falling back to `ModuleId` path resolution.
    #[must_use]
    pub fn resolve_import_target(
        &self,
        caller_mod: &ModuleId,
        imp: &ImportDecl,
        host_names: &BTreeSet<String>,
    ) -> Option<ModuleId> {
        if let Some(resolved) = &imp.resolved_module {
            return Some(resolved.clone());
        }
        if imp.relative_path.is_some() {
            return None;
        }
        let declared_deps: BTreeSet<String> = self.manifest.dependencies.keys().cloned().collect();
        caller_mod.resolve_import_with_host(&imp.path.segments, &declared_deps, host_names)
    }
}

impl Default for ProjectResolution {
    fn default() -> Self {
        Self {
            manifest_root: None,
            manifest: EmetManifest {
                package: crate::manifest::PackageConfig {
                    name: String::new(),
                    version: "0.0.0".to_owned(),
                    edition: None,
                    entry: None,
                },
                targets: Default::default(),
                dependencies: BTreeMap::new(),
                test: Default::default(),
            },
            entry_module: ModuleId::root(PackageOrigin::Current),
            graph: ModuleGraph::new(),
            topological_order: None,
            diagnostics: DiagnosticBag::new(),
            sources: SourceMap::new(),
            module_files: BTreeMap::new(),
            module_paths: BTreeMap::new(),
            module_imports: BTreeMap::new(),
            haskell_deps: BTreeMap::new(),
            hs_std_modules: BTreeSet::new(),
            roots: RootLoad::default(),
        }
    }
}

/// Resolves an Emet package starting from any directory inside the project.
///
/// Walks upward to locate the nearest `emet.toml`, loads declared path
/// dependencies, resolves all modules and `std` references, detects import
/// cycles (`E03001`), and verifies `pub` visibility rules (`E03002`).
#[must_use]
pub fn resolve_project_from_dir(start_dir: &Path) -> ProjectResolution {
    resolve_project_with_provider(start_dir, &OsSourceProvider::new())
}

/// Resolves an Emet package starting from any directory via a [`SourceProvider`].
#[must_use]
pub fn resolve_project_with_provider(
    start_dir: &Path,
    provider: &dyn SourceProvider,
) -> ProjectResolution {
    resolve_project_with_provider_and_overlay(start_dir, &BTreeMap::new(), provider)
}

/// Resolves an Emet package merging unsaved/dirty `overlay` file contents over disk files.
#[must_use]
pub fn resolve_project_from_dir_with_overlay(
    start_dir: &Path,
    overlay: &BTreeMap<PathBuf, String>,
) -> ProjectResolution {
    resolve_project_with_provider_and_overlay(start_dir, overlay, &OsSourceProvider::new())
}

/// Resolves an Emet package merging `overlay` file contents via a [`SourceProvider`].
#[must_use]
pub fn resolve_project_with_provider_and_overlay(
    start_dir: &Path,
    overlay: &BTreeMap<PathBuf, String>,
    provider: &dyn SourceProvider,
) -> ProjectResolution {
    resolve_project_with_provider_overlay_and_host(start_dir, overlay, provider, &BTreeSet::new())
}

/// Resolves an Emet package with `overlay`, [`SourceProvider`], and host-registered modules.
#[must_use]
pub fn resolve_project_with_provider_overlay_and_host(
    start_dir: &Path,
    overlay: &BTreeMap<PathBuf, String>,
    provider: &dyn SourceProvider,
    host_modules: &BTreeSet<String>,
) -> ProjectResolution {
    resolve_project_with_provider_overlay_host_and_opts(
        start_dir,
        overlay,
        provider,
        host_modules,
        &[],
        false,
        true,
        &[],
    )
}

/// Resolves an Emet package with full [`HostModuleSpec`] metadata, `closure_only`,
/// and explicit control over parallel module parsing (ADR 0035, ADR 0098).
///
/// When `roots` is not empty, only the modules reachable from those files through
/// `import` are loaded, and the entry is loaded only as one of them (Emet ADR 0145).
#[must_use]
pub(crate) fn resolve_project_with_options_and_parallel(
    start_dir: &Path,
    overlay: &BTreeMap<PathBuf, String>,
    provider: &dyn SourceProvider,
    host_specs: &[HostModuleSpec],
    closure_only: bool,
    parallel_parse: bool,
    roots: &[PathBuf],
) -> ProjectResolution {
    let host_names: BTreeSet<String> = host_specs.iter().map(|h| h.module_name.clone()).collect();
    resolve_project_with_provider_overlay_host_and_opts(
        start_dir,
        overlay,
        provider,
        &host_names,
        host_specs,
        closure_only,
        parallel_parse,
        roots,
    )
}

#[allow(clippy::too_many_arguments)]
fn resolve_project_with_provider_overlay_host_and_opts(
    start_dir: &Path,
    overlay: &BTreeMap<PathBuf, String>,
    provider: &dyn SourceProvider,
    host_modules: &BTreeSet<String>,
    host_specs: &[HostModuleSpec],
    closure_only: bool,
    parallel_parse: bool,
    roots: &[PathBuf],
) -> ProjectResolution {
    let mut res = ProjectResolution::default();

    let manifest_root = match find_manifest_root_with_provider(start_dir, provider) {
        Ok(root) => root,
        Err(bag) => {
            res.diagnostics.extend_bag(bag);
            return res;
        }
    };
    res.manifest_root = Some(manifest_root.clone());

    let manifest = match EmetManifest::load_with_provider(&manifest_root, provider) {
        Ok(m) => m,
        Err(bag) => {
            res.diagnostics.extend_bag(bag);
            return res;
        }
    };
    res.manifest = manifest.clone();

    let mut loader = ProjectLoader::new(
        manifest_root,
        manifest,
        overlay,
        provider,
        host_modules,
        host_specs,
        closure_only,
        parallel_parse,
        roots,
    );
    loader.resolve(&mut res);
    res
}

struct PackageData {
    root_dir: PathBuf,
    manifest: EmetManifest,
    entry_file: Option<PathBuf>,
    src_dir: PathBuf,
    /// Relative prefix prepended to diagnostic `Span.file` (empty for root package).
    diag_prefix: String,
    modules: BTreeMap<ModuleId, ModuleUnit>,
    resolved_decls: BTreeMap<(ModuleId, String), ResolvedDecl>,
    resolved_ctors: BTreeMap<(ModuleId, String), ResolvedCtor>,
}

#[derive(Debug, Clone)]
struct ResolvedDecl {
    decl: ModuleDecl,
    vis: ResolvedVisibility,
}

#[derive(Debug, Clone)]
struct ResolvedCtor {
    owner_type: String,
    ctor: ConstructorDecl,
    vis: ResolvedVisibility,
    fields: BTreeMap<String, (FieldDecl, ResolvedVisibility)>,
}

struct ProjectLoader<'a> {
    provider: &'a dyn SourceProvider,
    host_modules: &'a BTreeSet<String>,
    host_specs: BTreeMap<String, &'a HostModuleSpec>,
    closure_only: bool,
    parallel_parse: bool,
    packages: BTreeMap<PackageOrigin, PackageData>,
    overlay: BTreeMap<PathBuf, String>,
    bag: DiagnosticBag,
    sources: SourceMap,
    graph: ModuleGraph,
    checked_ambiguous: BTreeSet<(PackageOrigin, Vec<String>)>,
    module_files: BTreeMap<ModuleId, String>,
    module_paths: BTreeMap<ModuleId, PathBuf>,
    module_imports: BTreeMap<ModuleId, Vec<ImportDecl>>,
    haskell_deps: BTreeMap<String, HaskellDepSources>,
    hs_std_modules: BTreeSet<String>,
    roots: &'a [PathBuf],
    root_load: RootLoad,
    /// The modules whose imports are resolved.
    resolved_modules: BTreeSet<ModuleId>,
    /// Errors of path dependencies, reported only when a root reaches the dependency.
    dependency_errors: BTreeMap<String, DiagnosticBag>,
}

impl<'a> ProjectLoader<'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        root_dir: PathBuf,
        root_manifest: EmetManifest,
        raw_overlay: &BTreeMap<PathBuf, String>,
        provider: &'a dyn SourceProvider,
        host_modules: &'a BTreeSet<String>,
        host_specs_slice: &'a [HostModuleSpec],
        closure_only: bool,
        parallel_parse: bool,
        roots: &'a [PathBuf],
    ) -> Self {
        let mut packages = BTreeMap::new();
        let mut bag = DiagnosticBag::new();
        let mut entry_file =
            match root_manifest.resolve_entry_file_with_provider(&root_dir, provider) {
                Ok(p) => Some(p),
                Err(err_bag) => {
                    bag.extend_bag(err_bag);
                    None
                }
            };
        let mut src_dir = entry_file
            .as_deref()
            .and_then(Path::parent)
            .unwrap_or(&root_dir)
            .to_path_buf();
        // A package without an entry file can still run its tests (Emet ADR 0145).
        if !roots.is_empty() && entry_file.as_deref().is_some_and(|p| !provider.is_file(p)) {
            entry_file = None;
            src_dir = provider.join(&root_dir, Path::new("src"));
        }

        packages.insert(
            PackageOrigin::Current,
            PackageData {
                root_dir,
                manifest: root_manifest,
                entry_file,
                src_dir,
                diag_prefix: String::new(),
                modules: BTreeMap::new(),
                resolved_decls: BTreeMap::new(),
                resolved_ctors: BTreeMap::new(),
            },
        );

        let mut overlay = BTreeMap::new();
        for (p, text) in raw_overlay {
            overlay.insert(
                normalize_overlay_path_with_provider(p, provider),
                text.clone(),
            );
        }

        let host_specs = host_specs_slice
            .iter()
            .map(|h| (h.module_name.clone(), h))
            .collect();

        Self {
            provider,
            host_modules,
            host_specs,
            closure_only,
            parallel_parse,
            packages,
            overlay,
            bag,
            sources: SourceMap::new(),
            graph: ModuleGraph::new(),
            checked_ambiguous: BTreeSet::new(),
            module_files: BTreeMap::new(),
            module_paths: BTreeMap::new(),
            module_imports: BTreeMap::new(),
            haskell_deps: BTreeMap::new(),
            hs_std_modules: BTreeSet::new(),
            roots,
            root_load: RootLoad::default(),
            resolved_modules: BTreeSet::new(),
            dependency_errors: BTreeMap::new(),
        }
    }

    fn resolve(&mut self, out: &mut ProjectResolution) {
        self.load_path_dependencies();
        if self.roots.is_empty() {
            self.discover_and_parse_packages();
            self.resolve_all_imports();
        } else {
            self.load_roots();
            self.resolve_all_imports();
            while self.load_haskell_callbacks() {
                self.resolve_all_imports();
            }
            self.keep_reachable_dependencies();
        }
        self.graph.check_cycles(&mut self.bag);
        out.topological_order = if self.bag.has_errors(false) {
            None
        } else {
            self.graph.topological_order()
        };
        self.check_duplicate_and_conflicting_imports();
        self.resolve_visibilities();
        self.check_explicit_import_and_local_collisions();
        self.check_cross_module_accesses();
        self.check_private_in_public();

        out.graph = std::mem::take(&mut self.graph);
        out.diagnostics.extend_bag(std::mem::take(&mut self.bag));
        out.sources = std::mem::take(&mut self.sources);
        out.module_files = std::mem::take(&mut self.module_files);
        out.module_paths = std::mem::take(&mut self.module_paths);
        out.module_imports = std::mem::take(&mut self.module_imports);
        out.haskell_deps = std::mem::take(&mut self.haskell_deps);
        out.hs_std_modules = std::mem::take(&mut self.hs_std_modules);
        out.roots = std::mem::take(&mut self.root_load);
    }

    /// Loads the root files as the modules that the rest of the project knows them by.
    fn load_roots(&mut self) {
        let origin = PackageOrigin::Current;
        let Some(pkg) = self.packages.get(&origin) else {
            return;
        };
        let canon_root = normalize_overlay_path_with_provider(&pkg.root_dir, self.provider);
        for root in self.roots {
            let path = normalize_overlay_path_with_provider(root, self.provider);
            let rel = path
                .strip_prefix(&canon_root)
                .unwrap_or(&path)
                .to_path_buf();
            let Some(id) = self.module_id_of_path(&origin, &path, &path, &rel) else {
                continue;
            };
            if self
                .root_load
                .ids
                .insert(path.clone(), id.clone())
                .is_some()
            {
                continue;
            }
            let label = display_relative_path(&canon_root, &path, "");
            let span = Span::new(label, 1, 1, ByteRange::new(0, 0));
            let is_path_module = id.segments.first().is_some_and(|s| s == "__rel");
            if !is_path_module
                && let Err(ambiguous) = self.find_module_file_on_disk(&origin, &id, &span)
            {
                self.bag.push(*ambiguous);
            }
            let already_loaded = self
                .packages
                .get(&origin)
                .is_some_and(|p| p.modules.contains_key(&id));
            if !already_loaded {
                self.load_module_file(&origin, id, &path);
            }
        }
    }

    /// Loads the modules that the Haskell sources of a reached dependency import from
    /// this package. Returns whether a module was added.
    fn load_haskell_callbacks(&mut self) -> bool {
        let origin = PackageOrigin::Current;
        let Some(pkg) = self.packages.get(&origin) else {
            return false;
        };
        let wanted: BTreeSet<String> = self
            .haskell_deps
            .iter()
            .filter(|(name, _)| self.is_dependency_reached(name))
            .flat_map(|(_, dep)| crate::haskell_import::external_imports_of(dep))
            .collect();
        if wanted.is_empty() {
            return false;
        }
        let src_dir = normalize_overlay_path_with_provider(&pkg.src_dir, self.provider);
        let package_name = pkg.manifest.package.name.clone();
        let mut candidates: Vec<(ModuleId, PathBuf)> = Vec::new();
        let mut files = Vec::new();
        if let Some(entry) = &pkg.entry_file {
            candidates.push((ModuleId::root(origin.clone()), entry.clone()));
            if src_dir != normalize_overlay_path_with_provider(&pkg.root_dir, self.provider) {
                collect_emet_files_with_provider(&src_dir, self.provider, &mut files);
            }
        }
        for file in files {
            let path = normalize_overlay_path_with_provider(&file, self.provider);
            if let Some(id) = self.module_id_of_path(&origin, &path, &path, &path)
                && !candidates.iter().any(|(known, _)| *known == id)
            {
                candidates.push((id, path));
            }
        }
        let mut added = false;
        for (id, path) in candidates {
            let loaded = self
                .packages
                .get(&origin)
                .is_some_and(|p| p.modules.contains_key(&id));
            let is_entry = id.segments.is_empty();
            if !loaded
                && crate::haskell_import::haskell_module_names(&id, is_entry, &package_name)
                    .iter()
                    .any(|name| wanted.contains(name))
            {
                self.load_module_file(&origin, id, &path);
                added = true;
            }
        }
        added
    }

    fn is_dependency_reached(&self, name: &str) -> bool {
        self.graph
            .nodes
            .iter()
            .any(|id| matches!(&id.package, PackageOrigin::Dependency(dep) if dep == name))
    }

    /// Drops the dependencies that no root reaches, together with their errors.
    fn keep_reachable_dependencies(&mut self) {
        for (name, errors) in std::mem::take(&mut self.dependency_errors) {
            if self.is_dependency_reached(&name) {
                self.bag.extend_bag(errors);
            }
        }
        let unreached: Vec<String> = self
            .haskell_deps
            .keys()
            .filter(|name| !self.is_dependency_reached(name))
            .cloned()
            .collect();
        for name in unreached {
            self.haskell_deps.remove(&name);
        }
    }

    /// The module that the file at `resolved` is in `package`: the entry, a module under
    /// the source directory, or a module named by its path from the package root.
    fn module_id_of_path(
        &self,
        package: &PackageOrigin,
        resolved: &Path,
        norm_resolved: &Path,
        rel_from_root: &Path,
    ) -> Option<ModuleId> {
        let pkg = self.packages.get(package)?;
        let canon_entry = pkg
            .entry_file
            .as_ref()
            .map(|p| normalize_overlay_path_with_provider(p, self.provider));
        if canon_entry.as_deref() == Some(norm_resolved) {
            return Some(ModuleId::root(package.clone()));
        }
        let canon_src = normalize_overlay_path_with_provider(&pkg.src_dir, self.provider);
        module_id_from_file(package, &canon_src, norm_resolved)
            .or_else(|| module_id_from_file(package, &pkg.src_dir, resolved))
            .or_else(|| {
                let rel_display = rel_from_root
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                Some(ModuleId::new(
                    package.clone(),
                    vec!["__rel".to_owned(), rel_display],
                ))
            })
    }

    fn report_dependency_errors(&mut self, name: &str, errors: DiagnosticBag) {
        if self.roots.is_empty() {
            self.bag.extend_bag(errors);
        } else {
            self.dependency_errors
                .entry(name.to_owned())
                .or_default()
                .extend_bag(errors);
        }
    }

    fn load_path_dependencies(&mut self) {
        let Some(root_pkg) = self.packages.get(&PackageOrigin::Current) else {
            return;
        };
        let root_dir = root_pkg.root_dir.clone();
        let deps: Vec<(String, Option<String>, Option<DependencyLang>)> = root_pkg
            .manifest
            .dependencies
            .iter()
            .map(|(k, v)| (k.clone(), v.path.clone(), v.lang))
            .collect();

        for (dep_name, path_opt, lang) in deps {
            let Some(rel_path) = path_opt else {
                continue;
            };
            if lang == Some(DependencyLang::Haskell) {
                match collect_haskell_dep_sources(
                    &root_dir,
                    &dep_name,
                    &rel_path,
                    self.provider,
                    &self.overlay,
                ) {
                    Ok(hs_sources) => {
                        self.haskell_deps.insert(dep_name, hs_sources);
                    }
                    Err(err_bag) => {
                        self.report_dependency_errors(&dep_name, err_bag);
                    }
                }
                continue;
            }
            let dep_dir_raw = self.provider.join(&root_dir, Path::new(&rel_path));
            let dep_dir = self
                .provider
                .canonicalize(&dep_dir_raw)
                .unwrap_or(dep_dir_raw);
            let dep_manifest = match EmetManifest::load_with_provider(&dep_dir, self.provider) {
                Ok(m) => m,
                Err(err_bag) => {
                    self.report_dependency_errors(&dep_name, err_bag);
                    continue;
                }
            };
            let entry_file =
                match dep_manifest.resolve_entry_file_with_provider(&dep_dir, self.provider) {
                    Ok(p) => p,
                    Err(err_bag) => {
                        self.report_dependency_errors(&dep_name, err_bag);
                        continue;
                    }
                };
            let src_dir = entry_file.parent().unwrap_or(&dep_dir).to_path_buf();
            let origin = PackageOrigin::Dependency(dep_name.clone());
            self.packages.insert(
                origin.clone(),
                PackageData {
                    root_dir: dep_dir,
                    manifest: dep_manifest,
                    entry_file: Some(entry_file),
                    src_dir,
                    diag_prefix: format!("{dep_name}:"),
                    modules: BTreeMap::new(),
                    resolved_decls: BTreeMap::new(),
                    resolved_ctors: BTreeMap::new(),
                },
            );
        }
    }

    fn discover_and_parse_packages(&mut self) {
        if self.closure_only {
            self.discover_package_modules(&PackageOrigin::Current);
            return;
        }
        let origins: Vec<PackageOrigin> = self.packages.keys().cloned().collect();
        for origin in origins {
            self.discover_package_modules(&origin);
        }
    }

    fn discover_package_modules(&mut self, origin: &PackageOrigin) {
        let Some(pkg) = self.packages.get(origin) else {
            return;
        };
        let root_dir = pkg.root_dir.clone();
        let Some(entry_file) = pkg.entry_file.clone() else {
            return;
        };
        let src_dir = pkg.src_dir.clone();
        let diag_prefix = pkg.diag_prefix.clone();

        if !self.path_available(&entry_file) {
            let rel = display_relative_path(&root_dir, &entry_file, &diag_prefix);
            self.bag.push(Diagnostic::error(
                CODE_UNRESOLVED_MODULE,
                Span::new(rel.clone(), 1, 1, ByteRange::new(0, 0)),
                format!("package entry file `{rel}` does not exist"),
            ));
            return;
        }

        let root_id = ModuleId::root(origin.clone());
        self.load_module_file(origin, root_id, &entry_file);

        if self.closure_only {
            return;
        }

        // Scan submodules inside `src_dir` when `src_dir` is a dedicated source directory
        // (e.g. `src/`) rather than the package root itself.
        if src_dir != root_dir {
            let mut found_files = Vec::new();
            collect_emet_files_with_provider(&src_dir, self.provider, &mut found_files);
            let canon_src = normalize_overlay_path_with_provider(&src_dir, self.provider);
            let canon_entry = normalize_overlay_path_with_provider(&entry_file, self.provider);
            for overlay_path in self.overlay.keys() {
                if overlay_path.starts_with(&canon_src)
                    && overlay_path.extension().and_then(|s| s.to_str()) == Some("emet")
                    && overlay_path != &canon_entry
                    && !found_files.iter().any(|f| {
                        normalize_overlay_path_with_provider(f, self.provider) == *overlay_path
                    })
                {
                    found_files.push(overlay_path.clone());
                }
            }
            found_files.sort();
            let mut seen_mod_ids: BTreeSet<ModuleId> = self
                .packages
                .get(origin)
                .map(|pkg_ref| pkg_ref.modules.keys().cloned().collect())
                .unwrap_or_default();
            let rel_base = self
                .packages
                .get(origin)
                .map(|pkg_ref| {
                    if canon_src.starts_with(&pkg_ref.root_dir)
                        || src_dir.starts_with(&pkg_ref.root_dir)
                    {
                        pkg_ref.root_dir.clone()
                    } else {
                        normalize_overlay_path_with_provider(&pkg_ref.root_dir, self.provider)
                    }
                })
                .unwrap_or_else(|| root_dir.clone());

            enum PendingAction {
                Ambiguous {
                    rel: String,
                    mod_id: ModuleId,
                },
                ReadErr {
                    rel: String,
                    mod_id: ModuleId,
                    err: String,
                },
                Parsed(usize),
            }
            struct ParseInput {
                mod_id: ModuleId,
                norm_path: PathBuf,
                rel_path: String,
                source: String,
            }

            let mut actions: Vec<PendingAction> = Vec::new();
            let mut to_parse: Vec<ParseInput> = Vec::new();
            for file in found_files {
                if normalize_overlay_path_with_provider(&file, self.provider) == canon_entry {
                    continue;
                }
                let base_src = if file.starts_with(&canon_src) {
                    &canon_src
                } else {
                    &src_dir
                };
                if let Some(mod_id) = module_id_from_file(origin, base_src, &file) {
                    if seen_mod_ids.contains(&mod_id) {
                        let rel = display_relative_path(&root_dir, &file, &diag_prefix);
                        actions.push(PendingAction::Ambiguous { rel, mod_id });
                        continue;
                    }
                    let norm_path = normalize_overlay_path_with_provider(&file, self.provider);
                    let file_rel_base = if file.starts_with(&root_dir) {
                        &root_dir
                    } else {
                        &rel_base
                    };
                    let rel_path = display_relative_path(file_rel_base, &file, &diag_prefix);
                    let source = if let Some(dirty) = self.overlay.get(&norm_path) {
                        dirty.clone()
                    } else {
                        match self.provider.read_file(&file) {
                            Ok(text) => text,
                            Err(err) => {
                                actions.push(PendingAction::ReadErr {
                                    rel: rel_path,
                                    mod_id,
                                    err,
                                });
                                continue;
                            }
                        }
                    };
                    seen_mod_ids.insert(mod_id.clone());
                    let idx = to_parse.len();
                    to_parse.push(ParseInput {
                        mod_id,
                        norm_path,
                        rel_path,
                        source,
                    });
                    actions.push(PendingAction::Parsed(idx));
                }
            }

            let parsed_results = crate::syntax::map_in_order_maybe_parallel(
                &to_parse,
                self.parallel_parse,
                |item| {
                    let mut parse_bag = DiagnosticBag::new();
                    let (unit, _) = parse_module_unit(
                        item.mod_id.clone(),
                        &item.rel_path,
                        &item.source,
                        &mut parse_bag,
                    );
                    (unit, parse_bag)
                },
            );
            let mut parsed_slots: Vec<Option<(ModuleUnit, DiagnosticBag)>> =
                parsed_results.into_iter().map(Some).collect();

            for action in actions {
                match action {
                    PendingAction::Ambiguous { rel, mod_id } => {
                        self.bag.push(Diagnostic::error(
                            CODE_UNRESOLVED_MODULE,
                            Span::new(rel, 1, 1, ByteRange::new(0, 0)),
                            format!(
                                "ambiguous module file for `{mod_id}`: both `<name>.emet` and `<name>/mod.emet` exist"
                            ),
                        ));
                    }
                    PendingAction::ReadErr { rel, mod_id, err } => {
                        self.bag.push(Diagnostic::error(
                            CODE_UNRESOLVED_MODULE,
                            Span::new(rel, 1, 1, ByteRange::new(0, 0)),
                            format!("failed to read module `{mod_id}`: {err}"),
                        ));
                    }
                    PendingAction::Parsed(idx) => {
                        let item = &to_parse[idx];
                        let (unit, parse_bag) =
                            parsed_slots[idx].take().expect("parsed slot consumed once");
                        self.sources
                            .insert(item.rel_path.clone(), item.source.clone());
                        self.bag.extend_bag(parse_bag);
                        self.module_files
                            .insert(item.mod_id.clone(), item.rel_path.clone());
                        self.module_paths
                            .insert(item.mod_id.clone(), item.norm_path.clone());
                        self.module_imports
                            .insert(item.mod_id.clone(), unit.imports.clone());
                        self.graph.add_module(item.mod_id.clone());
                        if let Some(pkg_mut) = self.packages.get_mut(origin) {
                            pkg_mut.modules.insert(item.mod_id.clone(), unit);
                        }
                    }
                }
            }
        }
    }

    fn path_available(&self, path: &Path) -> bool {
        self.provider.is_file(path)
            || self
                .overlay
                .contains_key(&normalize_overlay_path_with_provider(path, self.provider))
    }

    fn load_module_file(&mut self, origin: &PackageOrigin, id: ModuleId, path: &Path) {
        let Some(pkg) = self.packages.get(origin) else {
            return;
        };
        let norm_path = normalize_overlay_path_with_provider(path, self.provider);
        let rel_base = if path.starts_with(&pkg.root_dir) {
            pkg.root_dir.clone()
        } else {
            normalize_overlay_path_with_provider(&pkg.root_dir, self.provider)
        };
        let rel_path = display_relative_path(&rel_base, path, &pkg.diag_prefix);
        let source = if let Some(dirty) = self.overlay.get(&norm_path) {
            dirty.clone()
        } else {
            match self.provider.read_file(path) {
                Ok(text) => text,
                Err(err) => {
                    self.bag.push(Diagnostic::error(
                        CODE_UNRESOLVED_MODULE,
                        Span::new(rel_path, 1, 1, ByteRange::new(0, 0)),
                        format!("failed to read module `{id}`: {err}"),
                    ));
                    return;
                }
            }
        };

        self.sources.insert(rel_path.clone(), source.clone());
        let timer = (!self.roots.is_empty()).then(crate::profiler::ProfileTimer::start);
        let (unit, clean) = parse_module_unit(id.clone(), &rel_path, &source, &mut self.bag);
        if let Some(timer) = timer {
            self.root_load.parsed_modules += 1;
            self.root_load.parse_us = self.root_load.parse_us.saturating_add(timer.elapsed_us());
            if clean && let Some(ast) = &unit.ast {
                self.root_load.asts.insert(id.clone(), (**ast).clone());
            }
        }
        self.module_files.insert(id.clone(), rel_path);
        self.module_paths.insert(id.clone(), norm_path);
        self.module_imports.insert(id.clone(), unit.imports.clone());
        self.graph.add_module(id.clone());
        if let Some(pkg_mut) = self.packages.get_mut(origin) {
            pkg_mut.modules.insert(id, unit);
        }
    }

    fn resolve_all_imports(&mut self) {
        let mut queue: VecDeque<(PackageOrigin, ModuleId)> = VecDeque::new();

        for (origin, pkg) in &self.packages {
            for mod_id in pkg.modules.keys() {
                queue.push_back((origin.clone(), mod_id.clone()));
            }
        }

        while let Some((origin, mod_id)) = queue.pop_front() {
            if !self.resolved_modules.insert(mod_id.clone()) {
                continue;
            }
            let (imports, accesses, decl_type_refs) = self
                .packages
                .get(&origin)
                .and_then(|p| p.modules.get(&mod_id))
                .map(|u| {
                    let mut trefs: Vec<(ModulePath, Span)> = Vec::new();
                    for d in &u.decls {
                        match &d.kind {
                            DeclKind::Function { type_refs }
                            | DeclKind::TypeAlias { type_refs } => {
                                for tr in type_refs {
                                    if let Some(mp) = &tr.module {
                                        trefs.push((mp.clone(), tr.span.clone()));
                                    }
                                }
                            }
                            DeclKind::Data { constructors } => {
                                for c in constructors {
                                    for tr in c
                                        .payload_type_refs
                                        .iter()
                                        .chain(c.fields.iter().flat_map(|f| f.type_refs.iter()))
                                    {
                                        if let Some(mp) = &tr.module {
                                            trefs.push((mp.clone(), tr.span.clone()));
                                        }
                                    }
                                }
                            }
                            DeclKind::Class | DeclKind::Effect => {}
                        }
                    }
                    (u.imports.clone(), u.accesses.clone(), trefs)
                })
                .unwrap_or_default();

            for (imp_idx, imp) in imports.into_iter().enumerate() {
                match self.resolve_import_decl(&origin, &mod_id, &imp) {
                    Ok(target_id) => {
                        let trailing_named = (target_id.package == PackageOrigin::HsStd
                            && imp.relative_path.is_none()
                            && matches!(imp.items, ImportItems::Module)
                            && imp.path.segments.len() > target_id.segments.len() + 1)
                            .then(|| {
                                imp.path.segments.last().map(|sym| {
                                    ImportItems::Named(vec![(sym.clone(), imp.span.clone())])
                                })
                            })
                            .flatten();
                        if let Some(list) = self.module_imports.get_mut(&mod_id)
                            && let Some(entry) = list.get_mut(imp_idx)
                        {
                            entry.resolved_module = Some(target_id.clone());
                            if let Some(ref named) = trailing_named {
                                entry.items = named.clone();
                            }
                        }
                        if let Some(pkg_mut) = self.packages.get_mut(&origin)
                            && let Some(unit_mut) = pkg_mut.modules.get_mut(&mod_id)
                            && let Some(entry) = unit_mut.imports.get_mut(imp_idx)
                        {
                            entry.resolved_module = Some(target_id.clone());
                            if let Some(named) = trailing_named {
                                entry.items = named;
                            }
                        }
                        self.graph
                            .add_edge(mod_id.clone(), target_id.clone(), imp.span);
                        if matches!(
                            target_id.package,
                            PackageOrigin::Current | PackageOrigin::Dependency(_)
                        ) && !self.resolved_modules.contains(&target_id)
                        {
                            queue.push_back((target_id.package.clone(), target_id));
                        }
                    }
                    Err(diag) => self.bag.push(*diag),
                }
            }

            let is_reachable_prefix = |loader: &ProjectLoader<'_>, mp: &ModulePath| -> bool {
                mp.segments.first().is_some_and(|first| {
                    matches!(first.as_str(), "package" | "self" | "super" | "std" | "hs")
                        || loader
                            .packages
                            .get(&origin)
                            .is_some_and(|p| p.manifest.dependencies.contains_key(first))
                        || loader.host_modules.contains(&mp.segments.join("::"))
                })
            };

            let qualified_candidates: Vec<(ModulePath, Span)> = accesses
                .into_iter()
                .filter_map(|a| a.target_module.map(|mp| (mp, a.span)))
                .chain(decl_type_refs)
                .collect();

            for (mod_path, access_span) in qualified_candidates {
                if is_reachable_prefix(self, &mod_path)
                    && let Ok(target_id) =
                        self.resolve_module_path(&origin, &mod_id, &mod_path, &access_span)
                {
                    self.graph
                        .add_edge(mod_id.clone(), target_id.clone(), access_span);
                    if matches!(
                        target_id.package,
                        PackageOrigin::Current | PackageOrigin::Dependency(_)
                    ) && !self.resolved_modules.contains(&target_id)
                    {
                        queue.push_back((target_id.package.clone(), target_id));
                    }
                }
            }
        }
    }

    fn resolve_import_decl(
        &mut self,
        current_pkg: &PackageOrigin,
        current_mod: &ModuleId,
        imp: &ImportDecl,
    ) -> Result<ModuleId, Box<Diagnostic>> {
        if let Some(resolved) = &imp.resolved_module {
            return Ok(resolved.clone());
        }
        if let Some(rel_str) = &imp.relative_path {
            return self.resolve_relative_path(current_pkg, current_mod, rel_str, &imp.span);
        }
        self.resolve_module_path(current_pkg, current_mod, &imp.path, &imp.span)
    }

    fn resolve_relative_path(
        &mut self,
        current_pkg: &PackageOrigin,
        current_mod: &ModuleId,
        rel_str: &str,
        span: &Span,
    ) -> Result<ModuleId, Box<Diagnostic>> {
        if rel_str.is_empty()
            || rel_str.contains('\0')
            || rel_str.contains('\\')
            || rel_str.starts_with('/')
            || has_windows_drive_prefix(rel_str)
            || Path::new(rel_str).is_absolute()
        {
            return Err(Box::new(Diagnostic::error(
                CODE_UNRESOLVED_MODULE,
                span.clone(),
                format!("relative import `{rel_str}` escapes package root"),
            )));
        }

        let Some(pkg) = self.packages.get(current_pkg) else {
            return Err(Box::new(Diagnostic::error(
                CODE_UNRESOLVED_MODULE,
                span.clone(),
                format!("unknown package for relative import `{rel_str}`"),
            )));
        };
        let pkg_root = pkg.root_dir.clone();
        let canon_root = normalize_overlay_path_with_provider(&pkg_root, self.provider);

        let caller_rel_dir = self
            .module_paths
            .get(current_mod)
            .and_then(|p| {
                p.strip_prefix(&canon_root)
                    .ok()
                    .or_else(|| p.strip_prefix(&pkg_root).ok())
                    .and_then(Path::parent)
                    .map(Path::to_path_buf)
            })
            .unwrap_or_default();

        let rel_from_root = normalize_rel_from_root(&caller_rel_dir, rel_str).ok_or_else(|| {
            Box::new(Diagnostic::error(
                CODE_UNRESOLVED_MODULE,
                span.clone(),
                format!("relative import `{rel_str}` escapes package root"),
            ))
        })?;

        let resolved_path = match self.provider.resolve_contained(&canon_root, &rel_from_root) {
            Ok(p) => p,
            Err(reason) => {
                // Allow dirty overlay files whose parent exists inside canon_root when not a symlink escape.
                let fallback = self.provider.join(&canon_root, &rel_from_root);
                let norm_fallback = normalize_overlay_path_with_provider(&fallback, self.provider);
                if self.overlay.contains_key(&norm_fallback) && !reason.contains("symlink") {
                    norm_fallback
                } else {
                    return Err(Box::new(Diagnostic::error(
                        CODE_UNRESOLVED_MODULE,
                        span.clone(),
                        format!("unresolved relative import `{rel_str}`: {reason}"),
                    )));
                }
            }
        };

        if self.provider.is_dir(&resolved_path) || !self.path_available(&resolved_path) {
            return Err(Box::new(Diagnostic::error(
                CODE_UNRESOLVED_MODULE,
                span.clone(),
                format!("unresolved relative import `{rel_str}`"),
            )));
        }

        let norm_resolved = normalize_overlay_path_with_provider(&resolved_path, self.provider);
        let Some(target_id) =
            self.module_id_of_path(current_pkg, &resolved_path, &norm_resolved, &rel_from_root)
        else {
            return Err(Box::new(Diagnostic::error(
                CODE_UNRESOLVED_MODULE,
                span.clone(),
                format!("unknown package for relative import `{rel_str}`"),
            )));
        };

        let already_loaded = self
            .packages
            .get(current_pkg)
            .is_some_and(|p| p.modules.contains_key(&target_id));
        if !already_loaded {
            self.load_module_file(current_pkg, target_id.clone(), &resolved_path);
        }
        Ok(target_id)
    }

    fn check_duplicate_and_conflicting_imports(&mut self) {
        let origins: Vec<PackageOrigin> = self.packages.keys().cloned().collect();
        for origin in origins {
            let Some(pkg) = self.packages.get(&origin) else {
                continue;
            };
            let pkg_root = pkg.root_dir.clone();
            let canon_root = normalize_overlay_path_with_provider(&pkg_root, self.provider);
            let units: Vec<ModuleUnit> = pkg.modules.values().cloned().collect();

            for unit in units {
                let caller_rel_dir = self
                    .module_paths
                    .get(&unit.id)
                    .and_then(|p| {
                        p.strip_prefix(&canon_root)
                            .ok()
                            .or_else(|| p.strip_prefix(&pkg_root).ok())
                            .and_then(Path::parent)
                            .map(Path::to_path_buf)
                    })
                    .unwrap_or_default();

                let mut groups: BTreeMap<ImportTargetKey, (Vec<usize>, Vec<usize>)> =
                    BTreeMap::new();
                for (idx, imp) in unit.imports.iter().enumerate() {
                    let key = if let Some(resolved) = &imp.resolved_module {
                        ImportTargetKey::Resolved(resolved.clone())
                    } else if let Some(rel) = &imp.relative_path {
                        ImportTargetKey::UnresolvedRelative(normalize_unresolved_relative(
                            &caller_rel_dir,
                            rel,
                        ))
                    } else {
                        ImportTargetKey::UnresolvedModule(imp.path.segments.join("::"))
                    };
                    let entry = groups.entry(key).or_default();
                    if matches!(imp.items, ImportItems::Empty) {
                        entry.1.push(idx);
                    } else {
                        entry.0.push(idx);
                    }
                }

                for (key, (reg, emp)) in groups {
                    for &idx in reg.iter().skip(1) {
                        self.bag.push(Diagnostic::error(
                            CODE_DUPLICATE_IMPORT,
                            unit.imports[idx].span.clone(),
                            format!("duplicate module import `{}`", key.describe()),
                        ));
                    }
                    for &idx in emp.iter().skip(1) {
                        self.bag.push(Diagnostic::error(
                            CODE_DUPLICATE_IMPORT,
                            unit.imports[idx].span.clone(),
                            format!("duplicate empty module import `{}`", key.describe()),
                        ));
                    }
                    if let (Some(&first_reg), Some(&first_emp)) = (reg.first(), emp.first()) {
                        let conflict_idx = if first_reg < first_emp {
                            first_emp
                        } else {
                            first_reg
                        };
                        self.bag.push(Diagnostic::error(
                            CODE_CONFLICTING_IMPORT,
                            unit.imports[conflict_idx].span.clone(),
                            format!(
                                "conflicting regular and empty import of `{}`",
                                key.describe()
                            ),
                        ));
                    }
                }
            }
        }
    }

    fn resolve_module_path(
        &mut self,
        current_pkg: &PackageOrigin,
        current_mod: &ModuleId,
        path: &ModulePath,
        span: &Span,
    ) -> Result<ModuleId, Box<Diagnostic>> {
        let Some((first, rest)) = path.segments.split_first() else {
            return Err(Box::new(Diagnostic::error(
                CODE_UNRESOLVED_MODULE,
                span.clone(),
                "empty module path",
            )));
        };

        let candidate = match first.as_str() {
            "package" => ModuleId::new(current_pkg.clone(), rest.to_vec()),
            "self" => {
                let mut segs = current_mod.segments.clone();
                segs.extend(rest.iter().cloned());
                ModuleId::new(current_pkg.clone(), segs)
            }
            "super" => {
                let mut segs = current_mod.segments.clone();
                let mut idx = 0usize;
                while idx < path.segments.len() && path.segments[idx] == "super" {
                    if segs.pop().is_none() {
                        return Err(Box::new(Diagnostic::error(
                            CODE_UNRESOLVED_MODULE,
                            span.clone(),
                            format!("`{path}` escapes above package root from `{current_mod}`"),
                        )));
                    }
                    idx += 1;
                }
                segs.extend(path.segments[idx..].iter().cloned());
                ModuleId::new(current_pkg.clone(), segs)
            }
            "std" => {
                if rest.is_empty() || !is_std_module(rest) {
                    return Err(Box::new(Diagnostic::error(
                        CODE_UNRESOLVED_MODULE,
                        span.clone(),
                        format!("unknown standard library module `{path}`"),
                    )));
                }
                let std_id = ModuleId::new(PackageOrigin::Std, rest.to_vec());
                self.graph.add_module(std_id.clone());
                return Ok(std_id);
            }
            "hs" => {
                let Some(hs_match) = crate::haskell_import::resolve_hs_std_segments(rest) else {
                    return Err(Box::new(Diagnostic::error(
                        CODE_UNRESOLVED_MODULE,
                        span.clone(),
                        format!("unknown Haskell standard library module `{path}`"),
                    )));
                };
                let hs_id = ModuleId::new(PackageOrigin::HsStd, hs_match.module_segments);
                self.graph.add_module(hs_id.clone());
                self.hs_std_modules.insert(hs_match.module_name);
                return Ok(hs_id);
            }
            other => {
                let is_declared_dep = self
                    .packages
                    .get(current_pkg)
                    .is_some_and(|p| p.manifest.dependencies.contains_key(other));
                if is_declared_dep {
                    let dep_origin = PackageOrigin::Dependency(other.to_owned());
                    let dep_id = ModuleId::new(dep_origin.clone(), rest.to_vec());
                    if self.haskell_deps.contains_key(other) {
                        self.graph.add_module(dep_id.clone());
                        return Ok(dep_id);
                    }
                    if self.packages.contains_key(&dep_origin) {
                        return self.ensure_module_loaded(&dep_origin, dep_id, span);
                    }
                    // Version-only dependency not materialized on disk: treat declared dependency as external node.
                    self.graph.add_module(dep_id.clone());
                    return Ok(dep_id);
                }
                if self.host_modules.contains(&path.segments.join("::")) {
                    let host_id = ModuleId::new(PackageOrigin::Host, path.segments.clone());
                    self.graph.add_module(host_id.clone());
                    return Ok(host_id);
                }
                // Bare relative path: submodule of current module.
                let mut segs = current_mod.segments.clone();
                segs.extend(path.segments.iter().cloned());
                ModuleId::new(current_pkg.clone(), segs)
            }
        };

        self.ensure_module_loaded(current_pkg, candidate, span)
    }

    fn ensure_module_loaded(
        &mut self,
        origin: &PackageOrigin,
        id: ModuleId,
        span: &Span,
    ) -> Result<ModuleId, Box<Diagnostic>> {
        let Some(pkg) = self.packages.get(origin) else {
            return Err(Box::new(Diagnostic::error(
                CODE_UNRESOLVED_MODULE,
                span.clone(),
                format!("unknown package for module `{id}`"),
            )));
        };
        if pkg.modules.contains_key(&id) {
            return Ok(id);
        }

        let Some(found_file) = self.find_module_file_on_disk(origin, &id, span)? else {
            return Err(Box::new(Diagnostic::error(
                CODE_UNRESOLVED_MODULE,
                span.clone(),
                format!("unresolved module `{id}`"),
            )));
        };

        self.load_module_file(origin, id.clone(), &found_file);
        Ok(id)
    }

    fn find_module_file_on_disk(
        &mut self,
        origin: &PackageOrigin,
        id: &ModuleId,
        span: &Span,
    ) -> Result<Option<PathBuf>, Box<Diagnostic>> {
        let Some(pkg) = self.packages.get(origin) else {
            return Ok(None);
        };
        if id.segments.is_empty() {
            return match &pkg.entry_file {
                Some(entry) if self.path_available(entry) => Ok(Some(entry.clone())),
                _ => Ok(None),
            };
        }

        let mut dir = pkg.src_dir.clone();
        for seg in &id.segments[..id.segments.len() - 1] {
            dir = self.provider.join(&dir, Path::new(seg));
        }
        let leaf = &id.segments[id.segments.len() - 1];
        let direct_file = self.provider.join(&dir, Path::new(&format!("{leaf}.emet")));
        let mod_dir = self.provider.join(&dir, Path::new(leaf));
        let mod_file = self.provider.join(&mod_dir, Path::new("mod.emet"));

        let direct_exists = self.path_available(&direct_file);
        let mod_exists = self.path_available(&mod_file);
        if direct_exists && mod_exists {
            self.checked_ambiguous
                .insert((origin.clone(), id.segments.clone()));
            return Err(Box::new(Diagnostic::error(
                CODE_UNRESOLVED_MODULE,
                span.clone(),
                format!(
                    "ambiguous module `{id}`: found both `{}` and `{}`",
                    direct_file.display(),
                    mod_file.display()
                ),
            )));
        }

        if direct_exists {
            Ok(Some(direct_file))
        } else if mod_exists {
            Ok(Some(mod_file))
        } else {
            Ok(None)
        }
    }

    fn resolve_visibilities(&mut self) {
        let origins: Vec<PackageOrigin> = self.packages.keys().cloned().collect();
        for origin in origins {
            let units: Vec<ModuleUnit> = self
                .packages
                .get(&origin)
                .map(|p| p.modules.values().cloned().collect())
                .unwrap_or_default();

            for unit in units {
                for decl in unit.decls {
                    let vis =
                        self.resolve_single_visibility(&unit.id, &decl.visibility, &decl.span);
                    if let DeclKind::Data { constructors } = &decl.kind {
                        for ctor in constructors {
                            let ctor_vis = if matches!(ctor.visibility, Visibility::Private)
                                && ctor.fields.is_empty()
                            {
                                vis.clone()
                            } else if matches!(ctor.visibility, Visibility::Private)
                                && !ctor.fields.is_empty()
                            {
                                // Record constructors take the data type visibility while individual fields default to Private.
                                vis.clone()
                            } else {
                                self.resolve_single_visibility(
                                    &unit.id,
                                    &ctor.visibility,
                                    &ctor.span,
                                )
                            };

                            let mut field_map = BTreeMap::new();
                            for field in &ctor.fields {
                                let field_vis = self.resolve_single_visibility(
                                    &unit.id,
                                    &field.visibility,
                                    &field.span,
                                );
                                field_map.insert(field.name.clone(), (field.clone(), field_vis));
                            }
                            if let Some(pkg) = self.packages.get_mut(&origin) {
                                pkg.resolved_ctors.insert(
                                    (unit.id.clone(), ctor.name.clone()),
                                    ResolvedCtor {
                                        owner_type: decl.name.clone(),
                                        ctor: ctor.clone(),
                                        vis: ctor_vis,
                                        fields: field_map,
                                    },
                                );
                            }
                        }
                    }

                    if let Some(pkg) = self.packages.get_mut(&origin) {
                        pkg.resolved_decls.insert(
                            (unit.id.clone(), decl.name.clone()),
                            ResolvedDecl { decl, vis },
                        );
                    }
                }
            }
        }
    }

    fn resolve_single_visibility(
        &mut self,
        owner_mod: &ModuleId,
        vis: &Visibility,
        span: &Span,
    ) -> ResolvedVisibility {
        match vis {
            Visibility::Private => ResolvedVisibility::Private(owner_mod.clone()),
            Visibility::Public => ResolvedVisibility::Public,
            Visibility::Package => ResolvedVisibility::Package(owner_mod.package.clone()),
            Visibility::Super => match owner_mod.parent() {
                Some(parent) => ResolvedVisibility::Restricted(parent),
                None => {
                    self.bag.push(Diagnostic::error(
                        CODE_INVALID_VISIBILITY,
                        span.clone(),
                        "`pub(super)` is not valid at the package root module",
                    ));
                    ResolvedVisibility::Private(owner_mod.clone())
                }
            },
            Visibility::In(path) => {
                match self.resolve_module_path(&owner_mod.package, owner_mod, path, span) {
                    Ok(target) => {
                        if target.is_ancestor_of(owner_mod) {
                            ResolvedVisibility::Restricted(target)
                        } else {
                            self.bag.push(Diagnostic::error(
                            CODE_INVALID_VISIBILITY,
                            span.clone(),
                            format!(
                                "`pub(in {path})` target `{target}` must be an ancestor of `{owner_mod}`"
                            ),
                        ));
                            ResolvedVisibility::Private(owner_mod.clone())
                        }
                    }
                    Err(_) => {
                        self.bag.push(Diagnostic::error(
                            CODE_INVALID_VISIBILITY,
                            span.clone(),
                            format!("invalid `pub(in {path})` visibility scope"),
                        ));
                        ResolvedVisibility::Private(owner_mod.clone())
                    }
                }
            }
        }
    }

    fn check_explicit_import_and_local_collisions(&mut self) {
        let origins: Vec<PackageOrigin> = self.packages.keys().cloned().collect();
        for origin in origins {
            let declared_deps: BTreeSet<String> = self
                .packages
                .get(&origin)
                .map(|p| p.manifest.dependencies.keys().cloned().collect())
                .unwrap_or_default();
            let units: Vec<ModuleUnit> = self
                .packages
                .get(&origin)
                .map(|p| p.modules.values().cloned().collect())
                .unwrap_or_default();

            for unit in units {
                let mut seen_imported: BTreeMap<(CollisionNs, String), (ModuleId, Span)> =
                    BTreeMap::new();

                for imp in &unit.imports {
                    if !matches!(imp.items, ImportItems::All | ImportItems::Named(_)) {
                        continue;
                    }
                    let target_mod = if let Some(resolved) = &imp.resolved_module {
                        resolved.clone()
                    } else if imp.relative_path.is_none()
                        && let Some(resolved) = unit.id.resolve_import_with_host(
                            &imp.path.segments,
                            &declared_deps,
                            self.host_modules,
                        )
                    {
                        resolved
                    } else {
                        continue;
                    };

                    let exported = match target_mod.package {
                        PackageOrigin::Std => {
                            ExportedModuleSymbols::from_std_module(&imp.path.segments)
                                .unwrap_or_default()
                        }
                        PackageOrigin::HsStd => ExportedModuleSymbols::default(),
                        PackageOrigin::Host => {
                            let key = target_mod.segments.join("::");
                            self.host_specs
                                .get(&key)
                                .map(|spec| ExportedModuleSymbols::from_host_module(spec))
                                .unwrap_or_default()
                        }
                        PackageOrigin::Current | PackageOrigin::Dependency(_) => {
                            let target_unit = self
                                .packages
                                .get(&target_mod.package)
                                .and_then(|p| p.modules.get(&target_mod));
                            match target_unit.and_then(|tu| tu.ast.as_deref()) {
                                Some(ast) => ExportedModuleSymbols::from_module_for_caller(
                                    &target_mod,
                                    &unit.id,
                                    ast,
                                    &declared_deps,
                                ),
                                None => ExportedModuleSymbols::default(),
                            }
                        }
                    };

                    record_import_symbols_and_check_collisions(
                        &target_mod,
                        &imp.items,
                        &imp.span,
                        &exported,
                        &mut seen_imported,
                        &mut self.bag,
                    );
                }

                let local_decls = if let Some(ast) = &unit.ast {
                    let src = self.sources.get(&unit.file_path).unwrap_or("");
                    collect_local_top_decls(&unit.file_path, src, ast)
                } else {
                    collect_local_top_decls_fallback(&unit.decls)
                };

                for (ns, name, local_span) in local_decls {
                    if let Some((imp_mod, imp_span)) = seen_imported.get(&(ns, name.clone())) {
                        let ns_label = ns.label();
                        self.bag.push(
                            Diagnostic::error(
                                CODE_LOCAL_IMPORT_COLLISION,
                                local_span,
                                format!(
                                    "local {ns_label} declaration `{name}` conflicts with explicit import from `{imp_mod}`"
                                ),
                            )
                            .with_related(RelatedSpan::new(
                                imp_span.clone(),
                                format!("`{name}` explicitly imported from `{imp_mod}` here"),
                            )),
                        );
                    }
                }
            }
        }
    }

    fn check_cross_module_accesses(&mut self) {
        let origins: Vec<PackageOrigin> = self.packages.keys().cloned().collect();
        for origin in origins {
            let units: Vec<ModuleUnit> = self
                .packages
                .get(&origin)
                .map(|p| p.modules.values().cloned().collect())
                .unwrap_or_default();

            for unit in units {
                // Collect imported module targets and named symbol bindings in scope.
                let mut imported_modules: BTreeMap<String, ModuleId> = BTreeMap::new();
                let mut imported_symbols: BTreeMap<String, ModuleId> = BTreeMap::new();

                for imp in &unit.imports {
                    if matches!(imp.items, ImportItems::Empty) {
                        continue;
                    }
                    let Ok(target_mod) = self.resolve_import_decl(&origin, &unit.id, imp) else {
                        continue;
                    };

                    if imp.relative_path.is_none()
                        && let Some(alias) = imp.path.segments.last()
                    {
                        imported_modules.insert(alias.clone(), target_mod.clone());
                    }

                    match &imp.items {
                        ImportItems::Module | ImportItems::Empty => {}
                        ImportItems::All => {
                            if let Some(target_pkg) = self.packages.get(&target_mod.package) {
                                for ((m_id, name), rdecl) in &target_pkg.resolved_decls {
                                    if m_id == &target_mod && rdecl.vis.is_visible_from(&unit.id) {
                                        imported_symbols.insert(name.clone(), target_mod.clone());
                                    }
                                }
                            }
                        }
                        ImportItems::Named(items) => {
                            for (name, item_span) in items {
                                imported_symbols.insert(name.clone(), target_mod.clone());
                                self.check_symbol_visibility(
                                    &unit.id,
                                    &target_mod,
                                    name,
                                    item_span,
                                );
                            }
                        }
                    }
                }

                for access in &unit.accesses {
                    if let Some(mod_path) = &access.target_module {
                        let resolved_mod = match mod_path.segments.as_slice() {
                            [alias] if imported_modules.contains_key(alias) => {
                                Some(imported_modules[alias].clone())
                            }
                            _ => self
                                .resolve_module_path(&origin, &unit.id, mod_path, &access.span)
                                .ok(),
                        };
                        if let Some(target_mod) = resolved_mod {
                            self.check_symbol_visibility(
                                &unit.id,
                                &target_mod,
                                &access.symbol,
                                &access.span,
                            );
                            if let Some(ctor_name) = &access.constructor {
                                self.check_constructor_and_fields(
                                    &unit.id,
                                    &target_mod,
                                    ctor_name,
                                    &access.fields,
                                    &access.span,
                                );
                            }
                        }
                    } else if let Some(ctor_name) = &access.constructor {
                        let owner_mod = imported_symbols
                            .get(ctor_name)
                            .cloned()
                            .unwrap_or_else(|| unit.id.clone());
                        if owner_mod != unit.id {
                            self.check_constructor_and_fields(
                                &unit.id,
                                &owner_mod,
                                ctor_name,
                                &access.fields,
                                &access.span,
                            );
                        }
                    }
                }

                for decl in &unit.decls {
                    let type_refs: Vec<&TypeRef> = match &decl.kind {
                        DeclKind::Function { type_refs } | DeclKind::TypeAlias { type_refs } => {
                            type_refs.iter().collect()
                        }
                        DeclKind::Data { constructors } => constructors
                            .iter()
                            .flat_map(|c| {
                                c.payload_type_refs
                                    .iter()
                                    .chain(c.fields.iter().flat_map(|f| f.type_refs.iter()))
                            })
                            .collect(),
                        DeclKind::Class | DeclKind::Effect => Vec::new(),
                    };
                    for tref in type_refs {
                        if let Some(mod_path) = &tref.module {
                            let resolved_mod = match mod_path.segments.as_slice() {
                                [alias] if imported_modules.contains_key(alias) => {
                                    Some(imported_modules[alias].clone())
                                }
                                _ => self
                                    .resolve_module_path(&origin, &unit.id, mod_path, &tref.span)
                                    .ok(),
                            };
                            if let Some(target_mod) = resolved_mod {
                                self.check_symbol_visibility(
                                    &unit.id,
                                    &target_mod,
                                    &tref.name,
                                    &tref.span,
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    fn check_symbol_visibility(
        &mut self,
        caller: &ModuleId,
        target_mod: &ModuleId,
        symbol: &str,
        span: &Span,
    ) {
        let Some(pkg) = self.packages.get(&target_mod.package) else {
            return;
        };

        if let Some(rdecl) = pkg
            .resolved_decls
            .get(&(target_mod.clone(), symbol.to_owned()))
        {
            if !rdecl.vis.is_visible_from(caller) {
                self.bag.push(
                    Diagnostic::error(
                        CODE_VISIBILITY_VIOLATION,
                        span.clone(),
                        format!(
                            "symbol `{symbol}` in `{target_mod}` is {} and cannot be accessed from `{caller}`",
                            rdecl.vis.describe()
                        ),
                    )
                    .with_related(RelatedSpan::new(
                        rdecl.decl.span.clone(),
                        format!("`{symbol}` defined here"),
                    )),
                );
            }
            return;
        }

        if let Some(rctor) = pkg
            .resolved_ctors
            .get(&(target_mod.clone(), symbol.to_owned()))
            && !rctor.vis.is_visible_from(caller)
        {
            self.bag.push(
                Diagnostic::error(
                    CODE_VISIBILITY_VIOLATION,
                    span.clone(),
                    format!(
                        "constructor `{symbol}` in `{target_mod}` is {} and cannot be accessed from `{caller}`",
                        rctor.vis.describe()
                    ),
                )
                .with_related(RelatedSpan::new(
                    rctor.ctor.span.clone(),
                    format!("constructor `{symbol}` defined here"),
                )),
            );
        }
    }

    fn check_constructor_and_fields(
        &mut self,
        caller: &ModuleId,
        target_mod: &ModuleId,
        ctor_name: &str,
        accessed_fields: &[(String, Span)],
        span: &Span,
    ) {
        let Some(pkg) = self.packages.get(&target_mod.package) else {
            return;
        };
        let Some(rctor) = pkg
            .resolved_ctors
            .get(&(target_mod.clone(), ctor_name.to_owned()))
        else {
            return;
        };

        if !rctor.vis.is_visible_from(caller) {
            self.bag.push(
                Diagnostic::error(
                    CODE_VISIBILITY_VIOLATION,
                    span.clone(),
                    format!(
                        "constructor `{ctor_name}` of `{}` in `{target_mod}` is {} and cannot be used from `{caller}`",
                        rctor.owner_type,
                        rctor.vis.describe()
                    ),
                )
                .with_related(RelatedSpan::new(
                    rctor.ctor.span.clone(),
                    format!("constructor `{ctor_name}` defined here"),
                )),
            );
            return;
        }

        for (field_name, field_span) in accessed_fields {
            if let Some((field_decl, field_vis)) = rctor.fields.get(field_name)
                && !field_vis.is_visible_from(caller)
            {
                self.bag.push(
                    Diagnostic::error(
                        CODE_VISIBILITY_VIOLATION,
                        field_span.clone(),
                        format!(
                            "field `{field_name}` of `{ctor_name}` in `{target_mod}` is {} and cannot be accessed from `{caller}`",
                            field_vis.describe()
                        ),
                    )
                    .with_related(RelatedSpan::new(
                        field_decl.span.clone(),
                        format!("field `{field_name}` declared here"),
                    )),
                );
            }
        }
    }

    fn check_private_in_public(&mut self) {
        let origins: Vec<PackageOrigin> = self.packages.keys().cloned().collect();
        for origin in origins {
            let decls: Vec<(ModuleId, ResolvedDecl)> = self
                .packages
                .get(&origin)
                .map(|p| {
                    p.resolved_decls
                        .iter()
                        .map(|((m, _), d)| (m.clone(), d.clone()))
                        .collect()
                })
                .unwrap_or_default();

            for (mod_id, rdecl) in decls {
                if matches!(rdecl.vis, ResolvedVisibility::Private(_)) {
                    continue;
                }
                match &rdecl.decl.kind {
                    DeclKind::Function { type_refs } | DeclKind::TypeAlias { type_refs } => {
                        for tref in type_refs {
                            self.verify_type_not_more_private(
                                &mod_id,
                                &rdecl.decl.name,
                                &rdecl.vis,
                                tref,
                            );
                        }
                    }
                    DeclKind::Data { constructors } => {
                        for ctor in constructors {
                            for tref in &ctor.payload_type_refs {
                                self.verify_type_not_more_private(
                                    &mod_id,
                                    &rdecl.decl.name,
                                    &rdecl.vis,
                                    tref,
                                );
                            }
                            for field in &ctor.fields {
                                let field_vis = self
                                    .packages
                                    .get(&origin)
                                    .and_then(|p| {
                                        p.resolved_ctors.get(&(mod_id.clone(), ctor.name.clone()))
                                    })
                                    .and_then(|rc| rc.fields.get(&field.name))
                                    .map(|(_, v)| v.clone())
                                    .unwrap_or_else(|| ResolvedVisibility::Private(mod_id.clone()));
                                if !matches!(field_vis, ResolvedVisibility::Private(_)) {
                                    for tref in &field.type_refs {
                                        self.verify_type_not_more_private(
                                            &mod_id,
                                            &field.name,
                                            &field_vis,
                                            tref,
                                        );
                                    }
                                }
                            }
                        }
                    }
                    DeclKind::Class | DeclKind::Effect => {}
                }
            }
        }
    }

    fn verify_type_not_more_private(
        &mut self,
        owner_mod: &ModuleId,
        item_name: &str,
        item_vis: &ResolvedVisibility,
        tref: &TypeRef,
    ) {
        let target_mod = match &tref.module {
            Some(p) => match self.resolve_module_path(&owner_mod.package, owner_mod, p, &tref.span)
            {
                Ok(m) => m,
                Err(_) => return,
            },
            None => owner_mod.clone(),
        };

        let Some(pkg) = self.packages.get(&target_mod.package) else {
            return;
        };
        let Some(target_decl) = pkg
            .resolved_decls
            .get(&(target_mod.clone(), tref.name.clone()))
        else {
            return;
        };

        if !target_decl.vis.is_contained_within(item_vis) {
            self.bag.push(
                Diagnostic::error(
                    CODE_PRIVATE_IN_PUBLIC,
                    tref.span.clone(),
                    format!(
                        "public item `{item_name}` exposes type `{}` which is {}",
                        tref.name,
                        target_decl.vis.describe()
                    ),
                )
                .with_related(RelatedSpan::new(
                    target_decl.decl.span.clone(),
                    format!("type `{}` declared here", tref.name),
                )),
            );
        }
    }
}

pub(crate) fn normalize_overlay_path_with_provider(
    path: &Path,
    provider: &dyn SourceProvider,
) -> PathBuf {
    if let Ok(canon) = provider.canonicalize(path) {
        return normalize_fs_path(&canon);
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name())
        && let Ok(canon_parent) = provider.canonicalize(parent)
    {
        return normalize_fs_path(&provider.join(&canon_parent, Path::new(name)));
    }
    normalize_fs_path(path)
}

fn display_relative_path(root: &Path, full: &Path, prefix: &str) -> String {
    let norm_root = normalize_fs_path(root);
    let norm_full = normalize_fs_path(full);
    let rel = norm_full.strip_prefix(&norm_root).unwrap_or(&norm_full);
    let normalized = display_path_slashes(rel);
    format!("{prefix}{normalized}")
}

fn collect_emet_files_with_provider(
    dir: &Path,
    provider: &dyn SourceProvider,
    out: &mut Vec<PathBuf>,
) {
    let Ok(mut names) = provider.read_dir_names(dir) else {
        return;
    };
    names.sort();
    for name in names {
        if name.starts_with('.') || name == "target" {
            continue;
        }
        let path = provider.join(dir, Path::new(&name));
        if provider.is_dir(&path) {
            collect_emet_files_with_provider(&path, provider, out);
        } else if path.extension().and_then(|s| s.to_str()) == Some("emet") {
            out.push(path);
        }
    }
}

fn module_id_from_file(origin: &PackageOrigin, src_dir: &Path, file: &Path) -> Option<ModuleId> {
    let norm_src = normalize_fs_path(src_dir);
    let norm_file = normalize_fs_path(file);
    let rel = norm_file.strip_prefix(&norm_src).ok()?;
    let mut parts: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    let last = parts.pop()?;
    if last == "mod.emet" {
        if parts.is_empty() {
            return None;
        }
    } else {
        let stem = last.strip_suffix(".emet")?;
        parts.push(stem.to_owned());
    }
    Some(ModuleId::new(origin.clone(), parts))
}

fn is_valid_module_segment(seg: &str) -> bool {
    let mut chars = seg.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_std_module(segments: &[String]) -> bool {
    crate::stdlib::is_std_module(segments)
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum ImportTargetKey {
    Resolved(ModuleId),
    UnresolvedModule(String),
    UnresolvedRelative(String),
}

impl ImportTargetKey {
    fn describe(&self) -> String {
        match self {
            Self::Resolved(id) => id.to_string(),
            Self::UnresolvedModule(name) | Self::UnresolvedRelative(name) => name.clone(),
        }
    }
}

fn normalize_rel_from_root(caller_rel_dir: &Path, rel_str: &str) -> Option<PathBuf> {
    if rel_str.is_empty()
        || rel_str.contains('\0')
        || rel_str.contains('\\')
        || rel_str.starts_with('/')
        || has_windows_drive_prefix(rel_str)
    {
        return None;
    }
    let rel_path = Path::new(rel_str);
    if rel_path.is_absolute() {
        return None;
    }
    let mut segs: Vec<String> = caller_rel_dir
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    for comp in rel_path.components() {
        match comp {
            Component::Normal(s) => segs.push(s.to_string_lossy().into_owned()),
            Component::CurDir => {}
            Component::ParentDir => {
                segs.pop()?;
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if segs.is_empty() {
        return None;
    }
    Some(PathBuf::from(segs.join("/")))
}

fn normalize_unresolved_relative(caller_rel_dir: &Path, rel_str: &str) -> String {
    if let Some(norm) = normalize_rel_from_root(caller_rel_dir, rel_str) {
        return norm
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
    }
    rel_str.trim().to_owned()
}

/// Checks a standalone parsed [`Module`] (without project `emet.toml`) for duplicate (`E03009`)
/// and conflicting regular/empty (`E03010`) imports.
pub(crate) fn check_duplicate_and_conflicting_imports_in_module(
    file: &str,
    source: &str,
    module: &Module,
    bag: &mut DiagnosticBag,
) {
    let mut groups: BTreeMap<ImportTargetKey, (Vec<ByteRange>, Vec<ByteRange>)> = BTreeMap::new();
    for decl in &module.decls {
        let Decl::Import { target, empty, .. } = &decl.node else {
            continue;
        };
        let key = match target {
            ImportTarget::ModulePath(segs) => ImportTargetKey::UnresolvedModule(segs.join("::")),
            ImportTarget::RelativePath(p) => {
                ImportTargetKey::UnresolvedRelative(normalize_unresolved_relative(Path::new(""), p))
            }
        };
        let entry = groups.entry(key).or_default();
        if *empty {
            entry.1.push(decl.span);
        } else {
            entry.0.push(decl.span);
        }
    }

    for (key, (reg, emp)) in groups {
        for &sp in reg.iter().skip(1) {
            bag.push(Diagnostic::error(
                CODE_DUPLICATE_IMPORT,
                Span::from_source(file, source, sp.start, sp.end),
                format!("duplicate module import `{}`", key.describe()),
            ));
        }
        for &sp in emp.iter().skip(1) {
            bag.push(Diagnostic::error(
                CODE_DUPLICATE_IMPORT,
                Span::from_source(file, source, sp.start, sp.end),
                format!("duplicate empty module import `{}`", key.describe()),
            ));
        }
        if let (Some(&first_reg), Some(&first_emp)) = (reg.first(), emp.first()) {
            let conflict_sp = if first_reg.start < first_emp.start {
                first_emp
            } else {
                first_reg
            };
            bag.push(Diagnostic::error(
                CODE_CONFLICTING_IMPORT,
                Span::from_source(file, source, conflict_sp.start, conflict_sp.end),
                format!(
                    "conflicting regular and empty import of `{}`",
                    key.describe()
                ),
            ));
        }
    }
}

/// Lightweight parser for `.emet` `import`, `pub(...)` declarations, and cross-module accesses.
fn parse_module_unit(
    id: ModuleId,
    file_path: &str,
    source: &str,
    bag: &mut DiagnosticBag,
) -> (ModuleUnit, bool) {
    let mut imports = Vec::new();
    let mut syn_bag = DiagnosticBag::new();
    let ast = parse_module_shared(file_path, source, &mut syn_bag);
    let clean = !syn_bag.has_errors(false);
    if let Some(ref parsed_mod) = ast {
        for diag in syn_bag.resolve() {
            if diag.code().as_str() == "E01009" && diag.message().contains("import") {
                bag.push(diag);
            }
        }
        for decl in &parsed_mod.decls {
            if let Decl::Import { target, empty, .. } = &decl.node
                && let Some(imp) =
                    parse_import_decl_from_ast(file_path, source, decl.span, target, *empty, bag)
            {
                imports.push(imp);
            }
        }
    }

    let mut decls = Vec::new();
    let mut accesses = Vec::new();
    let mut import_paren_depth = 0usize;

    let mut offset = 0usize;
    for raw_line in source.split('\n') {
        let line_start = offset;
        offset += raw_line.len() + 1;
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let code_part = strip_line_comment(line);
        let trimmed = code_part.trim();
        if import_paren_depth > 0 {
            import_paren_depth = update_paren_depth(import_paren_depth, code_part);
            continue;
        }
        if trimmed.is_empty() {
            continue;
        }
        let indent = code_part.len() - code_part.trim_start().len();
        let trimmed_start = line_start + indent;

        if indent == 0 && trimmed.starts_with("import") && after_kw(trimmed, "import") {
            import_paren_depth = update_paren_depth(0, code_part);
            continue;
        }

        if indent == 0
            && let Some(decl) = parse_top_level_decl(file_path, source, trimmed_start, trimmed, bag)
        {
            decls.push(decl);
            continue;
        }

        extract_accesses_from_line(file_path, source, trimmed_start, trimmed, &mut accesses);
    }

    let unit = ModuleUnit {
        id,
        file_path: file_path.to_owned(),
        imports,
        decls,
        accesses,
        ast,
    };
    (unit, clean)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum CollisionNs {
    Value,
    Type,
}

impl CollisionNs {
    const fn label(self) -> &'static str {
        match self {
            Self::Value => "value",
            Self::Type => "type",
        }
    }
}

fn record_import_symbols_and_check_collisions(
    target_mod: &ModuleId,
    items: &ImportItems,
    imp_span: &Span,
    exported: &ExportedModuleSymbols,
    seen_imported: &mut BTreeMap<(CollisionNs, String), (ModuleId, Span)>,
    bag: &mut DiagnosticBag,
) {
    let mut introduced: BTreeSet<(CollisionNs, String)> = BTreeSet::new();
    match items {
        ImportItems::Module | ImportItems::Empty => return,
        ImportItems::All => {
            for name in exported
                .values
                .iter()
                .chain(exported.constructors.iter())
                .chain(exported.effect_ops.iter())
            {
                introduced.insert((CollisionNs::Value, name.clone()));
            }
            for name in exported
                .types
                .iter()
                .chain(exported.classes.iter())
                .chain(exported.effects.iter())
            {
                introduced.insert((CollisionNs::Type, name.clone()));
            }
        }
        ImportItems::Named(list) => {
            for (name, _) in list {
                if exported.values.contains(name)
                    || exported.constructors.contains(name)
                    || exported.effect_ops.contains(name)
                {
                    introduced.insert((CollisionNs::Value, name.clone()));
                }
                if exported.types.contains(name)
                    || exported.classes.contains(name)
                    || exported.effects.contains(name)
                {
                    introduced.insert((CollisionNs::Type, name.clone()));
                }
            }
        }
    }

    for (ns, name) in introduced {
        if let Some((prev_mod, prev_span)) = seen_imported.get(&(ns, name.clone())) {
            if prev_mod != target_mod {
                let ns_label = ns.label();
                bag.push(
                    Diagnostic::error(
                        CODE_IMPORT_COLLISION,
                        imp_span.clone(),
                        format!(
                            "ambiguous {ns_label} import `{name}`: explicitly imported from both `{prev_mod}` and `{target_mod}`"
                        ),
                    )
                    .with_related(RelatedSpan::new(
                        prev_span.clone(),
                        format!("previous explicit import of `{name}` from `{prev_mod}`"),
                    )),
                );
            }
        } else {
            seen_imported.insert((ns, name), (target_mod.clone(), imp_span.clone()));
        }
    }
}

fn collect_local_top_decls(
    file: &str,
    source: &str,
    module: &Module,
) -> Vec<(CollisionNs, String, Span)> {
    let mut seen: BTreeSet<(CollisionNs, String)> = BTreeSet::new();
    let mut out = Vec::new();
    let mut push_unique = |ns: CollisionNs, name: &str, range: ByteRange| {
        if seen.insert((ns, name.to_owned())) {
            let sp = if source.is_empty() {
                Span::new(file, 1, 1, range)
            } else {
                Span::from_source(file, source, range.start, range.end)
            };
            out.push((ns, name.to_owned(), sp));
        }
    };
    for decl in &module.decls {
        match &decl.node {
            Decl::TypeSig { name, .. } => push_unique(CollisionNs::Value, name, decl.span),
            Decl::FunEq(eq) => push_unique(CollisionNs::Value, &eq.name, decl.span),
            Decl::Data { name, ctors, .. } => {
                push_unique(CollisionNs::Type, name, decl.span);
                for ctor in ctors {
                    push_unique(CollisionNs::Value, &ctor.node.name, ctor.span);
                }
            }
            Decl::TypeAlias { name, .. } => push_unique(CollisionNs::Type, name, decl.span),
            Decl::Class { name, methods, .. } => {
                push_unique(CollisionNs::Type, name, decl.span);
                for m in methods {
                    push_unique(CollisionNs::Value, &m.node.name, m.span);
                }
            }
            Decl::Effect { name, ops, .. } => {
                push_unique(CollisionNs::Type, name, decl.span);
                for op in ops {
                    push_unique(CollisionNs::Value, &op.node.name, op.span);
                }
            }
            Decl::Import { .. } | Decl::Instance { .. } | Decl::Default { .. } => {}
        }
    }
    out
}

fn collect_local_top_decls_fallback(decls: &[ModuleDecl]) -> Vec<(CollisionNs, String, Span)> {
    let mut seen: BTreeSet<(CollisionNs, String)> = BTreeSet::new();
    let mut out = Vec::new();
    let mut push_unique = |ns: CollisionNs, name: &str, span: &Span| {
        if seen.insert((ns, name.to_owned())) {
            out.push((ns, name.to_owned(), span.clone()));
        }
    };
    for decl in decls {
        match &decl.kind {
            DeclKind::Function { .. } => push_unique(CollisionNs::Value, &decl.name, &decl.span),
            DeclKind::TypeAlias { .. } | DeclKind::Class | DeclKind::Effect => {
                push_unique(CollisionNs::Type, &decl.name, &decl.span);
            }
            DeclKind::Data { constructors } => {
                push_unique(CollisionNs::Type, &decl.name, &decl.span);
                for c in constructors {
                    push_unique(CollisionNs::Value, &c.name, &c.span);
                }
            }
        }
    }
    out
}

/// Checks standalone single-file explicit `std::*` import collisions (`E03011` and `E03012`).
pub(crate) fn check_standalone_explicit_import_collisions(
    file: &str,
    source: &str,
    module: &Module,
    bag: &mut DiagnosticBag,
) {
    let mut seen_imported: BTreeMap<(CollisionNs, String), (ModuleId, Span)> = BTreeMap::new();
    for decl in &module.decls {
        let Decl::Import {
            target: ImportTarget::ModulePath(segs),
            items,
            empty,
            ..
        } = &decl.node
        else {
            continue;
        };
        if *empty || !segs.first().is_some_and(|s| s == "std") {
            continue;
        }
        let mod_items = match items {
            crate::syntax::ImportItems::Module => continue,
            crate::syntax::ImportItems::Empty => continue,
            crate::syntax::ImportItems::All => ImportItems::All,
            crate::syntax::ImportItems::Named(names) => ImportItems::Named(
                names
                    .iter()
                    .map(|n| {
                        (
                            n.clone(),
                            Span::from_source(file, source, decl.span.start, decl.span.end),
                        )
                    })
                    .collect(),
            ),
        };
        let Some(exported) = ExportedModuleSymbols::from_std_module(segs) else {
            continue;
        };
        let target_mod = ModuleId::new(PackageOrigin::Std, segs[1..].to_vec());
        let imp_span = Span::from_source(file, source, decl.span.start, decl.span.end);
        record_import_symbols_and_check_collisions(
            &target_mod,
            &mod_items,
            &imp_span,
            &exported,
            &mut seen_imported,
            bag,
        );
    }

    if seen_imported.is_empty() {
        return;
    }

    for (ns, name, local_span) in collect_local_top_decls(file, source, module) {
        if let Some((imp_mod, imp_span)) = seen_imported.get(&(ns, name.clone())) {
            let ns_label = ns.label();
            bag.push(
                Diagnostic::error(
                    CODE_LOCAL_IMPORT_COLLISION,
                    local_span,
                    format!(
                        "local {ns_label} declaration `{name}` conflicts with explicit import from `{imp_mod}`"
                    ),
                )
                .with_related(RelatedSpan::new(
                    imp_span.clone(),
                    format!("`{name}` explicitly imported from `{imp_mod}` here"),
                )),
            );
        }
    }
}

fn update_paren_depth(mut depth: usize, s: &str) -> usize {
    let bytes = s.as_bytes();
    let mut in_str = false;
    let mut escaped = false;
    for &b in bytes {
        if in_str {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_str = false;
            }
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    depth
}

fn parse_import_decl_from_ast(
    file: &str,
    source: &str,
    decl_span: ByteRange,
    target: &ImportTarget,
    empty: bool,
    bag: &mut DiagnosticBag,
) -> Option<ImportDecl> {
    let span = Span::from_source(file, source, decl_span.start, decl_span.end);
    let snippet = source.get(decl_span.start..decl_span.end).unwrap_or("");
    match target {
        ImportTarget::RelativePath(p) => Some(ImportDecl {
            path: ModulePath {
                segments: Vec::new(),
            },
            relative_path: Some(p.clone()),
            resolved_module: None,
            items: if empty {
                ImportItems::Empty
            } else {
                ImportItems::All
            },
            span,
        }),
        ImportTarget::ModulePath(segs) => {
            let path = match ModulePath::parse(&segs.join("::")) {
                Ok(p) => p,
                Err(msg) => {
                    bag.push(Diagnostic::error(CODE_UNRESOLVED_MODULE, span, msg));
                    return None;
                }
            };
            let items = if empty {
                ImportItems::Empty
            } else if let Some(brace_pos) = snippet.find("::{")
                && let Some(close_pos) = snippet[brace_pos + 3..].find('}')
            {
                let items_raw = &snippet[brace_pos + 3..brace_pos + 3 + close_pos];
                let items_base = decl_span.start + brace_pos + 3;
                ImportItems::Named(parse_item_list(file, source, items_base, items_raw))
            } else if snippet.trim_end().ends_with("::*") {
                ImportItems::All
            } else {
                ImportItems::Module
            };
            Some(ImportDecl {
                path,
                relative_path: None,
                resolved_module: None,
                items,
                span,
            })
        }
    }
}

fn after_kw(s: &str, kw: &str) -> bool {
    s.strip_prefix(kw)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
}

fn strip_line_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut in_str = false;
    let mut escaped = false;
    let mut idx = 0usize;
    while idx < bytes.len() {
        let b = bytes[idx];
        if in_str {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_str = false;
            }
            idx += 1;
            continue;
        }
        if b == b'"' {
            in_str = true;
            idx += 1;
            continue;
        }
        if b == b'-' && idx + 1 < bytes.len() && bytes[idx + 1] == b'-' {
            return &line[..idx];
        }
        idx += 1;
    }
    line
}

fn parse_item_list(file: &str, source: &str, base_offset: usize, raw: &str) -> Vec<(String, Span)> {
    let mut items = Vec::new();
    let mut local_off = 0usize;
    for chunk in raw.split(',') {
        let chunk_start = local_off;
        local_off += chunk.len() + 1;
        let lead_ws = chunk.len() - chunk.trim_start().len();
        let name = chunk.trim();
        if !name.is_empty() {
            let start = base_offset + chunk_start + lead_ws;
            let end = start + name.len();
            items.push((name.to_owned(), Span::from_source(file, source, start, end)));
        }
    }
    items
}

fn split_visibility_prefix<'a>(
    file: &str,
    source: &str,
    base_offset: usize,
    trimmed: &'a str,
    bag: &mut DiagnosticBag,
) -> Option<(Visibility, usize, &'a str)> {
    if !after_kw(trimmed, "pub") && !trimmed.starts_with("pub(") {
        return Some((Visibility::Private, base_offset, trimmed));
    }

    if let Some(after) = trimmed.strip_prefix("pub(") {
        let Some(close_idx) = after.find(')') else {
            bag.push(Diagnostic::error(
                CODE_INVALID_VISIBILITY,
                Span::from_source(file, source, base_offset, base_offset + trimmed.len()),
                "unterminated `pub(...)` visibility modifier",
            ));
            return None;
        };
        let vis_str = &trimmed[..4 + close_idx + 1];
        let rest_raw = &trimmed[4 + close_idx + 1..];
        let rest = rest_raw.trim_start();
        let rest_off = base_offset + (trimmed.len() - rest.len());
        let vis = match Visibility::parse(vis_str) {
            Ok(v) => v,
            Err(msg) => {
                bag.push(Diagnostic::error(
                    CODE_INVALID_VISIBILITY,
                    Span::from_source(file, source, base_offset, base_offset + vis_str.len()),
                    msg,
                ));
                Visibility::Private
            }
        };
        Some((vis, rest_off, rest))
    } else {
        let rest_raw = &trimmed[3..];
        let rest = rest_raw.trim_start();
        let rest_off = base_offset + (trimmed.len() - rest.len());
        Some((Visibility::Public, rest_off, rest))
    }
}

fn parse_top_level_decl(
    file: &str,
    source: &str,
    line_start: usize,
    trimmed: &str,
    bag: &mut DiagnosticBag,
) -> Option<ModuleDecl> {
    let (vis, rest_off, rest) = split_visibility_prefix(file, source, line_start, trimmed, bag)?;
    let full_span = Span::from_source(file, source, line_start, line_start + trimmed.len());

    if after_kw(rest, "data") {
        let after_data = rest[4..].trim_start();
        let name = after_data.split_whitespace().next()?.to_owned();
        let constructors = if let Some(eq_pos) = after_data.find('=') {
            let raw_rhs = &after_data[eq_pos + 1..];
            let rhs_lead = raw_rhs.len() - raw_rhs.trim_start().len();
            let rhs = raw_rhs.trim();
            let rhs_off = rest_off + (rest.len() - after_data.len()) + eq_pos + 1 + rhs_lead;
            parse_data_constructors(file, source, rhs_off, rhs, bag)
        } else {
            Vec::new()
        };
        return Some(ModuleDecl {
            name,
            visibility: vis,
            span: full_span,
            kind: DeclKind::Data { constructors },
        });
    }

    if after_kw(rest, "type") {
        let after_type = rest[4..].trim_start();
        let name = after_type.split_whitespace().next()?.to_owned();
        let type_refs = if let Some(eq_pos) = after_type.find('=') {
            let rhs = &after_type[eq_pos + 1..];
            let rhs_off = rest_off + (rest.len() - after_type.len()) + eq_pos + 1;
            extract_type_refs(file, source, rhs_off, rhs)
        } else {
            Vec::new()
        };
        return Some(ModuleDecl {
            name,
            visibility: vis,
            span: full_span,
            kind: DeclKind::TypeAlias { type_refs },
        });
    }

    if after_kw(rest, "class") {
        let name = rest[5..].split_whitespace().next()?.to_owned();
        return Some(ModuleDecl {
            name,
            visibility: vis,
            span: full_span,
            kind: DeclKind::Class,
        });
    }

    if after_kw(rest, "effect") {
        let name = rest[6..].split_whitespace().next()?.to_owned();
        return Some(ModuleDecl {
            name,
            visibility: vis,
            span: full_span,
            kind: DeclKind::Effect,
        });
    }

    // Function / value type signature: `[vis] name :: Type`
    if let Some(sig_pos) = rest.find("::") {
        let lhs = rest[..sig_pos].trim();
        if is_valid_module_segment(lhs) {
            let rhs = &rest[sig_pos + 2..];
            let rhs_off = rest_off + sig_pos + 2;
            let type_refs = extract_type_refs(file, source, rhs_off, rhs);
            return Some(ModuleDecl {
                name: lhs.to_owned(),
                visibility: vis,
                span: full_span,
                kind: DeclKind::Function { type_refs },
            });
        }
    }

    None
}

fn parse_data_constructors(
    file: &str,
    source: &str,
    rhs_off: usize,
    rhs: &str,
    bag: &mut DiagnosticBag,
) -> Vec<ConstructorDecl> {
    let mut ctors = Vec::new();
    let mut local_off = 0usize;
    for branch in split_top_level_pipes(rhs) {
        let branch_start = rhs_off + local_off;
        local_off += branch.len() + 1;
        let lead_ws = branch.len() - branch.trim_start().len();
        let trimmed = branch.trim();
        if trimmed.is_empty() {
            continue;
        }
        let start = branch_start + lead_ws;
        let Some((vis, rest_off, rest)) =
            split_visibility_prefix(file, source, start, trimmed, bag)
        else {
            continue;
        };
        let ctor_name = rest
            .split(|c: char| c.is_whitespace() || c == '{')
            .next()
            .unwrap_or("")
            .trim();
        if ctor_name.is_empty() {
            continue;
        }
        let ctor_span = Span::from_source(file, source, start, start + trimmed.len());
        if let (Some(open_b), Some(close_b)) = (rest.find('{'), rest.rfind('}'))
            && open_b < close_b
        {
            let fields_str = &rest[open_b + 1..close_b];
            let fields_off = rest_off + open_b + 1;
            let fields = parse_record_fields(file, source, fields_off, fields_str, bag);
            ctors.push(ConstructorDecl {
                name: ctor_name.to_owned(),
                visibility: vis,
                span: ctor_span,
                fields,
                payload_type_refs: Vec::new(),
            });
        } else {
            let after_name = &rest[ctor_name.len()..];
            let payload_type_refs =
                extract_type_refs(file, source, rest_off + ctor_name.len(), after_name);
            ctors.push(ConstructorDecl {
                name: ctor_name.to_owned(),
                visibility: vis,
                span: ctor_span,
                fields: Vec::new(),
                payload_type_refs,
            });
        }
    }
    ctors
}

fn split_top_level_pipes(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut brace_depth = 0usize;
    let mut start = 0usize;
    for (idx, ch) in s.char_indices() {
        match ch {
            '{' | '(' | '[' => brace_depth += 1,
            '}' | ')' | ']' => brace_depth = brace_depth.saturating_sub(1),
            '|' if brace_depth == 0 => {
                parts.push(&s[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    parts.push(&s[start..]);
    parts
}

fn parse_record_fields(
    file: &str,
    source: &str,
    fields_off: usize,
    fields_str: &str,
    bag: &mut DiagnosticBag,
) -> Vec<FieldDecl> {
    let mut fields = Vec::new();
    let mut local_off = 0usize;
    for chunk in fields_str.split(',') {
        let chunk_start = fields_off + local_off;
        local_off += chunk.len() + 1;
        let lead_ws = chunk.len() - chunk.trim_start().len();
        let trimmed = chunk.trim();
        if trimmed.is_empty() {
            continue;
        }
        let start = chunk_start + lead_ws;
        let Some((vis, rest_off, rest)) =
            split_visibility_prefix(file, source, start, trimmed, bag)
        else {
            continue;
        };
        let Some(colon_pos) = rest.find("::") else {
            continue;
        };
        let field_name = rest[..colon_pos].trim();
        if field_name.is_empty() {
            continue;
        }
        let ty_str = &rest[colon_pos + 2..];
        let type_refs = extract_type_refs(file, source, rest_off + colon_pos + 2, ty_str);
        fields.push(FieldDecl {
            name: field_name.to_owned(),
            visibility: vis,
            span: Span::from_source(file, source, start, start + trimmed.len()),
            type_refs,
        });
    }
    fields
}

fn extract_type_refs(file: &str, source: &str, base_off: usize, expr: &str) -> Vec<TypeRef> {
    let mut refs = Vec::new();
    let bytes = expr.as_bytes();
    let mut idx = 0usize;

    while idx < bytes.len() {
        if bytes[idx].is_ascii_alphabetic() || bytes[idx] == b'_' {
            let tok_start = idx;
            while idx < bytes.len() && is_path_char(bytes[idx]) {
                idx += 1;
            }
            let token = &expr[tok_start..idx];
            if let Some(last_sep) = token.rfind("::") {
                let mod_part = &token[..last_sep];
                let sym = &token[last_sep + 2..];
                if let Ok(path) = ModulePath::parse(mod_part)
                    && sym.starts_with(|c: char| c.is_ascii_uppercase())
                {
                    refs.push(TypeRef {
                        module: Some(path),
                        name: sym.to_owned(),
                        span: Span::from_source(file, source, base_off + tok_start, base_off + idx),
                    });
                }
            } else if token.starts_with(|c: char| c.is_ascii_uppercase()) {
                refs.push(TypeRef {
                    module: None,
                    name: token.to_owned(),
                    span: Span::from_source(file, source, base_off + tok_start, base_off + idx),
                });
            }
        } else {
            idx += 1;
        }
    }
    refs
}

fn extract_accesses_from_line(
    file: &str,
    source: &str,
    base_off: usize,
    line: &str,
    out: &mut Vec<SymbolAccess>,
) {
    let bytes = line.as_bytes();
    let mut in_str = false;
    let mut escaped = false;
    let mut idx = 0usize;

    while idx < bytes.len() {
        let b = bytes[idx];
        if in_str {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_str = false;
            }
            idx += 1;
            continue;
        }
        if b == b'"' {
            in_str = true;
            idx += 1;
            continue;
        }

        if b.is_ascii_alphabetic() || b == b'_' {
            let tok_start = idx;
            while idx < bytes.len() && is_path_char(bytes[idx]) {
                idx += 1;
            }
            let token = &line[tok_start..idx];
            let after = &line[idx..];
            let trimmed_after = after.trim_start();

            // Check for record constructor literal `Ctor { f = ..., ... }`
            let (ctor, fields, end_idx) = if trimmed_after.starts_with('{')
                && token
                    .split("::")
                    .last()
                    .is_some_and(|s| s.starts_with(|c: char| c.is_ascii_uppercase()))
            {
                let brace_offset = idx + (after.len() - trimmed_after.len());
                if let Some(close_rel) = find_matching_brace(&line[brace_offset..]) {
                    let body = &line[brace_offset + 1..brace_offset + close_rel];
                    let body_off = base_off + brace_offset + 1;
                    let parsed_fields = parse_record_literal_fields(file, source, body_off, body);
                    let ctor_name = token.split("::").last().map(str::to_owned);
                    (ctor_name, parsed_fields, brace_offset + close_rel + 1)
                } else {
                    (None, Vec::new(), idx)
                }
            } else {
                (None, Vec::new(), idx)
            };

            if let Some(last_sep) = token.rfind("::") {
                let mod_part = &token[..last_sep];
                let sym = &token[last_sep + 2..];
                if let Ok(path) = ModulePath::parse(mod_part)
                    && !sym.is_empty()
                {
                    out.push(SymbolAccess {
                        target_module: Some(path),
                        symbol: sym.to_owned(),
                        constructor: ctor,
                        fields,
                        span: Span::from_source(
                            file,
                            source,
                            base_off + tok_start,
                            base_off + end_idx,
                        ),
                    });
                }
            } else if ctor.is_some() {
                out.push(SymbolAccess {
                    target_module: None,
                    symbol: token.to_owned(),
                    constructor: ctor,
                    fields,
                    span: Span::from_source(file, source, base_off + tok_start, base_off + end_idx),
                });
            }
            idx = end_idx;
        } else {
            idx += 1;
        }
    }
}

fn find_matching_brace(s: &str) -> Option<usize> {
    let mut depth = 0usize;
    let mut in_str = false;
    let mut escaped = false;
    for (idx, ch) in s.char_indices() {
        if in_str {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(idx);
                }
            }
            _ => {}
        }
    }
    None
}

fn parse_record_literal_fields(
    file: &str,
    source: &str,
    base_off: usize,
    body: &str,
) -> Vec<(String, Span)> {
    let mut fields = Vec::new();
    let mut local_off = 0usize;
    for chunk in body.split(',') {
        let chunk_start = base_off + local_off;
        local_off += chunk.len() + 1;
        let Some(eq_pos) = chunk.find('=') else {
            continue;
        };
        let lhs = &chunk[..eq_pos];
        let lead_ws = lhs.len() - lhs.trim_start().len();
        let name = lhs.trim();
        if is_valid_module_segment(name) {
            let start = chunk_start + lead_ws;
            let end = start + name.len();
            fields.push((name.to_owned(), Span::from_source(file, source, start, end)));
        }
    }
    fields
}

fn is_path_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b':'
}
