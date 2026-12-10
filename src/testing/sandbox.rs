//! Deterministic PRNG (`SplitMix64`) and isolated in-memory sandbox handler
//! for `File`, `Dir`, `Path`, `Clock`, `Time`, and `Env` effects (ADR 0008).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticCode, Span};
use crate::eval::HostEffectHandler;
use crate::numeric::{BigInt, BigNat};

/// Deterministic SplitMix64 PRNG seeded per `test_id` from the root `--seed`.
#[derive(Debug)]
pub struct TestRng {
    state: Mutex<u64>,
}

impl Clone for TestRng {
    fn clone(&self) -> Self {
        let cur = *self.state.lock().expect("rng lock");
        Self {
            state: Mutex::new(cur),
        }
    }
}

impl TestRng {
    /// Creates a PRNG with an explicit 64-bit seed.
    #[must_use]
    pub const fn new(seed: u64) -> Self {
        Self {
            state: Mutex::new(seed),
        }
    }

    /// Creates a PRNG deterministically derived from `root_seed` and `test_id`.
    #[must_use]
    pub fn for_test(root_seed: u64, test_id: &str) -> Self {
        Self::new(derive_test_seed(root_seed, test_id))
    }

    /// Generates the next 64-bit unsigned integer via SplitMix64.
    #[must_use]
    pub fn next_u64(&self) -> u64 {
        let mut guard = self.state.lock().expect("rng lock");
        splitmix64_step(&mut guard)
    }

    /// Splits off a fresh independent deterministic seed.
    #[must_use]
    pub fn split_seed(&self) -> u64 {
        self.next_u64()
    }

    /// Generates an unbiased integer in `[lo, hi]` (inclusive).
    #[must_use]
    pub fn next_int(&self, lo: i64, hi: i64) -> i64 {
        let (min_v, max_v) = if lo <= hi { (lo, hi) } else { (hi, lo) };
        let span = min_v.abs_diff(max_v);
        if span == u64::MAX {
            return self.next_u64() as i64;
        }
        let range = span + 1;
        let offset = self.next_u64() % range;
        min_v.wrapping_add_unsigned(offset)
    }

    /// Generates an unsigned integer in `[0, bound]`.
    #[must_use]
    pub fn next_nat(&self, bound: u64) -> u64 {
        if bound == u64::MAX {
            self.next_u64()
        } else {
            self.next_u64() % (bound + 1)
        }
    }

    /// Generates a deterministic `bool`.
    #[must_use]
    pub fn next_bool(&self) -> bool {
        (self.next_u64() & 1) == 1
    }
}

/// Pure SplitMix64 transition function.
#[must_use]
pub const fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn splitmix64_step(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// Deterministically derives an isolated 64-bit seed from `root_seed` and `test_id`.
#[must_use]
pub fn derive_test_seed(root_seed: u64, test_id: &str) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64 ^ splitmix64(root_seed);
    for &b in test_id.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    splitmix64(h)
}

#[derive(Debug)]
struct SandboxState {
    files: BTreeMap<String, Vec<u8>>,
    dirs: BTreeSet<String>,
    env: BTreeMap<String, String>,
    current_dir: String,
    clock_secs: i64,
    monotonic_ns: i64,
}

/// Deterministic in-memory sandbox handler for virtual filesystem, directory,
/// path, environment, and virtual clock effects (ADR 0008 I1).
///
/// Rejects raw network (`Net`), subprocess (`Process`), and `Exit` effects.
#[derive(Debug)]
pub struct DeterministicSandbox {
    state: Mutex<SandboxState>,
}

impl DeterministicSandbox {
    /// Creates an isolated deterministic sandbox initialized from a deterministic seed.
    #[must_use]
    pub fn new(seed: u64) -> Self {
        let mut dirs = BTreeSet::new();
        dirs.insert("/".to_owned());
        dirs.insert("/sandbox".to_owned());
        let base_clock = 1_700_000_000i64 + (splitmix64(seed) % 86_400) as i64;
        Self {
            state: Mutex::new(SandboxState {
                files: BTreeMap::new(),
                dirs,
                env: BTreeMap::new(),
                current_dir: "/sandbox".to_owned(),
                clock_secs: base_clock,
                monotonic_ns: 0,
            }),
        }
    }

    fn normalize_virtual_path(cwd: &str, raw: &str) -> Result<String, Box<Diagnostic>> {
        let joined = if raw.starts_with('/') {
            raw.to_owned()
        } else {
            format!("{cwd}/{raw}")
        };
        let mut parts: Vec<&str> = Vec::new();
        for seg in joined.split('/') {
            match seg {
                "" | "." => {}
                ".." => {
                    if parts.pop().is_none() {
                        return Err(sandbox_err("virtual path traversal escapes sandbox root"));
                    }
                }
                other => parts.push(other),
            }
        }
        Ok(format!("/{}", parts.join("/")))
    }
}

impl HostEffectHandler for DeterministicSandbox {
    fn handle_host_effect(
        &self,
        effect: &str,
        op: &str,
        args: &[crate::eval::Value],
    ) -> Result<crate::eval::Value, Diagnostic> {
        use crate::eval::Value;
        let mut st = self
            .state
            .lock()
            .map_err(|_| *sandbox_err("sandbox lock"))?;
        match (effect, op, args) {
            ("File", "read", [Value::String(path)]) => {
                let norm = Self::normalize_virtual_path(&st.current_dir, path).map_err(|d| *d)?;
                let bytes = st
                    .files
                    .get(&norm)
                    .ok_or_else(|| *sandbox_err(format!("virtual file not found: {norm}")))?;
                let text = std::str::from_utf8(bytes)
                    .map_err(|_| *sandbox_err("virtual file is not valid UTF-8"))?;
                Ok(Value::String(text.to_owned()))
            }
            ("File", "write", [Value::String(path), Value::String(body)]) => {
                let norm = Self::normalize_virtual_path(&st.current_dir, path).map_err(|d| *d)?;
                if let Some((parent, _)) = norm.rsplit_once('/')
                    && !parent.is_empty()
                {
                    st.dirs.insert(parent.to_owned());
                }
                st.files.insert(norm, body.as_bytes().to_vec());
                Ok(Value::Unit)
            }
            ("File", "exists", [Value::String(path)]) => {
                let norm = Self::normalize_virtual_path(&st.current_dir, path).map_err(|d| *d)?;
                Ok(Value::Bool(st.files.contains_key(&norm)))
            }
            ("File", "remove", [Value::String(path)]) => {
                let norm = Self::normalize_virtual_path(&st.current_dir, path).map_err(|d| *d)?;
                st.files
                    .remove(&norm)
                    .ok_or_else(|| *sandbox_err(format!("virtual file not found: {norm}")))?;
                Ok(Value::Unit)
            }
            ("File", "readBytes", [Value::String(path)]) => {
                let norm = Self::normalize_virtual_path(&st.current_dir, path).map_err(|d| *d)?;
                let bytes = st
                    .files
                    .get(&norm)
                    .ok_or_else(|| *sandbox_err(format!("virtual file not found: {norm}")))?;
                Ok(bytes_to_value(bytes))
            }
            ("File", "writeBytes", [Value::String(path), bytes_val]) => {
                let norm = Self::normalize_virtual_path(&st.current_dir, path).map_err(|d| *d)?;
                let data = value_to_bytes(bytes_val).map_err(|d| *d)?;
                st.files.insert(norm, data);
                Ok(Value::Unit)
            }
            ("Dir", "listDir", [Value::String(path)]) => {
                let norm = Self::normalize_virtual_path(&st.current_dir, path).map_err(|d| *d)?;
                let prefix = if norm == "/" {
                    "/".to_owned()
                } else {
                    format!("{norm}/")
                };
                let mut names = BTreeSet::new();
                for f in st.files.keys() {
                    if let Some(rest) = f.strip_prefix(&prefix) {
                        let first = rest.split('/').next().unwrap_or("");
                        if !first.is_empty() {
                            names.insert(first.to_owned());
                        }
                    }
                }
                for d in &st.dirs {
                    if let Some(rest) = d.strip_prefix(&prefix) {
                        let first = rest.split('/').next().unwrap_or("");
                        if !first.is_empty() {
                            names.insert(first.to_owned());
                        }
                    }
                }
                Ok(Value::List(names.into_iter().map(Value::String).collect()))
            }
            ("Dir", "createDir", [Value::String(path)]) => {
                let norm = Self::normalize_virtual_path(&st.current_dir, path).map_err(|d| *d)?;
                st.dirs.insert(norm);
                Ok(Value::Unit)
            }
            ("Dir", "currentDir", [Value::Unit]) => Ok(Value::String(st.current_dir.clone())),
            ("Dir", "removeDir", [Value::String(path)]) => {
                let norm = Self::normalize_virtual_path(&st.current_dir, path).map_err(|d| *d)?;
                st.dirs.remove(&norm);
                let prefix = format!("{norm}/");
                st.files.retain(|k, _| !k.starts_with(&prefix));
                Ok(Value::Unit)
            }
            ("Path", "canonicalize", [Value::String(path)]) => {
                let norm = Self::normalize_virtual_path(&st.current_dir, path).map_err(|d| *d)?;
                Ok(Value::String(norm))
            }
            ("Path", "pathExists", [Value::String(path)]) => {
                let norm = Self::normalize_virtual_path(&st.current_dir, path).map_err(|d| *d)?;
                Ok(Value::Bool(
                    st.files.contains_key(&norm) || st.dirs.contains(&norm),
                ))
            }
            ("Env", "lookupEnv", [Value::String(key)]) => {
                let val = st.env.get(key).cloned().map(Value::String);
                Ok(make_maybe(val))
            }
            ("Env", "setEnv", [Value::String(key), Value::String(val)]) => {
                st.env.insert(key.clone(), val.clone());
                Ok(Value::Unit)
            }
            ("Env", "getArgs", [Value::Unit]) => Ok(Value::List(Vec::new())),
            ("Clock", "now", [Value::Unit]) | ("Time", "unixSecs", [Value::Unit]) => {
                Ok(Value::Int(BigInt::from_i64(st.clock_secs)))
            }
            ("Time", "monotonicNanos", [Value::Unit]) => {
                st.monotonic_ns = st.monotonic_ns.saturating_add(1_000);
                Ok(Value::Int(BigInt::from_i64(st.monotonic_ns)))
            }
            ("Time", "sleepMs", [ms_val]) => {
                let ms = value_to_i64(ms_val).map_err(|d| *d)?.max(0);
                st.monotonic_ns = st.monotonic_ns.saturating_add(ms.saturating_mul(1_000_000));
                st.clock_secs = st.clock_secs.saturating_add(ms / 1_000);
                Ok(Value::Unit)
            }
            _ => Err(*sandbox_err(format!(
                "effect `{effect}.{op}` is disallowed in deterministic test sandbox"
            ))),
        }
    }
}

fn sandbox_err(msg: impl Into<String>) -> Box<Diagnostic> {
    Box::new(Diagnostic::error(
        DiagnosticCode::from_static("E04001"),
        Span::new("<test-sandbox>", 1, 1, ByteRange::new(0, 0)),
        msg,
    ))
}

fn make_maybe(val: Option<crate::eval::Value>) -> crate::eval::Value {
    use crate::eval::Value;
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

fn value_to_i64(val: &crate::eval::Value) -> Result<i64, Box<Diagnostic>> {
    use crate::eval::Value;
    match val {
        Value::Nat(n) => n
            .to_u64()
            .and_then(|v| i64::try_from(v).ok())
            .ok_or_else(|| sandbox_err("integer out of range")),
        Value::Int(i) => {
            let mag = i
                .magnitude()
                .to_u64()
                .and_then(|v| i64::try_from(v).ok())
                .ok_or_else(|| sandbox_err("integer out of range"))?;
            Ok(if i.is_neg() { -mag } else { mag })
        }
        _ => Err(sandbox_err("expected integer value")),
    }
}

fn value_to_bytes(val: &crate::eval::Value) -> Result<Vec<u8>, Box<Diagnostic>> {
    use crate::eval::Value;
    let Value::Data {
        type_name, fields, ..
    } = val
    else {
        return Err(sandbox_err("expected Bytes value"));
    };
    if type_name != "Bytes" || fields.len() != 1 {
        return Err(sandbox_err("expected Bytes value"));
    }
    let Value::List(elems) = &fields[0] else {
        return Err(sandbox_err("corrupt Bytes payload"));
    };
    let mut out = Vec::with_capacity(elems.len());
    for elem in elems {
        let Value::Nat(n) = elem else {
            return Err(sandbox_err("expected Nat in Bytes"));
        };
        let byte = n
            .to_u64()
            .and_then(|v| u8::try_from(v).ok())
            .ok_or_else(|| sandbox_err("byte out of 0..255 range"))?;
        out.push(byte);
    }
    Ok(out)
}

fn bytes_to_value(bytes: &[u8]) -> crate::eval::Value {
    use crate::eval::Value;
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
