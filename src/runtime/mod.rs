//! Independent pure-Rust runtime foundation for `emet` (ADR 0007, ADR 0010).
//!
//! Provides:
//! - [`os`]: libc-free Linux direct syscalls (`x86_64`/`aarch64`), Darwin `libSystem` ABI, and `SigNote`.
//! - [`dns`]: `/etc/hosts` + `/etc/resolv.conf` + EDNS0 `1232` + UDP->TCP fallback DNS resolver.
//! - [`crypto`]: pure-Rust SHA-256, HMAC, HKDF, X25519, AEAD, ECDSA P-256, and RSA verification.
//! - [`x509`]: pure-Rust X.509 path and SAN-only hostname verification + macOS `Security.framework`.
//! - [`tls`]: pure-Rust TLS 1.2 and TLS 1.3 protocol state machine.

pub mod crypto;
pub mod dns;
pub mod os;
pub mod tls;
pub mod x509;

use core::net::{IpAddr, SocketAddr};
use std::collections::{BTreeMap, VecDeque};
use std::ffi::OsString;
use std::io::{BufRead, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticCode, Span};
use crate::eval::{HostEffectHandler, Value};
use crate::numeric::{BigInt, BigNat};

const MAX_SYMLINK_HOPS: usize = 40;

#[cfg(target_os = "linux")]
mod platform {
    use std::path::{Path, PathBuf};

    use super::os::linux;

    pub enum SymlinkProbe {
        Symlink,
        Other,
        NotFound,
    }

    pub fn probe_symlink(path: &Path) -> Result<SymlinkProbe, String> {
        match linux::lstat_path(path) {
            Ok(st) if st.is_symlink() => Ok(SymlinkProbe::Symlink),
            Ok(_) => Ok(SymlinkProbe::Other),
            Err(e) if e.errno == linux::ENOENT => Ok(SymlinkProbe::NotFound),
            Err(e) => Err(e.to_string()),
        }
    }

    pub fn read_link(path: &Path) -> Result<PathBuf, String> {
        linux::read_link_path(path).map_err(|e| e.to_string())
    }

    pub fn canonicalize(path: &Path) -> Result<PathBuf, String> {
        linux::canonicalize(path).map_err(|e| e.to_string())
    }

    pub fn path_exists(path: &Path) -> bool {
        linux::path_exists(path)
    }

    pub fn is_file(path: &Path) -> bool {
        linux::is_file(path)
    }

    pub fn read_to_string(path: &Path) -> Result<String, String> {
        linux::read_to_string(path)
    }

    pub fn read_bytes(path: &Path) -> Result<Vec<u8>, String> {
        linux::read_file(path).map_err(|e| e.to_string())
    }

    pub fn write_bytes(path: &Path, data: &[u8]) -> Result<(), String> {
        linux::write_file(path, data).map_err(|e| e.to_string())
    }

    pub fn create_dir_all(path: &Path) -> Result<(), String> {
        linux::create_dir_all(path).map_err(|e| e.to_string())
    }

    pub fn remove_file(path: &Path) -> Result<(), String> {
        linux::remove_file(path).map_err(|e| e.to_string())
    }

    pub fn remove_dir_all(path: &Path) -> Result<(), String> {
        linux::remove_dir_all(path).map_err(|e| e.to_string())
    }

    pub fn read_dir_names(path: &Path) -> Result<Vec<String>, String> {
        linux::read_dir_names(path).map_err(|e| e.to_string())
    }

    pub fn current_dir() -> Result<PathBuf, String> {
        linux::getcwd().map_err(|e| e.to_string())
    }

    pub fn lookup_env(key: &str) -> Option<String> {
        linux::lookup_env(key)
    }

    pub fn get_args() -> Vec<String> {
        linux::get_args()
    }

    pub fn run_process(cmd: &str, args: &[String], quiet_stdout: bool) -> Result<i32, String> {
        linux::run_process_with_stdout(cmd, args, quiet_stdout).map_err(|e| e.to_string())
    }
}

#[cfg(not(target_os = "linux"))]
mod platform {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    pub enum SymlinkProbe {
        Symlink,
        Other,
        NotFound,
    }

    pub fn probe_symlink(path: &Path) -> Result<SymlinkProbe, String> {
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_symlink() => Ok(SymlinkProbe::Symlink),
            Ok(_) => Ok(SymlinkProbe::Other),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(SymlinkProbe::NotFound),
            Err(e) => Err(e.to_string()),
        }
    }

    pub fn read_link(path: &Path) -> Result<PathBuf, String> {
        fs::read_link(path).map_err(|e| e.to_string())
    }

    pub fn canonicalize(path: &Path) -> Result<PathBuf, String> {
        crate::vfs::canonicalize_normalized(path)
    }

    pub fn path_exists(path: &Path) -> bool {
        path.exists()
    }

    pub fn is_file(path: &Path) -> bool {
        path.is_file()
    }

    pub fn read_to_string(path: &Path) -> Result<String, String> {
        fs::read_to_string(path).map_err(|e| e.to_string())
    }

    pub fn read_bytes(path: &Path) -> Result<Vec<u8>, String> {
        fs::read(path).map_err(|e| e.to_string())
    }

    pub fn write_bytes(path: &Path, data: &[u8]) -> Result<(), String> {
        fs::write(path, data).map_err(|e| e.to_string())
    }

    pub fn create_dir_all(path: &Path) -> Result<(), String> {
        fs::create_dir_all(path).map_err(|e| e.to_string())
    }

    pub fn remove_file(path: &Path) -> Result<(), String> {
        fs::remove_file(path).map_err(|e| e.to_string())
    }

    pub fn remove_dir_all(path: &Path) -> Result<(), String> {
        fs::remove_dir_all(path).map_err(|e| e.to_string())
    }

    pub fn read_dir_names(path: &Path) -> Result<Vec<String>, String> {
        let mut entries = Vec::new();
        for entry in fs::read_dir(path).map_err(|e| e.to_string())? {
            let e = entry.map_err(|e| e.to_string())?;
            entries.push(e.file_name().to_string_lossy().into_owned());
        }
        Ok(entries)
    }

    pub fn current_dir() -> Result<PathBuf, String> {
        std::env::current_dir().map_err(|e| e.to_string())
    }

    pub fn lookup_env(key: &str) -> Option<String> {
        std::env::var(key).ok()
    }

    pub fn get_args() -> Vec<String> {
        std::env::args().collect()
    }

    pub fn run_process(cmd: &str, args: &[String], quiet_stdout: bool) -> Result<i32, String> {
        let mut command = Command::new(cmd);
        command.args(args);
        if quiet_stdout {
            command.stdout(Stdio::null());
        }
        let status = command.status().map_err(|e| e.to_string())?;
        Ok(status.code().unwrap_or(-1))
    }
}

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
        match platform::probe_symlink(&cur) {
            Ok(platform::SymlinkProbe::Symlink) => {
                hops += 1;
                if hops > MAX_SYMLINK_HOPS {
                    return Err("too many levels of symbolic links inside host sandbox".to_owned());
                }
                let target = platform::read_link(&cur)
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
            Ok(platform::SymlinkProbe::Other) => {}
            Ok(platform::SymlinkProbe::NotFound) => {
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
        if platform::path_exists(ancestor) {
            let canon_anc = platform::canonicalize(ancestor)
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

    Ok(crate::vfs::normalize_fs_path(&cur))
}

/// Runtime [`HostEffectHandler`] backed by `emet`'s pure-Rust OS, DNS, and TLS layers.
pub struct RuntimeHostHandler {
    sandbox_root: Option<PathBuf>,
    canonical_sandbox_root: Option<PathBuf>,
    env_overrides: Mutex<BTreeMap<String, String>>,
    resolver: dns::DnsResolver,
    tls_roots: Option<x509::CertPool>,
    console_reader: Option<Mutex<Box<dyn BufRead + Send>>>,
    console_writer: Option<Mutex<Box<dyn Write + Send>>>,
    quiet_stdout: bool,
    last_exit_code: Mutex<Option<i64>>,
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
            tls_roots: None,
            console_reader: None,
            console_writer: None,
            quiet_stdout: false,
            last_exit_code: Mutex::new(None),
        }
    }

    /// Creates a runtime host handler confined to `root` for file, directory, and path effects.
    #[must_use]
    pub fn with_sandbox_root(root: PathBuf) -> Self {
        let canonical_sandbox_root = platform::canonicalize(&root).ok();
        Self {
            sandbox_root: Some(root),
            canonical_sandbox_root,
            env_overrides: Mutex::new(BTreeMap::new()),
            resolver: dns::DnsResolver::system(),
            tls_roots: None,
            console_reader: None,
            console_writer: None,
            quiet_stdout: false,
            last_exit_code: Mutex::new(None),
        }
    }

    /// Configures an explicit [`x509::CertPool`] for outbound TLS (`Net.tlsGet` / `Net.fetch`).
    #[must_use]
    pub fn with_tls_roots(mut self, roots: x509::CertPool) -> Self {
        self.tls_roots = Some(roots);
        self
    }

    /// Configures an injectable buffered reader for `Console.readLine`.
    #[must_use]
    pub fn with_console_reader<R: BufRead + Send + 'static>(mut self, reader: R) -> Self {
        self.console_reader = Some(Mutex::new(Box::new(reader)));
        self
    }

    /// Configures an injectable writer for `Console.print`.
    #[must_use]
    pub fn with_console_writer<W: Write + Send + 'static>(mut self, writer: W) -> Self {
        self.console_writer = Some(Mutex::new(Box::new(writer)));
        self
    }

    #[must_use]
    pub(crate) fn without_stdout(mut self) -> Self {
        self.quiet_stdout = true;
        self.with_console_writer(std::io::sink())
    }

    /// Returns the most recent structured exit code recorded by `Exit.exitWith`, if any.
    #[must_use]
    pub fn exit_code(&self) -> Option<i64> {
        self.last_exit_code.lock().ok().and_then(|g| *g)
    }

    /// Takes and clears the recorded `Exit.exitWith` exit code, if any.
    pub fn take_exit_code(&self) -> Option<i64> {
        self.last_exit_code.lock().ok().and_then(|mut g| g.take())
    }

    /// Executes a host effect operation directly (ADR 0022).
    #[allow(clippy::result_large_err)]
    pub fn perform(&self, effect: &str, op: &str, args: &[Value]) -> Result<Value, Diagnostic> {
        self.handle_host_effect(effect, op, args)
    }

    fn effective_env(&self, key: &str) -> Option<String> {
        if let Ok(guard) = self.env_overrides.lock()
            && let Some(val) = guard.get(key)
        {
            return Some(val.clone());
        }
        platform::lookup_env(key)
    }

    fn load_tls_roots(&self) -> x509::CertPool {
        if let Some(roots) = &self.tls_roots {
            return roots.clone();
        }
        let cert_file = self.effective_env("SSL_CERT_FILE");
        let cert_dir = self.effective_env("SSL_CERT_DIR");
        if cert_file.is_some() || cert_dir.is_some() {
            return x509::CertPool::load_linux_roots_with_env(
                cert_file.as_deref(),
                cert_dir.as_deref(),
            );
        }
        x509::CertPool::load_system_roots()
    }

    fn connect_tcp(&self, host: &str, port: u16) -> Result<HostTcpStream, String> {
        let bare_host = host
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(host);
        let addrs: Vec<IpAddr> = if let Ok(ip) = bare_host.parse::<IpAddr>() {
            vec![ip]
        } else {
            self.resolver
                .resolve(bare_host)
                .map_err(|e| e.to_string())?
        };
        if addrs.is_empty() {
            return Err(format!("no addresses resolved for `{host}`"));
        }
        let timeout = Duration::from_secs(10);
        let mut last_err = None;
        for ip in addrs {
            let addr = SocketAddr::new(ip, port);
            #[cfg(target_os = "linux")]
            let res = os::linux::LinuxTcpStream::connect_timeout(addr, timeout)
                .map_err(|e| e.to_string());
            #[cfg(not(target_os = "linux"))]
            let res = std::net::TcpStream::connect_timeout(&addr, timeout)
                .and_then(|s| {
                    s.set_read_timeout(Some(timeout))?;
                    s.set_write_timeout(Some(timeout))?;
                    Ok(s)
                })
                .map_err(|e| e.to_string());
            match res {
                Ok(stream) => return Ok(stream),
                Err(e) => last_err = Some(e),
            }
        }
        Err(format!(
            "failed to connect to `{host}:{port}`: {}",
            last_err.unwrap_or_else(|| "unknown error".to_owned())
        ))
    }

    fn net_http_get(&self, url: &str, require_tls: bool) -> Result<String, String> {
        let parsed = parse_http_url(url)?;
        if require_tls && !parsed.is_https {
            return Err("Net.tlsGet requires an https:// URL".to_owned());
        }
        let stream = self.connect_tcp(&parsed.host, parsed.port)?;
        if parsed.is_https {
            let roots = self.load_tls_roots();
            let now = os::wall_time_secs().map_err(|e| e.to_string())?;
            let bare_host = parsed
                .host
                .strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
                .unwrap_or(&parsed.host)
                .to_owned();
            let mut conn = tls::TlsConnection::connect(
                stream,
                tls::TlsClientConfig {
                    server_name: bare_host,
                    roots: &roots,
                    min_version: tls::TlsVersion::Tls12,
                    max_version: tls::TlsVersion::Tls13,
                    current_time_secs: now,
                },
            )
            .map_err(|e| format!("TLS handshake failed: {e}"))?;
            let body = http_get_body(&mut conn, &parsed.host_header, &parsed.path)?;
            let _ = conn.send_close_notify();
            Ok(body)
        } else {
            let mut stream = stream;
            http_get_body(&mut stream, &parsed.host_header, &parsed.path)
        }
    }

    fn effective_canonical_root(&self) -> Result<Option<PathBuf>, Box<Diagnostic>> {
        let Some(root) = &self.sandbox_root else {
            return Ok(None);
        };
        if let Some(canon) = &self.canonical_sandbox_root {
            return Ok(Some(canon.clone()));
        }
        platform::canonicalize(root)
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
            type_module: None,
            fields: vec![v],
            field_names: None,
        },
        None => Value::Data {
            type_name: "Maybe".to_owned(),
            ctor_name: "Nothing".to_owned(),
            type_module: None,
            fields: Vec::new(),
            field_names: None,
        },
    }
}

pub(crate) fn value_to_bytes(val: &Value) -> Result<Vec<u8>, Box<Diagnostic>> {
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

pub(crate) fn bytes_to_value(bytes: &[u8]) -> Value {
    Value::Data {
        type_name: "Bytes".to_owned(),
        ctor_name: "Bytes".to_owned(),
        type_module: None,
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
                let content = platform::read_to_string(&p).map_err(host_err)?;
                Ok(Value::String(content))
            }
            ("File", "write", [Value::String(path), Value::String(body)]) => {
                let p = self.resolve_path(path).map_err(|d| *d)?;
                if let Some(parent) = p.parent() {
                    let _ = platform::create_dir_all(parent);
                }
                platform::write_bytes(&p, body.as_bytes()).map_err(host_err)?;
                Ok(Value::Unit)
            }
            ("File", "exists", [Value::String(path)]) => {
                let p = self.resolve_path(path).map_err(|d| *d)?;
                Ok(Value::Bool(platform::is_file(&p)))
            }
            ("File", "remove", [Value::String(path)]) => {
                let p = self.resolve_path(path).map_err(|d| *d)?;
                platform::remove_file(&p).map_err(host_err)?;
                Ok(Value::Unit)
            }
            ("File", "readBytes", [Value::String(path)]) => {
                let p = self.resolve_path(path).map_err(|d| *d)?;
                let data = platform::read_bytes(&p).map_err(host_err)?;
                Ok(bytes_to_value(&data))
            }
            ("File", "writeBytes", [Value::String(path), bytes_val]) => {
                let p = self.resolve_path(path).map_err(|d| *d)?;
                let data = value_to_bytes(bytes_val).map_err(|d| *d)?;
                if let Some(parent) = p.parent() {
                    let _ = platform::create_dir_all(parent);
                }
                platform::write_bytes(&p, &data).map_err(host_err)?;
                Ok(Value::Unit)
            }
            ("Dir", "listDir", [Value::String(path)]) => {
                let p = self.resolve_path(path).map_err(|d| *d)?;
                let entries = platform::read_dir_names(&p).map_err(host_err)?;
                Ok(Value::List(
                    entries.into_iter().map(Value::String).collect(),
                ))
            }
            ("Dir", "createDir", [Value::String(path)]) => {
                let p = self.resolve_path(path).map_err(|d| *d)?;
                platform::create_dir_all(&p).map_err(host_err)?;
                Ok(Value::Unit)
            }
            ("Dir", "currentDir", [Value::Unit]) => {
                let p = match self.effective_canonical_root().map_err(|d| *d)? {
                    Some(root) => root,
                    None => platform::current_dir().map_err(host_err)?,
                };
                Ok(Value::String(p.to_string_lossy().into_owned()))
            }
            ("Dir", "removeDir", [Value::String(path)]) => {
                let p = self.resolve_path(path).map_err(|d| *d)?;
                platform::remove_dir_all(&p).map_err(host_err)?;
                Ok(Value::Unit)
            }
            ("Path", "canonicalize", [Value::String(path)]) => {
                let p = self.resolve_path(path).map_err(|d| *d)?;
                let canon = platform::canonicalize(&p).map_err(host_err)?;
                if let Some(canon_root) = self.effective_canonical_root().map_err(|d| *d)?
                    && !canon.starts_with(&canon_root)
                {
                    return Err(host_err("canonicalized path escapes host sandbox root"));
                }
                Ok(Value::String(canon.to_string_lossy().into_owned()))
            }
            ("Path", "pathExists", [Value::String(path)]) => {
                let p = self.resolve_path(path).map_err(|d| *d)?;
                Ok(Value::Bool(platform::path_exists(&p)))
            }
            ("Env", "lookupEnv", [Value::String(key)]) => {
                let guard = self
                    .env_overrides
                    .lock()
                    .map_err(|_| host_err("env lock"))?;
                let val = guard
                    .get(key)
                    .cloned()
                    .or_else(|| platform::lookup_env(key))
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
            ("Env", "getArgs", [Value::Unit]) => Ok(Value::List(
                platform::get_args()
                    .into_iter()
                    .map(Value::String)
                    .collect(),
            )),
            ("Time", "unixSecs", [Value::Unit]) | ("Clock", "now", [Value::Unit]) => {
                let secs = os::wall_time_secs().map_err(|e| host_err(e.to_string()))?;
                Ok(Value::Int(BigInt::from_i64(secs)))
            }
            ("Time", "monotonicNanos", [Value::Unit]) => {
                let ns = os::monotonic_nanos().map_err(|e| host_err(e.to_string()))?;
                Ok(Value::Int(BigInt::from_nat(BigNat::from_u64(ns))))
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
            ("Net", "tlsGet", [Value::String(url)]) => {
                let body = self.net_http_get(url, true).map_err(host_err)?;
                Ok(Value::String(body))
            }
            ("Net", "fetch", [Value::String(url)]) => {
                let body = self.net_http_get(url, false).map_err(host_err)?;
                Ok(Value::String(body))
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
                let code =
                    platform::run_process(cmd, &str_args, self.quiet_stdout).map_err(host_err)?;
                Ok(Value::Int(BigInt::from_i64(i64::from(code))))
            }
            ("Console", "print", [Value::String(msg)]) => {
                if let Some(writer_mtx) = &self.console_writer {
                    let mut guard = writer_mtx
                        .lock()
                        .map_err(|_| host_err("console writer lock"))?;
                    writeln!(guard, "{msg}").map_err(|e| host_err(e.to_string()))?;
                    guard.flush().map_err(|e| host_err(e.to_string()))?;
                } else {
                    println!("{msg}");
                }
                Ok(Value::Unit)
            }
            ("Console", "readLine", [Value::Unit]) => {
                let mut line = String::new();
                if let Some(reader_mtx) = &self.console_reader {
                    let mut guard = reader_mtx
                        .lock()
                        .map_err(|_| host_err("console reader lock"))?;
                    guard
                        .read_line(&mut line)
                        .map_err(|e| host_err(format!("Console.readLine failed: {e}")))?;
                } else {
                    let stdin = std::io::stdin();
                    let mut guard = stdin.lock();
                    guard
                        .read_line(&mut line)
                        .map_err(|e| host_err(format!("Console.readLine failed: {e}")))?;
                }
                if line.ends_with('\n') {
                    line.pop();
                    if line.ends_with('\r') {
                        line.pop();
                    }
                }
                Ok(Value::String(line))
            }
            ("Exit", "exitWith", [val]) => {
                let code = value_to_i64(val).map_err(|d| *d)?;
                let mut guard = self
                    .last_exit_code
                    .lock()
                    .map_err(|_| host_err("exit code lock"))?;
                *guard = Some(code);
                Ok(Value::Unit)
            }
            _ => Err(host_err(format!("unsupported host effect `{effect}.{op}`"))),
        }
    }
}

#[cfg(target_os = "linux")]
type HostTcpStream = os::linux::LinuxTcpStream;
#[cfg(not(target_os = "linux"))]
type HostTcpStream = std::net::TcpStream;

const MAX_HTTP_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const MAX_HTTP_HEADER_BYTES: usize = 64 * 1024;

struct ParsedHttpUrl {
    is_https: bool,
    host: String,
    port: u16,
    host_header: String,
    path: String,
}

fn parse_http_url(url: &str) -> Result<ParsedHttpUrl, String> {
    let (is_https, rest, default_port) = if let Some(r) = url.strip_prefix("https://") {
        (true, r, 443u16)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r, 80u16)
    } else {
        return Err(format!("unsupported URL scheme in `{url}`"));
    };
    if rest.is_empty() {
        return Err(format!("missing host in URL `{url}`"));
    }
    let (authority, path) = match rest.find(['/', '?', '#']) {
        Some(idx) => {
            let (a, tail) = rest.split_at(idx);
            let p = if tail.starts_with('/') {
                tail.to_owned()
            } else {
                format!("/{tail}")
            };
            (a, p)
        }
        None => (rest, "/".to_owned()),
    };
    if authority.contains(['\r', '\n', ' ']) || path.contains(['\r', '\n']) {
        return Err("invalid control character in URL".to_owned());
    }
    let (host, port) = if let Some(after_bracket) = authority.strip_prefix('[') {
        let Some(end) = after_bracket.find(']') else {
            return Err(format!("unclosed IPv6 host in `{url}`"));
        };
        let ip_part = &authority[..=end + 1];
        let rem = &after_bracket[end + 1..];
        if rem.is_empty() {
            (ip_part.to_owned(), default_port)
        } else if let Some(port_str) = rem.strip_prefix(':') {
            let p = port_str
                .parse::<u16>()
                .map_err(|_| format!("invalid port in `{url}`"))?;
            (ip_part.to_owned(), p)
        } else {
            return Err(format!("invalid authority in `{url}`"));
        }
    } else if let Some((h, p_str)) = authority.rsplit_once(':') {
        let p = p_str
            .parse::<u16>()
            .map_err(|_| format!("invalid port in `{url}`"))?;
        (h.to_owned(), p)
    } else {
        (authority.to_owned(), default_port)
    };
    if host.is_empty() {
        return Err(format!("empty host in `{url}`"));
    }
    let host_header = if port == default_port {
        host.clone()
    } else {
        format!("{host}:{port}")
    };
    Ok(ParsedHttpUrl {
        is_https,
        host,
        port,
        host_header,
        path,
    })
}

fn http_get_body<S: Read + Write>(
    stream: &mut S,
    host_header: &str,
    path: &str,
) -> Result<String, String> {
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {host_header}\r\nConnection: close\r\nAccept-Encoding: identity\r\nUser-Agent: emet/0.1\r\n\r\n"
    );
    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("HTTP write failed: {e}"))?;
    stream
        .flush()
        .map_err(|e| format!("HTTP flush failed: {e}"))?;

    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        if raw.len() >= MAX_HTTP_HEADER_BYTES {
            return Err("HTTP response headers exceed limit".to_owned());
        }
        let n = stream
            .read(&mut chunk)
            .map_err(|e| format!("HTTP read failed: {e}"))?;
        if n == 0 {
            return Err("unexpected EOF while reading HTTP headers".to_owned());
        }
        raw.extend_from_slice(&chunk[..n]);
    };

    let head_str = core::str::from_utf8(&raw[..header_end])
        .map_err(|_| "HTTP response headers are not valid UTF-8".to_owned())?;
    let mut lines = head_str.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| format!("malformed HTTP status line `{status_line}`"))?;
    if !(200..400).contains(&status_code) {
        return Err(format!("HTTP error status {status_code}"));
    }

    let mut content_length: Option<usize> = None;
    let mut is_chunked = false;
    for line in lines {
        if let Some((name, val)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                content_length = val.trim().parse::<usize>().ok();
            } else if name.trim().eq_ignore_ascii_case("transfer-encoding")
                && val.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            }
        }
    }

    let mut body = raw[header_end + 4..].to_vec();
    if let Some(cl) = content_length {
        if cl > MAX_HTTP_RESPONSE_BYTES {
            return Err("HTTP response exceeds maximum allowed size".to_owned());
        }
        while body.len() < cl {
            let n = stream
                .read(&mut chunk)
                .map_err(|e| format!("HTTP body read failed: {e}"))?;
            if n == 0 {
                return Err("unexpected EOF before Content-Length completed".to_owned());
            }
            body.extend_from_slice(&chunk[..n]);
        }
        body.truncate(cl);
    } else {
        loop {
            if body.len() > MAX_HTTP_RESPONSE_BYTES {
                return Err("HTTP response exceeds maximum allowed size".to_owned());
            }
            let n = stream
                .read(&mut chunk)
                .map_err(|e| format!("HTTP body read failed: {e}"))?;
            if n == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..n]);
        }
        if is_chunked {
            body = decode_chunked_body(&body)?;
        }
    }

    String::from_utf8(body).map_err(|_| "HTTP response body is not valid UTF-8".to_owned())
}

fn decode_chunked_body(raw: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    loop {
        let Some(rel_crlf) = raw[pos..].windows(2).position(|w| w == b"\r\n") else {
            return Err("malformed chunked HTTP body".to_owned());
        };
        let size_line = core::str::from_utf8(&raw[pos..pos + rel_crlf])
            .map_err(|_| "invalid UTF-8 in HTTP chunk size".to_owned())?;
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_hex, 16)
            .map_err(|_| "invalid hex in HTTP chunk size".to_owned())?;
        pos += rel_crlf + 2;
        if size == 0 {
            break;
        }
        if raw.len().saturating_sub(pos) < size + 2 {
            return Err("truncated HTTP chunk".to_owned());
        }
        out.extend_from_slice(&raw[pos..pos + size]);
        if &raw[pos + size..pos + size + 2] != b"\r\n" {
            return Err("missing CRLF after HTTP chunk".to_owned());
        }
        pos += size + 2;
        if out.len() > MAX_HTTP_RESPONSE_BYTES {
            return Err("decoded HTTP chunked body exceeds limit".to_owned());
        }
    }
    Ok(out)
}
