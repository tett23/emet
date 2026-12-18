//! The process-wide choice of how Emet sources are parsed with `grammar/Emet.hpeg` (Emet ADR 0063).
//!
//! The first available backend wins: a parser callback registered by the host, then
//! `libpeghs` (loaded once per process with the embedded grammar), then the external
//! `peg-hs parse --interpret --format cbor`. With none available, parsing reports `E01014`.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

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

static CALLBACK: Mutex<Option<HostParser>> = Mutex::new(None);

/// Registers the host parser callback for the whole process, replacing any earlier one.
pub fn set_parser_callback(host: HostParser) {
    if let Ok(mut slot) = CALLBACK.lock() {
        *slot = Some(host);
    }
}

/// Removes the host parser callback.
pub fn clear_parser_callback() {
    if let Ok(mut slot) = CALLBACK.lock() {
        *slot = None;
    }
}

fn registered_callback() -> Option<HostParser> {
    CALLBACK.lock().ok().and_then(|slot| *slot)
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
pub fn parse_source(source: &str) -> Result<PegParseOutput, DiagnosticBag> {
    select_backend(&Discovery::default())?.parse(source)
}

/// Writes the embedded grammar under the temporary directory, named by its hash.
/// The file is written under another name and renamed, so concurrent processes share it.
pub fn grammar_file() -> Result<PathBuf, DiagnosticBag> {
    let dir = std::env::temp_dir().join("emet-grammar");
    let path = dir.join(format!("Emet-{:016x}.hpeg", source_hash(GRAMMAR_SOURCE)));
    if std::fs::read_to_string(&path).is_ok_and(|text| text == GRAMMAR_SOURCE) {
        return Ok(path);
    }
    std::fs::create_dir_all(&dir)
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
