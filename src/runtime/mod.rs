//! Independent pure-Rust runtime foundation for `emet` (ADR 0007).
//!
//! Provides:
//! - [`os`]: libc-free Linux direct syscalls (`x86_64`/`aarch64`), Darwin `libSystem` ABI, and `SigNote`.
//! - [`dns`]: `/etc/hosts` + `/etc/resolv.conf` + EDNS0 `1232` + UDP->TCP fallback DNS resolver.
//! - [`crypto`]: pure-Rust SHA-256, HMAC, HKDF, X25519, AEAD, ECDSA P-256, and RSA verification.
//! - [`x509`]: pure-Rust X.509 path and SAN-only hostname verification.
//! - [`tls`]: pure-Rust TLS 1.2 and TLS 1.3 protocol state machine.

pub mod crypto;
pub mod dns;
pub mod os;
pub mod tls;
pub mod x509;

use std::collections::{BTreeMap, VecDeque};
use std::ffi::OsString;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticCode, Span};
use crate::eval::{HostEffectHandler, Value};
use crate::numeric::{BigInt, BigNat};

const MAX_SYMLINK_HOPS: usize = 40;

/// Resolves `rel` inside `canon_root`, following symlinks component-by-component
/// (including dangling symlinks) and ensuring the resolved path stays within `canon_root`.
pub(crate) fn resolve_contained_path(canon_root: &Path, rel: &Path) -> Result<PathBuf, String> {
    if rel.is_absolute() {
        return Err("absolute paths are disallowed inside host sandbox".to_owned());
    }
    let mut pending: VecDeque<OsString> = VecDeque::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(c) => pending.push_back(c.to_os_string()),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err("path traversal is disallowed inside host sandbox".to_owned());
            }
        }
    }

    let mut cur = canon_root.to_path_buf();
    let mut hops = 0usize;
    let mut saw_missing = false;

    while let Some(seg) = pending.pop_front() {
        if seg == "." {
            continue;
        }
        if seg == ".." {
            if saw_missing {
                return Err("path traversal across missing directory is disallowed".to_owned());
            }
            if !cur.pop() {
                return Err("symlink escapes host sandbox root".to_owned());
            }
            continue;
        }

        cur.push(&seg);
        if saw_missing {
            continue;
        }
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    hops += 1;
                    if hops > MAX_SYMLINK_HOPS {
                        return Err(
                            "too many levels of symbolic links inside host sandbox".to_owned()
                        );
                    }
                    let target = fs::read_link(&cur)
                        .map_err(|e| format!("failed to read symlink `{}`: {e}", cur.display()))?;
                    let mut target_segs: VecDeque<OsString> = VecDeque::new();
                    if target.is_absolute() {
                        cur = PathBuf::new();
                        for comp in target.components() {
                            match comp {
                                Component::Prefix(p) => cur.push(p.as_os_str()),
                                Component::RootDir => cur.push(Component::RootDir.as_os_str()),
                                Component::CurDir => {}
                                Component::ParentDir => {
                                    target_segs.push_back(OsString::from(".."));
                                }
                                Component::Normal(c) => target_segs.push_back(c.to_os_string()),
                            }
                        }
                    } else {
                        cur.pop();
                        for comp in target.components() {
                            match comp {
                                Component::CurDir => {}
                                Component::ParentDir => {
                                    target_segs.push_back(OsString::from(".."));
                                }
                                Component::Normal(c) => target_segs.push_back(c.to_os_string()),
                                Component::RootDir | Component::Prefix(_) => {
                                    return Err("invalid relative symlink target".to_owned());
                                }
                            }
                        }
                    }
                    while let Some(front) = target_segs.pop_back() {
                        pending.push_front(front);
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                saw_missing = true;
            }
            Err(e) => {
                return Err(format!("failed to inspect `{}`: {e}", cur.display()));
            }
        }
    }

    if !cur.starts_with(canon_root) {
        return Err(format!(
            "resolved path `{}` escapes containment root `{}`",
            cur.display(),
            canon_root.display()
        ));
    }

    // Verify longest existing ancestor also canonicalizes inside `canon_root`.
    for ancestor in cur.ancestors() {
        if ancestor.exists() {
            let canon_anc = fs::canonicalize(ancestor)
                .map_err(|e| format!("failed to canonicalize `{}`: {e}", ancestor.display()))?;
            if !canon_anc.starts_with(canon_root) {
                return Err(format!(
                    "resolved ancestor `{}` escapes containment root `{}`",
                    canon_anc.display(),
                    canon_root.display()
                ));
            }
            break;
        }
    }

    Ok(cur)
}

/// Runtime [`HostEffectHandler`] backed by `emet`'s pure-Rust OS, DNS, and TLS layers.
pub struct RuntimeHostHandler {
    sandbox_root: Option<PathBuf>,
    canonical_sandbox_root: Option<PathBuf>,
    env_overrides: Mutex<BTreeMap<String, String>>,
    resolver: dns::DnsResolver,
}

impl Default for RuntimeHostHandler {
    fn default() -> Self {
        Self::new()
    }
}

impl RuntimeHostHandler {
    /// Creates an unsandboxed runtime host handler using system DNS configuration.
    #[must_use]
    pub fn new() -> Self {
        Self {
            sandbox_root: None,
            canonical_sandbox_root: None,
            env_overrides: Mutex::new(BTreeMap::new()),
            resolver: dns::DnsResolver::system(),
        }
    }

    /// Creates a runtime host handler confined to `root` for file, directory, and path effects.
    #[must_use]
    pub fn with_sandbox_root(root: PathBuf) -> Self {
        let canonical_sandbox_root = fs::canonicalize(&root).ok();
        Self {
            sandbox_root: Some(root),
            canonical_sandbox_root,
            env_overrides: Mutex::new(BTreeMap::new()),
            resolver: dns::DnsResolver::system(),
        }
    }

    fn effective_canonical_root(&self) -> Result<Option<PathBuf>, Box<Diagnostic>> {
        let Some(root) = &self.sandbox_root else {
            return Ok(None);
        };
        if let Some(canon) = &self.canonical_sandbox_root {
            return Ok(Some(canon.clone()));
        }
        fs::canonicalize(root)
            .map(Some)
            .map_err(|e| Box::new(host_err(format!("invalid sandbox root: {e}"))))
    }

    fn resolve_path(&self, raw: &str) -> Result<PathBuf, Box<Diagnostic>> {
        let Some(canon_root) = self.effective_canonical_root()? else {
            return Ok(PathBuf::from(raw));
        };
        resolve_contained_path(&canon_root, Path::new(raw)).map_err(|msg| Box::new(host_err(msg)))
    }
}

fn host_err(msg: impl Into<String>) -> Diagnostic {
    Diagnostic::error(
        DiagnosticCode::from_static("E04001"),
        Span::new("<runtime-host>", 1, 1, ByteRange::new(0, 0)),
        msg,
    )
}

fn make_maybe(val: Option<Value>) -> Value {
    match val {
        Some(v) => Value::Data {
            type_name: "Maybe".to_owned(),
            ctor_name: "Just".to_owned(),
            fields: vec![v],
            field_names: None,
        },
        None => Value::Data {
            type_name: "Maybe".to_owned(),
            ctor_name: "Nothing".to_owned(),
            fields: Vec::new(),
            field_names: None,
        },
    }
}

fn value_to_bytes(val: &Value) -> Result<Vec<u8>, Box<Diagnostic>> {
    let Value::Data {
        type_name, fields, ..
    } = val
    else {
        return Err(Box::new(host_err("expected Bytes value")));
    };
    if type_name != "Bytes" || fields.len() != 1 {
        return Err(Box::new(host_err("expected Bytes value")));
    }
    let Value::List(elems) = &fields[0] else {
        return Err(Box::new(host_err("corrupt Bytes payload")));
    };
    let mut out = Vec::with_capacity(elems.len());
    for elem in elems {
        let byte = match elem {
            Value::Nat(n) => n
                .to_u64()
                .and_then(|v| u8::try_from(v).ok())
                .ok_or_else(|| Box::new(host_err("byte out of 0..255 range")))?,
            _ => return Err(Box::new(host_err("expected Nat in Bytes"))),
        };
        out.push(byte);
    }
    Ok(out)
}

fn bytes_to_value(bytes: &[u8]) -> Value {
    Value::Data {
        type_name: "Bytes".to_owned(),
        ctor_name: "Bytes".to_owned(),
        fields: vec![Value::List(
            bytes
                .iter()
                .map(|&b| Value::Nat(BigNat::from_u64(u64::from(b))))
                .collect(),
        )],
        field_names: None,
    }
}

fn value_to_i64(val: &Value) -> Result<i64, Box<Diagnostic>> {
    match val {
        Value::Nat(n) => n
            .to_u64()
            .and_then(|v| i64::try_from(v).ok())
            .ok_or_else(|| Box::new(host_err("integer out of range"))),
        Value::Int(i) => {
            let mag = i
                .magnitude()
                .to_u64()
                .and_then(|v| i64::try_from(v).ok())
                .ok_or_else(|| Box::new(host_err("integer out of range")))?;
            Ok(if i.is_neg() { -mag } else { mag })
        }
        _ => Err(Box::new(host_err("expected integer value"))),
    }
}

impl HostEffectHandler for RuntimeHostHandler {
    fn handle_host_effect(
        &self,
        effect: &str,
        op: &str,
        args: &[Value],
    ) -> Result<Value, Diagnostic> {
        match (effect, op, args) {
            ("File", "read", [Value::String(path)]) => {
                let p = self.resolve_path(path).map_err(|d| *d)?;
                let content = fs::read_to_string(&p).map_err(|e| host_err(e.to_string()))?;
                Ok(Value::String(content))
            }
            ("File", "write", [Value::String(path), Value::String(body)]) => {
                let p = self.resolve_path(path).map_err(|d| *d)?;
                if let Some(parent) = p.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                fs::write(&p, body).map_err(|e| host_err(e.to_string()))?;
                Ok(Value::Unit)
            }
            ("File", "exists", [Value::String(path)]) => {
                let p = self.resolve_path(path).map_err(|d| *d)?;
                Ok(Value::Bool(p.is_file()))
            }
            ("File", "remove", [Value::String(path)]) => {
                let p = self.resolve_path(path).map_err(|d| *d)?;
                fs::remove_file(&p).map_err(|e| host_err(e.to_string()))?;
                Ok(Value::Unit)
            }
            ("File", "readBytes", [Value::String(path)]) => {
                let p = self.resolve_path(path).map_err(|d| *d)?;
                let data = fs::read(&p).map_err(|e| host_err(e.to_string()))?;
                Ok(bytes_to_value(&data))
            }
            ("File", "writeBytes", [Value::String(path), bytes_val]) => {
                let p = self.resolve_path(path).map_err(|d| *d)?;
                let data = value_to_bytes(bytes_val).map_err(|d| *d)?;
                if let Some(parent) = p.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                fs::write(&p, &data).map_err(|e| host_err(e.to_string()))?;
                Ok(Value::Unit)
            }
            ("Dir", "listDir", [Value::String(path)]) => {
                let p = self.resolve_path(path).map_err(|d| *d)?;
                let mut entries = Vec::new();
                for entry in fs::read_dir(&p).map_err(|e| host_err(e.to_string()))? {
                    let e = entry.map_err(|e| host_err(e.to_string()))?;
                    entries.push(Value::String(e.file_name().to_string_lossy().into_owned()));
                }
                Ok(Value::List(entries))
            }
            ("Dir", "createDir", [Value::String(path)]) => {
                let p = self.resolve_path(path).map_err(|d| *d)?;
                fs::create_dir_all(&p).map_err(|e| host_err(e.to_string()))?;
                Ok(Value::Unit)
            }
            ("Dir", "currentDir", [Value::Unit]) => {
                let p = match self.effective_canonical_root().map_err(|d| *d)? {
                    Some(root) => root,
                    None => std::env::current_dir().map_err(|e| host_err(e.to_string()))?,
                };
                Ok(Value::String(p.to_string_lossy().into_owned()))
            }
            ("Dir", "removeDir", [Value::String(path)]) => {
                let p = self.resolve_path(path).map_err(|d| *d)?;
                fs::remove_dir_all(&p).map_err(|e| host_err(e.to_string()))?;
                Ok(Value::Unit)
            }
            ("Path", "canonicalize", [Value::String(path)]) => {
                let p = self.resolve_path(path).map_err(|d| *d)?;
                let canon = fs::canonicalize(&p).map_err(|e| host_err(e.to_string()))?;
                if let Some(canon_root) = self.effective_canonical_root().map_err(|d| *d)?
                    && !canon.starts_with(&canon_root)
                {
                    return Err(host_err("canonicalized path escapes host sandbox root"));
                }
                Ok(Value::String(canon.to_string_lossy().into_owned()))
            }
            ("Path", "pathExists", [Value::String(path)]) => {
                let p = self.resolve_path(path).map_err(|d| *d)?;
                Ok(Value::Bool(p.exists()))
            }
            ("Env", "lookupEnv", [Value::String(key)]) => {
                let guard = self
                    .env_overrides
                    .lock()
                    .map_err(|_| host_err("env lock"))?;
                let val = guard
                    .get(key)
                    .cloned()
                    .or_else(|| std::env::var(key).ok())
                    .map(Value::String);
                Ok(make_maybe(val))
            }
            ("Env", "setEnv", [Value::String(key), Value::String(val)]) => {
                let mut guard = self
                    .env_overrides
                    .lock()
                    .map_err(|_| host_err("env lock"))?;
                guard.insert(key.clone(), val.clone());
                Ok(Value::Unit)
            }
            ("Env", "getArgs", [Value::Unit]) => {
                Ok(Value::List(std::env::args().map(Value::String).collect()))
            }
            ("Time", "unixSecs", [Value::Unit]) | ("Clock", "now", [Value::Unit]) => {
                let secs = os::wall_time_secs().map_err(|e| host_err(e.to_string()))?;
                Ok(Value::Int(BigInt::from_i64(secs)))
            }
            ("Time", "monotonicNanos", [Value::Unit]) => {
                let ns = os::monotonic_nanos().map_err(|e| host_err(e.to_string()))?;
                Ok(Value::Int(BigInt::from_i64(ns as i64)))
            }
            ("Time", "sleepMs", [ms_val]) | ("Timeout", "afterMs", [ms_val]) => {
                let ms = value_to_i64(ms_val).map_err(|d| *d)?.max(0) as u64;
                os::sleep_ms(ms).map_err(|e| host_err(e.to_string()))?;
                Ok(Value::Unit)
            }
            ("Net", "resolve", [Value::String(host)]) => {
                let ips = self
                    .resolver
                    .resolve(host)
                    .map_err(|e| host_err(e.to_string()))?;
                Ok(Value::List(
                    ips.into_iter()
                        .map(|ip| Value::String(ip.to_string()))
                        .collect(),
                ))
            }
            ("Process", "run", [Value::String(cmd), Value::List(cmd_args)]) => {
                if self.sandbox_root.is_some() {
                    return Err(host_err("Process.run is disallowed inside host sandbox"));
                }
                let mut str_args = Vec::with_capacity(cmd_args.len());
                for a in cmd_args {
                    let Value::String(s) = a else {
                        return Err(host_err("Process.run expects List String arguments"));
                    };
                    str_args.push(s.clone());
                }
                let status = Command::new(cmd)
                    .args(&str_args)
                    .status()
                    .map_err(|e| host_err(e.to_string()))?;
                Ok(Value::Int(BigInt::from_i64(i64::from(
                    status.code().unwrap_or(-1),
                ))))
            }
            ("Console", "print", [Value::String(msg)]) => {
                println!("{msg}");
                Ok(Value::Unit)
            }
            _ => Err(host_err(format!("unsupported host effect `{effect}.{op}`"))),
        }
    }
}
