//! Virtual File System (`SourceProvider`) abstraction for disk-backed and
//! in-memory project loading (ADR 0024).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Strips Windows verbatim prefixes (`\\?\` and `\\?\UNC\`) and normalizes
/// path separators to `/`.
#[must_use]
pub fn normalize_windows_path_str(raw: &str) -> String {
    if let Some(rest) = raw
        .strip_prefix(r"\\?\")
        .or_else(|| raw.strip_prefix("//?/"))
    {
        let bytes = rest.as_bytes();
        if bytes.len() >= 4
            && bytes[..3].eq_ignore_ascii_case(b"UNC")
            && matches!(bytes[3], b'\\' | b'/')
        {
            return format!("//{}", rest[4..].replace('\\', "/"));
        }
        return rest.replace('\\', "/");
    }
    raw.replace('\\', "/")
}

/// Returns `true` when `path_str` begins with a Windows drive prefix such as `C:`.
#[must_use]
pub fn has_windows_drive_prefix(path_str: &str) -> bool {
    let bytes = path_str.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// Normalizes a filesystem [`Path`] by stripping Windows verbatim prefixes and
/// unifying separators to `/` on Windows (or whenever a verbatim prefix is present).
#[must_use]
pub fn normalize_fs_path(path: &Path) -> PathBuf {
    let Some(raw) = path.to_str() else {
        return path.to_path_buf();
    };
    if cfg!(windows) || raw.starts_with(r"\\?\") || raw.starts_with("//?/") {
        PathBuf::from(normalize_windows_path_str(raw))
    } else {
        path.to_path_buf()
    }
}

/// Canonicalizes `path` with `std::fs::canonicalize` and normalizes any Windows
/// verbatim prefix and separator to `/`.
pub fn canonicalize_normalized(path: &Path) -> Result<PathBuf, String> {
    let canon = fs::canonicalize(path)
        .map_err(|e| format!("failed to canonicalize `{}`: {e}", path.display()))?;
    Ok(normalize_fs_path(&canon))
}

/// Formats `path` as a `/`-delimited string without Windows verbatim prefixes.
#[must_use]
pub fn display_path_slashes(path: &Path) -> String {
    normalize_windows_path_str(&path.to_string_lossy())
}

/// Abstract source-file provider decoupling manifest, module, type-check, lint,
/// compiler, and IDE passes from direct `std::fs` calls.
pub trait SourceProvider: Send + Sync {
    /// Reads a UTF-8 source or manifest file at `path`.
    fn read_file(&self, path: &Path) -> Result<String, String>;

    /// Returns `true` if a file or directory exists at `path`.
    fn exists(&self, path: &Path) -> bool;

    /// Returns `true` if a regular file exists at `path`.
    fn is_file(&self, path: &Path) -> bool;

    /// Returns `true` if a directory exists at `path`.
    fn is_dir(&self, path: &Path) -> bool;

    /// Returns sorted immediate child entry names inside directory `dir`.
    fn read_dir_names(&self, dir: &Path) -> Result<Vec<String>, String>;

    /// Normalizes or canonicalizes `path` within the provider's namespace.
    fn canonicalize(&self, path: &Path) -> Result<PathBuf, String>;

    /// Resolves `rel` inside `root`, rejecting absolute paths, `..` traversal,
    /// and symlinks escaping `root`.
    fn resolve_contained(&self, root: &Path, rel: &Path) -> Result<PathBuf, String>;

    /// Joins `rel` onto `base` using this provider's path separator conventions.
    #[must_use]
    fn join(&self, base: &Path, rel: &Path) -> PathBuf {
        base.join(rel)
    }
}

/// Real filesystem [`SourceProvider`] backed by `std::fs`, optionally confined
/// to a canonicalized sandbox root.
#[derive(Debug, Clone, Default)]
pub struct OsSourceProvider {
    sandbox_root: Option<PathBuf>,
}

impl OsSourceProvider {
    /// Creates an unrestricted OS filesystem provider for standard CLI use.
    #[must_use]
    pub const fn new() -> Self {
        Self { sandbox_root: None }
    }

    /// Creates an OS filesystem provider confined to `root`.
    pub fn with_root(root: PathBuf) -> Result<Self, String> {
        let canon = canonicalize_normalized(&root)?;
        Ok(Self {
            sandbox_root: Some(canon),
        })
    }

    fn resolve_os_path(&self, path: &Path) -> Result<PathBuf, String> {
        let Some(root) = &self.sandbox_root else {
            return Ok(normalize_fs_path(path));
        };
        if path.is_absolute() {
            for ancestor in path.ancestors() {
                if ancestor.exists() {
                    let canon_anc = canonicalize_normalized(ancestor)?;
                    if !canon_anc.starts_with(root) {
                        return Err(format!(
                            "path `{}` escapes sandbox root `{}`",
                            path.display(),
                            root.display()
                        ));
                    }
                    let suffix = path.strip_prefix(ancestor).unwrap_or(Path::new(""));
                    return Ok(normalize_fs_path(&canon_anc.join(suffix)));
                }
            }
            return Err(format!(
                "path `{}` has no existing ancestor inside sandbox root `{}`",
                path.display(),
                root.display()
            ));
        }
        crate::runtime::resolve_contained_path(root, path)
    }
}

impl SourceProvider for OsSourceProvider {
    fn read_file(&self, path: &Path) -> Result<String, String> {
        let resolved = self.resolve_os_path(path)?;
        fs::read_to_string(&resolved)
            .map_err(|e| format!("failed to read `{}`: {e}", resolved.display()))
    }

    fn exists(&self, path: &Path) -> bool {
        self.resolve_os_path(path).is_ok_and(|p| p.exists())
    }

    fn is_file(&self, path: &Path) -> bool {
        self.resolve_os_path(path).is_ok_and(|p| p.is_file())
    }

    fn is_dir(&self, path: &Path) -> bool {
        self.resolve_os_path(path).is_ok_and(|p| p.is_dir())
    }

    fn read_dir_names(&self, dir: &Path) -> Result<Vec<String>, String> {
        let resolved = self.resolve_os_path(dir)?;
        let entries = fs::read_dir(&resolved)
            .map_err(|e| format!("failed to read directory `{}`: {e}", resolved.display()))?;
        let mut names = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| format!("failed to read directory entry: {e}"))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            names.push(name);
        }
        names.sort();
        Ok(names)
    }

    fn canonicalize(&self, path: &Path) -> Result<PathBuf, String> {
        let resolved = self.resolve_os_path(path)?;
        let canon = canonicalize_normalized(&resolved)?;
        if let Some(root) = &self.sandbox_root
            && !canon.starts_with(root)
        {
            return Err(format!(
                "path `{}` escapes sandbox root `{}`",
                canon.display(),
                root.display()
            ));
        }
        Ok(canon)
    }

    fn resolve_contained(&self, root: &Path, rel: &Path) -> Result<PathBuf, String> {
        let canon_root = self.canonicalize(root)?;
        crate::runtime::resolve_contained_path(&canon_root, rel).map(|p| normalize_fs_path(&p))
    }

    fn join(&self, base: &Path, rel: &Path) -> PathBuf {
        normalize_fs_path(&base.join(rel))
    }
}

/// Pure in-memory [`SourceProvider`] backed by a deterministic `BTreeMap` of
/// normalized relative `/`-delimited paths.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemorySourceProvider {
    files: BTreeMap<String, String>,
}

impl MemorySourceProvider {
    /// Creates an empty in-memory source provider.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Builds a [`MemorySourceProvider`] from a map of relative paths to file contents.
    pub fn from_files(files: BTreeMap<String, String>) -> Result<Self, String> {
        let mut provider = Self::new();
        for (path, content) in files {
            provider.insert(path, content)?;
        }
        Ok(provider)
    }

    /// Builder-style insertion of a normalized relative file path.
    ///
    /// Panics if `path` violates containment rules (absolute path, `..`, or `\`).
    #[must_use]
    pub fn with_file(mut self, path: impl AsRef<Path>, content: impl Into<String>) -> Self {
        self.insert(path, content)
            .expect("invalid relative path in MemorySourceProvider::with_file");
        self
    }

    /// Inserts or replaces a file at normalized relative `path`.
    pub fn insert(
        &mut self,
        path: impl AsRef<Path>,
        content: impl Into<String>,
    ) -> Result<(), String> {
        let key = normalize_mem_relative(path.as_ref(), false)?;
        if key.is_empty() {
            return Err("file path cannot be empty".to_owned());
        }
        self.files.insert(key, content.into());
        Ok(())
    }

    /// Removes a file at normalized relative `path` if present.
    pub fn remove(&mut self, path: impl AsRef<Path>) -> Option<String> {
        let key = normalize_mem_relative(path.as_ref(), false).ok()?;
        self.files.remove(&key)
    }

    /// Returns the underlying normalized relative path map.
    #[must_use]
    pub const fn files(&self) -> &BTreeMap<String, String> {
        &self.files
    }
}

impl SourceProvider for MemorySourceProvider {
    fn read_file(&self, path: &Path) -> Result<String, String> {
        let key = normalize_mem_relative(path, false)?;
        self.files
            .get(&key)
            .cloned()
            .ok_or_else(|| format!("virtual file `{key}` does not exist"))
    }

    fn exists(&self, path: &Path) -> bool {
        self.is_file(path) || self.is_dir(path)
    }

    fn is_file(&self, path: &Path) -> bool {
        let Ok(key) = normalize_mem_relative(path, false) else {
            return false;
        };
        !key.is_empty() && self.files.contains_key(&key)
    }

    fn is_dir(&self, path: &Path) -> bool {
        let Ok(key) = normalize_mem_relative(path, false) else {
            return false;
        };
        if key.is_empty() {
            return true;
        }
        if self.files.contains_key(&key) {
            return false;
        }
        let prefix = format!("{key}/");
        self.files.keys().any(|k| k.starts_with(&prefix))
    }

    fn read_dir_names(&self, dir: &Path) -> Result<Vec<String>, String> {
        let key = normalize_mem_relative(dir, false)?;
        if !key.is_empty() && self.files.contains_key(&key) {
            return Err(format!("`{key}` is a file, not a directory"));
        }
        let prefix = if key.is_empty() {
            String::new()
        } else {
            format!("{key}/")
        };
        let mut names = BTreeSet::new();
        for file_key in self.files.keys() {
            if let Some(rest) = file_key.strip_prefix(&prefix)
                && let Some(first_seg) = rest.split('/').next()
                && !first_seg.is_empty()
            {
                names.insert(first_seg.to_owned());
            }
        }
        if !key.is_empty() && names.is_empty() {
            return Err(format!("virtual directory `{key}` does not exist"));
        }
        Ok(names.into_iter().collect())
    }

    fn canonicalize(&self, path: &Path) -> Result<PathBuf, String> {
        let key = normalize_mem_relative(path, true)?;
        Ok(PathBuf::from(key))
    }

    fn resolve_contained(&self, root: &Path, rel: &Path) -> Result<PathBuf, String> {
        let root_key = normalize_mem_relative(root, true)?;
        let rel_key = normalize_mem_relative(rel, false)?;
        if rel_key.is_empty() {
            return Ok(PathBuf::from(root_key));
        }
        if root_key.is_empty() {
            Ok(PathBuf::from(rel_key))
        } else {
            Ok(PathBuf::from(format!("{root_key}/{rel_key}")))
        }
    }

    fn join(&self, base: &Path, rel: &Path) -> PathBuf {
        let rel_str = rel.to_string_lossy();
        if rel.is_absolute() || rel_str.starts_with('/') {
            return rel.to_path_buf();
        }
        let base_str = base.to_string_lossy();
        let base_trimmed = base_str.trim_end_matches('/');
        if base_trimmed.is_empty() {
            return rel.to_path_buf();
        }
        if rel_str.is_empty() {
            return base.to_path_buf();
        }
        PathBuf::from(format!("{base_trimmed}/{rel_str}"))
    }
}

pub(crate) fn normalize_mem_relative(
    path: &Path,
    allow_contained_parent: bool,
) -> Result<String, String> {
    let raw = path.to_string_lossy();
    if raw.contains('\0') {
        return Err("NUL byte is disallowed in virtual path".to_owned());
    }
    if raw.contains('\\') {
        return Err(format!("backslash is disallowed in virtual path `{raw}`"));
    }

    let mut segs: Vec<String> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg
                    .to_str()
                    .ok_or_else(|| "non-UTF-8 segment in virtual path".to_owned())?;
                if !s.is_empty() {
                    segs.push(s.to_owned());
                }
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if allow_contained_parent {
                    if segs.pop().is_none() {
                        return Err(format!("path traversal `{raw}` escapes virtual root"));
                    }
                } else {
                    return Err(format!(
                        "path traversal (`..`) is disallowed in virtual path `{raw}`"
                    ));
                }
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(format!(
                    "absolute path `{raw}` is disallowed in virtual provider"
                ));
            }
        }
    }
    Ok(segs.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{EmetManifest, find_manifest_root_with_provider};
    use crate::module::resolve_project_with_provider;

    #[test]
    fn memory_provider_join_uses_forward_slash() {
        let mem = MemorySourceProvider::new()
            .with_file("deps/golem/emet.toml", "[package]\nname = \"golem\"\n")
            .with_file("deps/golem/src/main.emet", "pub main = 1\n");

        let joined = mem.join(Path::new("deps/golem"), Path::new("emet.toml"));
        assert_eq!(joined, PathBuf::from("deps/golem/emet.toml"));
        assert!(!joined.to_string_lossy().contains('\\'));
        assert!(mem.read_file(&joined).is_ok());

        assert_eq!(
            mem.join(Path::new(""), Path::new("emet.toml")),
            PathBuf::from("emet.toml")
        );
        assert_eq!(
            mem.join(Path::new("deps/golem/"), Path::new("src/main.emet")),
            PathBuf::from("deps/golem/src/main.emet")
        );
        assert_eq!(
            mem.join(Path::new("packages/app"), Path::new("../golem")),
            PathBuf::from("packages/app/../golem")
        );
        assert_eq!(
            mem.join(Path::new("deps"), Path::new("/abs")),
            PathBuf::from("/abs")
        );
    }

    #[test]
    fn memory_provider_loads_nested_dependency_manifest_and_relative_imports() {
        let mem = MemorySourceProvider::new()
            .with_file(
                "emet.toml",
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\ngolem = { path = \"deps/golem\" }\n",
            )
            .with_file(
                "src/main.emet",
                "import golem\n\npub main :: Int\nmain = golem.answer\n",
            )
            .with_file(
                "deps/golem/emet.toml",
                "[package]\nname = \"golem\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            )
            .with_file(
                "deps/golem/src/main.emet",
                "import \"./helper.emet\"\n\npub answer :: Int\nanswer = helper.value\n",
            )
            .with_file(
                "deps/golem/src/helper.emet",
                "pub value :: Int\nvalue = 42\n",
            );

        let manifest = EmetManifest::load_with_provider(Path::new("deps/golem"), &mem)
            .expect("load nested dep manifest");
        assert_eq!(manifest.package.name, "golem");

        let found_root =
            find_manifest_root_with_provider(Path::new("deps/golem/src/main.emet"), &mem)
                .expect("find nested manifest root");
        assert_eq!(found_root, PathBuf::from("deps/golem"));

        let res = resolve_project_with_provider(Path::new(""), &mem);
        assert!(
            res.diagnostics.resolve().is_empty(),
            "unexpected diagnostics: {:?}",
            res.diagnostics.resolve()
        );
    }
}
