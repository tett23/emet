//! Loads the files that `emet test` runs, each with the modules it imports (Emet ADR 0145).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, SourceMap, Span};
use crate::embed::imported_eval_module;
use crate::eval::{EvalUnit, HaskellName, ImportedEvalModule};
use crate::haskell_import::CompiledHaskellBundle;
use crate::manifest::find_manifest_root;
use crate::module::{ModuleId, PackageOrigin, ProjectResolution};
use crate::profiler::{TestRunProfile, measure_opt_us};
use crate::syntax::parse_module;
use crate::typesys::{
    check_module_for_lowering,
    check_project_modules_with_provider_overlay_host_options_profile_and_parallel,
};
use crate::vfs::{
    OsSourceProvider, canonicalize_normalized, display_path_slashes, normalize_fs_path,
};

/// A file whose tests run.
pub(super) struct TestFile {
    pub(super) path: PathBuf,
    pub(super) source: String,
    pub(super) unit: Arc<EvalUnit>,
}

/// Loads `files`, leaving out the ones that have errors in themselves or in a module they
/// reach. Files with the nearest `emet.toml` in common are checked together.
pub(super) fn load_test_files(
    files: &[PathBuf],
    sources: &mut SourceMap,
    bag: &mut DiagnosticBag,
    mut profile: Option<&mut TestRunProfile>,
) -> Vec<TestFile> {
    let mut projects: BTreeMap<PathBuf, Vec<usize>> = BTreeMap::new();
    let mut loaded: BTreeMap<usize, TestFile> = BTreeMap::new();
    for (index, file) in files.iter().enumerate() {
        if let Ok(root) = find_manifest_root(file) {
            projects.entry(root).or_default().push(index);
        } else if let Some(test_file) =
            load_standalone_file(file, sources, bag, profile.as_deref_mut())
        {
            loaded.insert(index, test_file);
        }
    }
    let several_projects = projects.len() > 1;
    for (root, indices) in projects {
        let roots: Vec<(usize, &Path)> = indices
            .into_iter()
            .map(|index| (index, files[index].as_path()))
            .collect();
        let prefix = if several_projects {
            path_from_current_dir(&root)
        } else {
            String::new()
        };
        loaded.extend(load_project_files(
            &root,
            &roots,
            &prefix,
            sources,
            bag,
            profile.as_deref_mut(),
        ));
    }
    loaded.into_values().collect()
}

fn load_standalone_file(
    file: &Path,
    sources: &mut SourceMap,
    bag: &mut DiagnosticBag,
    mut profile: Option<&mut TestRunProfile>,
) -> Option<TestFile> {
    let label = display_path_slashes(file);
    let source = match fs::read_to_string(file) {
        Ok(source) => source,
        Err(err) => {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E03006"),
                Span::new(&label, 1, 1, ByteRange::new(0, 0)),
                format!("failed to read `{label}`: {err}"),
            ));
            return None;
        }
    };
    sources.insert(&label, &source);
    let mut file_bag = DiagnosticBag::new();
    if let Some(p) = profile.as_deref_mut() {
        p.parsed_modules += 1;
    }
    let module = measure_opt_us(profile.as_deref_mut().map(|p| &mut p.parse_us), || {
        parse_module(&label, &source, &mut file_bag)
    });
    let class_sites = module.as_ref().map(|module| {
        check_module_for_lowering(
            &label,
            &source,
            module,
            &mut file_bag,
            profile.map(|p| &mut p.typecheck),
        )
    });
    let has_errors = file_bag.has_errors(false);
    bag.extend_bag(file_bag);
    module.filter(|_| !has_errors).map(|module| TestFile {
        path: file.to_path_buf(),
        source,
        unit: Arc::new(EvalUnit::standalone(
            Arc::new(module),
            class_sites.unwrap_or_default(),
        )),
    })
}

/// Checks the modules of the project at `root` that `files` reach, once for all of them.
fn load_project_files(
    root: &Path,
    files: &[(usize, &Path)],
    label_prefix: &str,
    sources: &mut SourceMap,
    bag: &mut DiagnosticBag,
    mut profile: Option<&mut TestRunProfile>,
) -> Vec<(usize, TestFile)> {
    let canonical: Vec<PathBuf> = files
        .iter()
        .map(|(_, file)| canonicalize_normalized(file).unwrap_or_else(|_| normalize_fs_path(file)))
        .collect();
    let checked = check_project_modules_with_provider_overlay_host_options_profile_and_parallel(
        root,
        &BTreeMap::new(),
        &OsSourceProvider::new(),
        &[],
        false,
        None,
        profile.as_deref_mut().map(|p| &mut p.typecheck),
        true,
        &canonical,
    );
    let res = &checked.resolution;
    if let Some(p) = profile {
        p.parsed_modules += res.roots.parsed_modules;
        p.parse_us = p.parse_us.saturating_add(res.roots.parse_us);
    }

    let mut given_labels: BTreeMap<&str, String> = BTreeMap::new();
    for ((_, file), path) in files.iter().zip(&canonical) {
        if let Some(label) = res
            .roots
            .ids
            .get(path)
            .and_then(|id| res.module_files.get(id))
        {
            given_labels.insert(label, display_path_slashes(file));
        }
    }
    let relabel = |label: &str| {
        given_labels
            .get(label)
            .cloned()
            .unwrap_or_else(|| format!("{label_prefix}{label}"))
    };
    for (label, source) in res.sources.iter() {
        sources.insert(relabel(label), source);
    }
    for diagnostic in checked.bag.resolve() {
        bag.push(diagnostic.settled(relabel));
    }
    if checked.bag.has_errors(false) {
        return Vec::new();
    }

    let no_hosts = BTreeSet::new();
    let imported: Arc<[ImportedEvalModule]> = res
        .topological_order
        .iter()
        .flatten()
        .filter(|id| !matches!(id.package, PackageOrigin::Std | PackageOrigin::HsStd))
        .filter_map(|id| {
            let (_, _, module) = checked.parsed.get(id)?;
            Some(imported_eval_module(res, id, module.clone(), &no_hosts))
        })
        .collect();
    let haskell_names = Arc::new(haskell_names(res, &checked.compiled_haskell));
    let class_sites = Arc::new(checked.resolved_class_sites);
    files
        .iter()
        .zip(&canonical)
        .filter_map(|((index, file), path)| {
            let id = res.roots.ids.get(path)?;
            let (_, source, module) = checked.parsed.get(id)?;
            let test_file = TestFile {
                path: file.to_path_buf(),
                source: source.clone(),
                unit: Arc::new(EvalUnit {
                    entry: Arc::new(module.clone()),
                    entry_key: id.to_string(),
                    imported: Arc::clone(&imported),
                    class_sites: Arc::clone(&class_sites),
                    haskell_names: Arc::clone(&haskell_names),
                }),
            };
            Some((*index, test_file))
        })
        .collect()
}

/// The Haskell names that each module can use.
fn haskell_names(
    res: &ProjectResolution,
    compiled: &CompiledHaskellBundle,
) -> BTreeMap<String, BTreeMap<String, HaskellName>> {
    let mut tables: BTreeMap<String, BTreeMap<String, HaskellName>> = BTreeMap::new();
    if compiled.is_empty() {
        return tables;
    }
    let no_hosts = BTreeSet::new();
    for (id, imports) in &res.module_imports {
        for import in imports {
            let Some(target) = res.resolve_import_target(id, import, &no_hosts) else {
                continue;
            };
            for dep in imported_haskell_modules(compiled, &target) {
                let is_qualified = import.relative_path.is_none();
                tables
                    .entry(id.to_string())
                    .or_default()
                    .extend(dep.imported_names(&import.items, is_qualified));
            }
        }
    }
    tables
}

fn imported_haskell_modules<'a>(
    compiled: &'a CompiledHaskellBundle,
    target: &ModuleId,
) -> Vec<&'a crate::haskell_import::CompiledHaskellDep> {
    match &target.package {
        PackageOrigin::Dependency(name) => compiled.resolve_dep_modules(name, &target.segments),
        PackageOrigin::HsStd => compiled
            .hs_std_modules
            .get(&target.segments.join("."))
            .into_iter()
            .collect(),
        _ => Vec::new(),
    }
}

/// The path of `dir` from the current directory, with a slash at its end unless empty.
fn path_from_current_dir(dir: &Path) -> String {
    let current = std::env::current_dir()
        .ok()
        .and_then(|cwd| canonicalize_normalized(&cwd).ok())
        .unwrap_or_default();
    let shared = dir
        .components()
        .zip(current.components())
        .take_while(|(a, b)| a == b)
        .count();
    let mut path: PathBuf = current
        .components()
        .skip(shared)
        .map(|_| Component::ParentDir)
        .chain(dir.components().skip(shared))
        .collect();
    path.push("");
    display_path_slashes(&path)
}
