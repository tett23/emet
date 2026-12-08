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

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticCode, Span};
use crate::eval::{HostEffectHandler, Value};
use crate::numeric::{BigInt, BigNat};

/// Runtime [`HostEffectHandler`] backed by `emet`'s pure-Rust OS, DNS, and TLS layers.
pub struct RuntimeHostHandler {
    sandbox_root: Option<PathBuf>,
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
            env_overrides: Mutex::new(BTreeMap::new()),
            resolver: dns::DnsResolver::system(),
        }
    }

    /// Creates a runtime host handler confined to `root` for file, directory, and path effects.
    #[must_use]
    pub fn with_sandbox_root(root: PathBuf) -> Self {
        Self {
            sandbox_root: Some(root),
            env_overrides: Mutex::new(BTreeMap::new()),
            resolver: dns::DnsResolver::system(),
        }
    }

    fn resolve_path(&self, raw: &str) -> Result<PathBuf, Box<Diagnostic>> {
        let Some(root) = &self.sandbox_root else {
            return Ok(PathBuf::from(raw));
        };
        let rel = Path::new(raw);
        if rel.is_absolute() {
            return Err(Box::new(host_err(
                "absolute paths are disallowed inside host sandbox",
            )));
        }
        let mut clean = PathBuf::new();
        for comp in rel.components() {
            match comp {
                Component::Normal(c) => clean.push(c),
                Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(Box::new(host_err(
                        "path traversal is disallowed inside host sandbox",
                    )));
                }
            }
        }
        Ok(root.join(clean))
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
                let p = match &self.sandbox_root {
                    Some(root) => root.clone(),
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
