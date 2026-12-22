//! The process-wide choice of how Emet sources are parsed with `grammar/Emet.hpeg` (Emet ADR 0063).
//!
//! The first available backend wins: a parser callback registered by the host, then
//! `libpeghs` (loaded once per process with the embedded grammar), then the external
//! `peg-hs parse --interpret --format cbor`. With none available, parsing reports `E01014`.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};

use crate::cst::{GRAMMAR_SOURCE, source_hash};
use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, Span};
use crate::peg_json::{
    LibPegHs, LoadedPegGrammar, PegHsConfig, PegParseOutput, decode_peg_cbor,
    run_peg_hs_cli_on_file,
};

/// Parses `source_len` bytes of UTF-8 at `source` into the `{ cst, ast, errors }` CBOR of
/// peg-hs. Returns 0 on success, 1 when the CBOR carries recovered syntax errors, and any
/// other value on failure.
pub type EmetParserCallback = unsafe extern "C" fn(
    user: *mut c_void,
    source: *const u8,
    source_len: usize,
    out_cbor: *mut *mut u8,
    out_len: *mut usize,
) -> i32;

/// Releases a buffer that [`EmetParserCallback`] returned in `out_cbor`.
pub type EmetParserFree = unsafe extern "C" fn(user: *mut c_void, ptr: *mut u8, len: usize);

/// A parser callback registered by the host, with its release function and user pointer.
#[derive(Debug, Clone, Copy)]
pub struct HostParser {
    parse: EmetParserCallback,
    free: EmetParserFree,
    user: *mut c_void,
}

// The host promises that the callback may be called from any thread (Emet ADR 0063).
unsafe impl Send for HostParser {}
unsafe impl Sync for HostParser {}

impl HostParser {
    /// Wraps a host callback.
    #[must_use]
    pub const fn new(parse: EmetParserCallback, free: EmetParserFree, user: *mut c_void) -> Self {
        Self { parse, free, user }
    }

    /// Calls the host callback. `EmetParserFree` is called exactly once for a non-null
    /// `out_cbor`, whatever the callback returned, and never for a null one.
    pub fn parse(&self, source: &str) -> Result<PegParseOutput, DiagnosticBag> {
        let mut out: *mut u8 = std::ptr::null_mut();
        let mut out_len: usize = 0;
        let rc = unsafe {
            (self.parse)(
                self.user,
                source.as_ptr(),
                source.len(),
                &raw mut out,
                &raw mut out_len,
            )
        };
        let decoded = if out.is_null() {
            Err(backend_error(format!(
                "parser callback returned status {rc} without CBOR"
            )))
        } else {
            let bytes = unsafe { std::slice::from_raw_parts(out, out_len) };
            match rc {
                0 | 1 => decode_peg_cbor(bytes),
                other => Err(backend_error(format!(
                    "parser callback failed with status {other}"
                ))),
            }
        };
        if !out.is_null() {
            unsafe { (self.free)(self.user, out, out_len) };
        }
        decoded
    }
}

/// One way to obtain the syntax tree of a source.
#[derive(Debug, Clone)]
pub enum ParserBackend {
    Callback(HostParser),
    LibPegHs(Arc<LoadedPegGrammar>),
    Cli(PegHsConfig),
}

impl ParserBackend {
    /// Parses `source` into the peg-hs output.
    pub fn parse(&self, source: &str) -> Result<PegParseOutput, DiagnosticBag> {
        match self {
            Self::Callback(host) => host.parse(source),
            Self::LibPegHs(grammar) => grammar.parse_cst_cbor_bytes(source.as_bytes()),
            Self::Cli(config) => parse_with_cli(config, source),
        }
    }
}

/// Where to look for `libpeghs` and `peg-hs` when no callback is registered.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Discovery {
    /// `Some(None)` disables `libpeghs`; `None` uses the default search.
    pub libpeghs: Option<Option<PathBuf>>,
    /// `Some(None)` disables the external CLI; `None` uses `PEG_HS` and `PATH`.
    pub peg_hs: Option<Option<PathBuf>>,
}

impl Discovery {
    /// A discovery that finds nothing.
    #[must_use]
    pub const fn none() -> Self {
        Self {
            libpeghs: Some(None),
            peg_hs: Some(None),
        }
    }
}

fn backend_error(message: impl Into<String>) -> DiagnosticBag {
    let mut bag = DiagnosticBag::new();
    bag.push(Diagnostic::error(
        DiagnosticCode::from_static("E01014"),
        Span::new("<parser>", 1, 1, ByteRange::new(0, 0)),
        message,
    ));
    bag
}

struct CallbackSlot(RwLock<Option<HostParser>>);

impl CallbackSlot {
    const fn new() -> Self {
        Self(RwLock::new(None))
    }

    fn set(&self, host: HostParser) {
        let mut slot = self
            .0
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *slot = Some(host);
    }

    fn clear(&self) {
        let mut slot = self
            .0
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *slot = None;
    }

    fn get(&self) -> Option<HostParser> {
        *self
            .0
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn with_callback<R>(&self, f: impl FnOnce(&HostParser) -> R) -> Option<R> {
        let guard = self
            .0
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.as_ref().map(f)
    }
}

static CALLBACK: CallbackSlot = CallbackSlot::new();

/// Registers the host parser callback for the whole process, replacing any earlier one.
///
/// Waits for any in-flight [`parse_source`] callback call to finish before returning.
/// Must not be called re-entrantly from inside the callback on the same thread, or it
/// will deadlock (Emet ADR 0129).
pub fn set_parser_callback(host: HostParser) {
    CALLBACK.set(host);
}

/// Removes the host parser callback.
///
/// Waits for any in-flight [`parse_source`] callback call to finish before returning.
/// Must not be called re-entrantly from inside the callback on the same thread, or it
/// will deadlock (Emet ADR 0129).
pub fn clear_parser_callback() {
    CALLBACK.clear();
}

fn registered_callback() -> Option<HostParser> {
    CALLBACK.get()
}

/// Loads the embedded grammar into `libpeghs` at `path` (or the default search).
pub fn load_libpeghs(path: Option<&Path>) -> Result<LoadedPegGrammar, DiagnosticBag> {
    let lib = LibPegHs::open(path)?;
    lib.load_grammar(GRAMMAR_SOURCE, None, &BTreeMap::new())
}

/// Whether `LIBPEGHS` or `PEGHS_LIB_DIR` names a libpeghs explicitly (Emet ADR 0026 I3).
#[must_use]
pub fn libpeghs_env_is_explicit(
    libpeghs: Option<std::ffi::OsString>,
    lib_dir: Option<std::ffi::OsString>,
) -> bool {
    [libpeghs, lib_dir]
        .into_iter()
        .flatten()
        .any(|v| !v.is_empty())
}

/// The embedded grammar loaded into the default `libpeghs`, once per process.
///
/// `Ok(None)` when no libpeghs is set and none is found, so that the CLI is tried next.
/// A libpeghs set by `LIBPEGHS` or `PEGHS_LIB_DIR` that fails to load is an error and
/// does not fall back (Emet ADR 0026 I3). The static musl and wasm32 builds cannot use
/// libpeghs, so there the variables are not read and the CLI is tried next.
fn default_libpeghs() -> Result<Option<Arc<LoadedPegGrammar>>, DiagnosticBag> {
    static LOADED: OnceLock<Result<Option<Arc<LoadedPegGrammar>>, DiagnosticBag>> = OnceLock::new();
    LOADED
        .get_or_init(|| match load_libpeghs(None) {
            Ok(grammar) => Ok(Some(Arc::new(grammar))),
            Err(errors) if libpeghs_available() && explicit_libpeghs_env() => Err(errors),
            Err(_) => Ok(None),
        })
        .clone()
}

const fn libpeghs_available() -> bool {
    cfg!(all(
        any(unix, windows),
        not(target_env = "musl"),
        not(target_arch = "wasm32")
    ))
}

fn explicit_libpeghs_env() -> bool {
    libpeghs_env_is_explicit(
        std::env::var_os("LIBPEGHS"),
        std::env::var_os("PEGHS_LIB_DIR"),
    )
}

/// Chooses the backend for this process: callback, then `libpeghs`, then the CLI.
/// A libpeghs that is set explicitly and fails to load is reported with `E01014`.
pub fn select_backend(discovery: &Discovery) -> Result<ParserBackend, DiagnosticBag> {
    if let Some(host) = registered_callback() {
        return Ok(ParserBackend::Callback(host));
    }
    select_non_callback_backend(discovery)
}

fn select_non_callback_backend(discovery: &Discovery) -> Result<ParserBackend, DiagnosticBag> {
    let lib = match &discovery.libpeghs {
        None => default_libpeghs()?,
        Some(None) => None,
        Some(Some(path)) => Some(Arc::new(load_libpeghs(Some(path))?)),
    };
    if let Some(grammar) = lib {
        return Ok(ParserBackend::LibPegHs(grammar));
    }
    let cli = match &discovery.peg_hs {
        None => crate::peg_json::resolve_peg_hs_bin(None).ok(),
        Some(None) => None,
        Some(Some(path)) => path.is_file().then(|| path.clone()),
    };
    cli.map(|bin| {
        ParserBackend::Cli(PegHsConfig {
            peg_hs_path: Some(bin),
            interpret: true,
            ..PegHsConfig::default()
        })
    })
    .ok_or_else(|| {
        backend_error(
            "no Emet parser is available: register a parser callback, install libpeghs, \
             or put `peg-hs` on PATH (Emet ADR 0063)",
        )
    })
}

/// Parses `source` with the backend of this process.
///
/// When a host callback is registered, the callback runs while holding the shared lock on
/// the callback slot so that [`set_parser_callback`] and [`clear_parser_callback`] wait
/// until it returns. Callbacks must not call either function re-entrantly on the same
/// thread (Emet ADR 0129).
pub fn parse_source(source: &str) -> Result<PegParseOutput, DiagnosticBag> {
    if let Some(result) = CALLBACK.with_callback(|host| host.parse(source)) {
        return result;
    }
    select_non_callback_backend(&Discovery::default())?.parse(source)
}

/// Writes the embedded grammar under the temporary directory, named by its hash.
/// The file is written under another name and renamed, so concurrent processes share it.
pub fn grammar_file() -> Result<PathBuf, DiagnosticBag> {
    grammar_file_in(&std::env::temp_dir().join("emet-grammar"))
}

fn grammar_file_in(dir: &Path) -> Result<PathBuf, DiagnosticBag> {
    let path = dir.join(format!("Emet-{:016x}.hpeg", source_hash(GRAMMAR_SOURCE)));
    if std::fs::read_to_string(&path).is_ok_and(|text| text == GRAMMAR_SOURCE) {
        return Ok(path);
    }
    std::fs::create_dir_all(dir)
        .map_err(|e| backend_error(format!("cannot create `{}`: {e}", dir.display())))?;
    let tmp = dir.join(format!(".Emet-{}-{}.tmp", std::process::id(), unique()));
    std::fs::write(&tmp, GRAMMAR_SOURCE)
        .and_then(|()| std::fs::rename(&tmp, &path))
        .map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            backend_error(format!("cannot write `{}`: {e}", path.display()))
        })?;
    Ok(path)
}

fn unique() -> u64 {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

fn parse_with_cli(config: &PegHsConfig, source: &str) -> Result<PegParseOutput, DiagnosticBag> {
    let grammar = grammar_file()?;
    let input = std::env::temp_dir().join(format!(
        "emet-parse-{}-{}.emet",
        std::process::id(),
        unique()
    ));
    std::fs::write(&input, source)
        .map_err(|e| backend_error(format!("cannot write `{}`: {e}", input.display())))?;
    let result = run_peg_hs_cli_on_file(&grammar, &input, config);
    let _ = std::fs::remove_file(&input);
    result
}

#[cfg(test)]
mod tests {
    use std::sync::Barrier;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use super::*;

    /// Counts the errors of the first parses of a process that finds no grammar file. It
    /// always fails, to show the counts.
    #[test]
    fn measure_first_parses_without_a_grammar_file() {
        use std::collections::BTreeMap;
        let Some(bin) = std::env::var_os("PEG_HS").map(std::path::PathBuf::from) else {
            return;
        };
        let config = crate::peg_json::PegHsConfig {
            peg_hs_path: Some(bin),
            interpret: true,
            ..crate::peg_json::PegHsConfig::default()
        };
        let root = std::env::temp_dir().join(format!("emet-measure-{}", std::process::id()));
        let mut errors: BTreeMap<String, usize> = BTreeMap::new();
        let (rounds, threads) = (60, 4);
        for round in 0..rounds {
            let dir = root.join(round.to_string());
            std::fs::create_dir_all(&dir).expect("create dir");
            let input = dir.join("in.emet");
            std::fs::write(&input, "x :: Int\nx = 1\n").expect("write input");
            let results: Vec<Result<(), String>> = std::thread::scope(|scope| {
                let handles: Vec<_> = (0..threads)
                    .map(|i| {
                        let (dir, input, config) = (&dir, &input, &config);
                        scope.spawn(move || {
                            std::thread::sleep(Duration::from_millis(i * (round % 12)));
                            let show = |step: &str, bag: DiagnosticBag| {
                                let messages: Vec<String> = bag
                                    .resolve()
                                    .iter()
                                    .map(|d| d.message().replace(&*dir.to_string_lossy(), "DIR"))
                                    .collect();
                                format!("{step}: {}", messages.join("; "))
                            };
                            let grammar = super::grammar_file_in(dir)
                                .map_err(|bag| show("grammar file", bag))?;
                            crate::peg_json::run_peg_hs_cli_on_file(&grammar, input, config)
                                .map(drop)
                                .map_err(|bag| show("peg-hs", bag))
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|h| h.join().expect("measuring thread"))
                    .collect()
            });
            for error in results.into_iter().filter_map(Result::err) {
                *errors.entry(error).or_default() += 1;
            }
        }
        let _ = std::fs::remove_dir_all(&root);
        panic!("{} parses, errors: {errors:#?}", rounds * threads);
    }

    unsafe extern "C" fn noop_parse(
        _user: *mut c_void,
        _source: *const u8,
        _source_len: usize,
        _out_cbor: *mut *mut u8,
        _out_len: *mut usize,
    ) -> i32 {
        0
    }

    unsafe extern "C" fn noop_free(_user: *mut c_void, _ptr: *mut u8, _len: usize) {}

    fn dummy_host(tag: usize) -> HostParser {
        HostParser::new(noop_parse, noop_free, std::ptr::without_provenance_mut(tag))
    }

    #[test]
    fn adr0129_i1_callback_slot_clear_waits_for_inflight_call() {
        let slot = CallbackSlot::new();
        slot.set(dummy_host(1));
        let entered = Barrier::new(2);
        let finished = AtomicBool::new(false);
        let clear_done = AtomicBool::new(false);

        std::thread::scope(|scope| {
            let reader = scope.spawn(|| {
                let ran = slot.with_callback(|host| {
                    assert_eq!(host.user.addr(), 1);
                    entered.wait();
                    std::thread::sleep(Duration::from_millis(120));
                    finished.store(true, Ordering::Release);
                });
                assert!(ran.is_some());
            });

            let clearer = scope.spawn(|| {
                entered.wait();
                slot.clear();
                let finished_before_clear_returned = finished.load(Ordering::Acquire);
                clear_done.store(true, Ordering::Release);
                assert!(
                    finished_before_clear_returned,
                    "clear() returned while with_callback() was still running"
                );
            });

            reader.join().expect("reader thread");
            clearer.join().expect("clearer thread");
        });

        assert!(clear_done.load(Ordering::Acquire));
        assert!(slot.get().is_none());
    }

    #[test]
    fn adr0129_i1_callback_slot_set_waits_for_inflight_call() {
        let slot = CallbackSlot::new();
        slot.set(dummy_host(1));
        let entered = Barrier::new(2);
        let finished = AtomicBool::new(false);
        let set_done = AtomicBool::new(false);

        std::thread::scope(|scope| {
            let reader = scope.spawn(|| {
                let ran = slot.with_callback(|host| {
                    assert_eq!(host.user.addr(), 1);
                    entered.wait();
                    std::thread::sleep(Duration::from_millis(120));
                    finished.store(true, Ordering::Release);
                });
                assert!(ran.is_some());
            });

            let setter = scope.spawn(|| {
                entered.wait();
                slot.set(dummy_host(2));
                let finished_before_set_returned = finished.load(Ordering::Acquire);
                set_done.store(true, Ordering::Release);
                assert!(
                    finished_before_set_returned,
                    "set() returned while with_callback() was still running"
                );
            });

            reader.join().expect("reader thread");
            setter.join().expect("setter thread");
        });

        assert!(set_done.load(Ordering::Acquire));
        assert_eq!(slot.get().map(|h| h.user.addr()), Some(2));
    }

    #[test]
    fn adr0129_i2_empty_callback_slot_returns_none() {
        let slot = CallbackSlot::new();
        let called = AtomicBool::new(false);
        let out = slot.with_callback(|_| {
            called.store(true, Ordering::SeqCst);
        });
        assert!(out.is_none());
        assert!(!called.load(Ordering::SeqCst));
        assert!(slot.get().is_none());
    }
}
