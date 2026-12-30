//! Decoder for `tett23/peg-hs` rc7/rc8/rc10 `{ cst, ast, errors }` JSON and CBOR outputs
//! (`tett23/peg-hs ADR 0105`, `ADR 0107`, `ADR 0108`, `ADR 0113`).

use std::collections::{BTreeMap, VecDeque};
use std::ffi::c_int;
use std::fs;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use crate::cbor::{
    CborError, drop_json_iteratively, parse_cbor, parse_unbounded_cbor, parse_unbounded_cbor_reader,
};
use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, Span};
use crate::json::{JsonValue, parse_json, render_json};
use crate::numeric::{BigInt, BigRat, parse_nat_literal};
use crate::syntax::{
    Annotation, AnnotationArg, AnnotationValue, BinOp, CaseBranch, ClassMethodSig, CtorKind,
    DataCtor, Decl, EffectOpSig, EffectRowExpr, EqBody, Expr, FunEq, GuardBranch, GuardCond,
    HandleOpClause, HandleReturnClause, ImportItems, ImportTarget, KindExpr, Module, Multiplicity,
    Pattern, RecordField, Spanned, TypeArithOp, TypeConstraint, TypeExpr, TypeParam,
    VisibilitySpec, WhereItem,
};

/// Source coordinate in `peg-hs` JSON (`offset` 0-based UTF-8 bytes, 1-based line/column).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PegPos {
    pub offset: usize,
    pub line: usize,
    pub column: usize,
}

/// Half-open byte range in `peg-hs` JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PegRange {
    pub start: PegPos,
    pub end: PegPos,
}

impl PegRange {
    fn to_span(self, file: &str) -> Span {
        Span::new(
            file,
            self.start.line,
            self.start.column,
            ByteRange::new(self.start.offset, self.end.offset),
        )
    }
}

/// Element kind of a CST entry in `peg-hs` JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CstElementType {
    Rule,
    Error,
    Token,
}

/// Concrete Syntax Tree element from `peg-hs` JSON.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CstNode {
    pub node_type: CstElementType,
    pub kind: String,
    pub label: Option<String>,
    pub range: PegRange,
    pub children: Vec<CstNode>,
    pub text: Option<String>,
}

/// Drops trees of any depth without recursion (Emet ADR 0068).
impl Drop for CstNode {
    fn drop(&mut self) {
        let mut stack = std::mem::take(&mut self.children);
        while let Some(mut node) = stack.pop() {
            stack.append(&mut node.children);
        }
    }
}

/// Expected token item inside a `peg-hs` syntax error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PegExpected {
    pub kind: String,
    pub text: Option<String>,
}

/// Syntax error item reported in `peg-hs` `errors` array.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PegSyntaxError {
    pub range: PegRange,
    pub label: Option<String>,
    pub message: Option<String>,
    pub expected: Vec<PegExpected>,
    pub rendered: String,
}

/// Abstract Syntax Tree value decoded from `peg-hs` rc7 JSON.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AstValue {
    Null,
    Text(String),
    List(Vec<AstValue>),
    Node {
        ty: String,
        constructor: String,
        fields: Vec<AstValue>,
    },
}

impl AstValue {
    fn items_mut(&mut self) -> Option<&mut Vec<AstValue>> {
        match self {
            Self::List(items) | Self::Node { fields: items, .. } => Some(items),
            Self::Null | Self::Text(_) => None,
        }
    }

    fn push_child(&mut self, child: AstValue) {
        if let Some(items) = self.items_mut() {
            items.push(child);
        }
    }
}

/// Drops values of any depth without recursion (Emet ADR 0068).
impl Drop for AstValue {
    fn drop(&mut self) {
        let mut stack = self.items_mut().map(std::mem::take).unwrap_or_default();
        while let Some(mut value) = stack.pop() {
            if let Some(items) = value.items_mut() {
                stack.append(items);
            }
        }
    }
}

/// Top-level `peg-hs parse --format json` payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PegParseOutput {
    pub cst: CstNode,
    pub ast: Option<AstValue>,
    pub errors: Vec<PegSyntaxError>,
}

/// Decodes a `peg-hs` rc7 JSON string into [`PegParseOutput`].
pub fn decode_peg_json(json_str: &str) -> Result<PegParseOutput, DiagnosticBag> {
    let mut bag = DiagnosticBag::new();
    let root = match parse_json(json_str) {
        Ok(v) => v,
        Err(err) => {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E01012"),
                Span::new(
                    "<peg-json>",
                    err.line,
                    err.column,
                    ByteRange::new(err.offset, err.offset),
                ),
                format!("invalid JSON: {}", err.message),
            ));
            return Err(bag);
        }
    };

    match decode_root(&root) {
        Ok(out) => Ok(out),
        Err(msg) => {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E01012"),
                Span::new("<peg-json>", 1, 1, ByteRange::new(0, 0)),
                msg,
            ));
            Err(bag)
        }
    }
}

/// Supported wire payload formats emitted by `peg-hs parse`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PegPayloadFormat {
    Json,
    Cbor,
}

/// Configuration for invoking `libpeghs` or an external `peg-hs` CLI binary.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PegHsConfig {
    pub peg_hs_path: Option<PathBuf>,
    pub libpeghs_path: Option<PathBuf>,
    pub interpret: bool,
    pub entry: Option<String>,
    pub ghc_args: Vec<String>,
}

const PEGHS_JSON: c_int = 0;
const PEGHS_CBOR: c_int = 1;
/// `PEGHS_CBOR` without the AST (`ast` is `null`), from peg-hs ADR 0135.
const PEGHS_CBOR_CST: c_int = 3;

#[repr(C)]
struct RawPegHsGrammar {
    _private: [u8; 0],
}

type PegHsGrammarLoadFn = unsafe extern "C" fn(
    request: *const u8,
    len: usize,
    grammar: *mut *mut RawPegHsGrammar,
    diagnostics: *mut *mut u8,
    diagnostics_len: *mut usize,
) -> c_int;
type PegHsGrammarFreeFn = unsafe extern "C" fn(grammar: *mut RawPegHsGrammar);
type PegHsParseFn = unsafe extern "C" fn(
    grammar: *const RawPegHsGrammar,
    input: *const u8,
    len: usize,
    format: c_int,
    out: *mut *mut u8,
    out_len: *mut usize,
) -> c_int;
type PegHsFreeFn = unsafe extern "C" fn(bytes: *mut u8);
type PegHsVersionFn = unsafe extern "C" fn() -> *const std::ffi::c_char;

#[derive(Clone, Copy)]
#[cfg_attr(not(all(unix, not(target_env = "musl"))), allow(dead_code))]
struct PeghsVtable {
    peghs_grammar_load: PegHsGrammarLoadFn,
    peghs_grammar_free: PegHsGrammarFreeFn,
    peghs_parse: PegHsParseFn,
    peghs_free: PegHsFreeFn,
    peghs_version: PegHsVersionFn,
}

#[cfg(all(any(unix, windows), not(target_env = "musl")))]
struct DlHandle(*mut std::ffi::c_void);

#[cfg(all(unix, not(target_env = "musl")))]
impl Drop for DlHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                dlfcn::dlclose(self.0);
            }
            self.0 = std::ptr::null_mut();
        }
    }
}

#[cfg(windows)]
impl Drop for DlHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                win_dl::FreeLibrary(self.0);
            }
            self.0 = std::ptr::null_mut();
        }
    }
}

#[cfg(not(all(any(unix, windows), not(target_env = "musl"))))]
struct DlHandle;

struct LibPegHsInner {
    _dl: Option<DlHandle>,
    vtable: PeghsVtable,
    version: String,
}

// SAFETY: `DlHandle` is an opaque process-wide dynamic library handle, and
// `tett23/peg-hs ADR 0113` guarantees thread-safe concurrent access.
unsafe impl Send for LibPegHsInner {}
unsafe impl Sync for LibPegHsInner {}

/// Handle to a loaded `tett23/peg-hs` rc10 `libpeghs` C ABI library.
#[derive(Clone)]
pub struct LibPegHs {
    inner: Arc<LibPegHsInner>,
}

impl std::fmt::Debug for LibPegHs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LibPegHs")
            .field("version", &self.inner.version)
            .finish_non_exhaustive()
    }
}

/// A compiled in-memory `.hpeg` grammar loaded via `libpeghs`.
pub struct LoadedPegGrammar {
    lib: Arc<LibPegHs>,
    raw: *mut RawPegHsGrammar,
    warnings: Vec<String>,
    /// Set when `peghs_parse` rejected `PEGHS_CBOR_CST` with -1 (a libpeghs older than
    /// peg-hs ADR 0135); `PEGHS_CBOR` is used for this grammar from then on.
    cst_format_rejected: std::sync::atomic::AtomicBool,
}

impl std::fmt::Debug for LoadedPegGrammar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadedPegGrammar")
            .field("warnings", &self.warnings)
            .finish_non_exhaustive()
    }
}

impl Drop for LoadedPegGrammar {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe { (self.lib.inner.vtable.peghs_grammar_free)(self.raw) };
            self.raw = std::ptr::null_mut();
        }
    }
}

// SAFETY: `tett23/peg-hs ADR 0113` guarantees that a single `peghs_grammar`
// handle may be passed to `peghs_parse` from any number of threads at once,
// while `Drop` executes uniquely on the final owner.
unsafe impl Send for LoadedPegGrammar {}
unsafe impl Sync for LoadedPegGrammar {}

struct PegHsBytesGuard {
    ptr: *mut u8,
    free_fn: PegHsFreeFn,
}

impl Drop for PegHsBytesGuard {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { (self.free_fn)(self.ptr) };
            self.ptr = std::ptr::null_mut();
        }
    }
}

struct PegHsGrammarGuard {
    ptr: *mut RawPegHsGrammar,
    free_fn: PegHsGrammarFreeFn,
}

impl PegHsGrammarGuard {
    fn disarm(&mut self) -> *mut RawPegHsGrammar {
        let ptr = self.ptr;
        self.ptr = std::ptr::null_mut();
        ptr
    }
}

impl Drop for PegHsGrammarGuard {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { (self.free_fn)(self.ptr) };
            self.ptr = std::ptr::null_mut();
        }
    }
}

#[cfg(all(unix, not(target_env = "musl")))]
mod dlfcn {
    use std::ffi::{CStr, c_char, c_int, c_void};

    #[cfg(target_os = "macos")]
    pub const RTLD_LAZY: c_int = 0x1;
    #[cfg(target_os = "macos")]
    pub const RTLD_LOCAL: c_int = 0x4;
    #[cfg(target_os = "macos")]
    pub const RTLD_NODELETE: c_int = 0x80;

    #[cfg(target_os = "linux")]
    pub const RTLD_LAZY: c_int = 0x1;
    #[cfg(target_os = "linux")]
    pub const RTLD_LOCAL: c_int = 0x0;
    #[cfg(target_os = "linux")]
    pub const RTLD_NODELETE: c_int = 0x01000;

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    pub const RTLD_LAZY: c_int = 0x1;
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    pub const RTLD_LOCAL: c_int = 0x0;
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    pub const RTLD_NODELETE: c_int = 0x0;

    #[cfg_attr(target_os = "macos", link(name = "System"))]
    #[cfg_attr(target_os = "linux", link(name = "dl"))]
    unsafe extern "C" {
        pub fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
        pub fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        pub fn dlclose(handle: *mut c_void) -> c_int;
        pub fn dlerror() -> *const c_char;
    }

    pub fn last_dlerror() -> String {
        let ptr = unsafe { dlerror() };
        if ptr.is_null() {
            "unknown dynamic linker error".to_owned()
        } else {
            unsafe { CStr::from_ptr(ptr) }
                .to_string_lossy()
                .into_owned()
        }
    }
}

#[cfg(windows)]
mod win_dl {
    use std::ffi::{c_char, c_int, c_void};

    pub const GET_MODULE_HANDLE_EX_FLAG_PIN: u32 = 0x0000_0001;
    pub const GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS: u32 = 0x0000_0004;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub fn LoadLibraryW(lib_file_name: *const u16) -> *mut c_void;
        pub fn GetProcAddress(module: *mut c_void, proc_name: *const c_char) -> *mut c_void;
        pub fn FreeLibrary(module: *mut c_void) -> c_int;
        pub fn GetModuleHandleExW(
            flags: u32,
            module_name: *const u16,
            out_module: *mut *mut c_void,
        ) -> c_int;
        pub fn GetLastError() -> u32;
    }
}

#[cfg(all(
    feature = "peghs",
    not(target_env = "musl"),
    not(target_arch = "wasm32"),
    any(target_os = "macos", target_os = "linux")
))]
mod linked_peghs {
    use std::ffi::{c_char, c_int};

    use super::{PeghsVtable, RawPegHsGrammar};

    unsafe extern "C" {
        fn peghs_grammar_load(
            request: *const u8,
            len: usize,
            grammar: *mut *mut RawPegHsGrammar,
            diagnostics: *mut *mut u8,
            diagnostics_len: *mut usize,
        ) -> c_int;
        fn peghs_grammar_free(grammar: *mut RawPegHsGrammar);
        fn peghs_parse(
            grammar: *const RawPegHsGrammar,
            input: *const u8,
            len: usize,
            format: c_int,
            out: *mut *mut u8,
            out_len: *mut usize,
        ) -> c_int;
        fn peghs_free(bytes: *mut u8);
        fn peghs_version() -> *const c_char;
    }

    pub fn vtable() -> PeghsVtable {
        PeghsVtable {
            peghs_grammar_load,
            peghs_grammar_free,
            peghs_parse,
            peghs_free,
            peghs_version,
        }
    }
}

#[cfg(all(any(unix, windows), not(target_env = "musl")))]
fn lookup_raw_sym(
    handle: *mut std::ffi::c_void,
    symbol: &std::ffi::CStr,
    lib_path: &Path,
) -> Result<*mut std::ffi::c_void, DiagnosticBag> {
    #[cfg(unix)]
    {
        unsafe {
            dlfcn::dlerror();
        }
        let ptr = unsafe { dlfcn::dlsym(handle, symbol.as_ptr()) };
        let err = unsafe { dlfcn::dlerror() };
        if ptr.is_null() || !err.is_null() {
            let detail = if err.is_null() {
                "symbol resolved to null".to_owned()
            } else {
                unsafe { std::ffi::CStr::from_ptr(err) }
                    .to_string_lossy()
                    .into_owned()
            };
            return Err(cbor_diag_bag(
                0,
                format!(
                    "failed to resolve `{}` in `{}`: {detail}",
                    symbol.to_string_lossy(),
                    lib_path.display()
                ),
            ));
        }
        Ok(ptr)
    }
    #[cfg(windows)]
    {
        let ptr = unsafe { win_dl::GetProcAddress(handle, symbol.as_ptr()) };
        if ptr.is_null() {
            let code = unsafe { win_dl::GetLastError() };
            return Err(cbor_diag_bag(
                0,
                format!(
                    "failed to resolve `{}` in `{}` (Win32 error {code})",
                    symbol.to_string_lossy(),
                    lib_path.display()
                ),
            ));
        }
        Ok(ptr)
    }
}

#[cfg(all(any(unix, windows), not(target_env = "musl")))]
fn read_version(vtable: PeghsVtable) -> String {
    let ptr = unsafe { (vtable.peghs_version)() };
    if ptr.is_null() {
        String::new()
    } else {
        unsafe { std::ffi::CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned()
    }
}

#[cfg(all(any(unix, windows), not(target_env = "musl")))]
fn dlopen_and_bind(path: &Path) -> Result<LibPegHs, DiagnosticBag> {
    if path.as_os_str().is_empty() {
        return Err(cbor_diag_bag(
            0,
            "`libpeghs` library path must not be empty",
        ));
    }
    #[cfg(unix)]
    let dl = {
        let Some(path_str) = path.to_str() else {
            return Err(cbor_diag_bag(
                0,
                format!("non-UTF-8 `libpeghs` path `{}`", path.display()),
            ));
        };
        let c_path = std::ffi::CString::new(path_str).map_err(|_| {
            cbor_diag_bag(
                0,
                format!(
                    "`libpeghs` path contains interior NUL byte: `{}`",
                    path.display()
                ),
            )
        })?;

        unsafe {
            dlfcn::dlerror();
        }
        // Keep the GHC threaded RTS mapped across `dlclose` (`RTLD_NODELETE`) because
        // `libpeghs` starts the RTS once per process and never calls `hs_exit`.
        let handle = unsafe {
            dlfcn::dlopen(
                c_path.as_ptr(),
                dlfcn::RTLD_LAZY | dlfcn::RTLD_LOCAL | dlfcn::RTLD_NODELETE,
            )
        };
        if handle.is_null() {
            let detail = dlfcn::last_dlerror();
            return Err(cbor_diag_bag(
                0,
                format!(
                    "failed to load `libpeghs` at `{}`: {detail}",
                    path.display()
                ),
            ));
        }
        DlHandle(handle)
    };
    #[cfg(windows)]
    let dl = {
        use std::os::windows::ffi::OsStrExt;

        let wide_units: Vec<u16> = path.as_os_str().encode_wide().collect();
        if wide_units.contains(&0) {
            return Err(cbor_diag_bag(
                0,
                format!(
                    "`libpeghs` path contains interior NUL byte: `{}`",
                    path.display()
                ),
            ));
        }
        let mut wide = wide_units;
        wide.push(0);
        let handle = unsafe { win_dl::LoadLibraryW(wide.as_ptr()) };
        if handle.is_null() {
            let code = unsafe { win_dl::GetLastError() };
            return Err(cbor_diag_bag(
                0,
                format!(
                    "failed to load `libpeghs` at `{}` (Win32 error {code})",
                    path.display()
                ),
            ));
        }
        // Pin `libpeghs.dll` so the GHC threaded RTS remains mapped for the process lifetime.
        let mut pinned: *mut std::ffi::c_void = std::ptr::null_mut();
        unsafe {
            win_dl::GetModuleHandleExW(
                win_dl::GET_MODULE_HANDLE_EX_FLAG_PIN
                    | win_dl::GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
                handle.cast::<u16>(),
                &mut pinned,
            );
        }
        DlHandle(handle)
    };

    let vtable = PeghsVtable {
        peghs_grammar_load: unsafe {
            std::mem::transmute::<*mut std::ffi::c_void, PegHsGrammarLoadFn>(lookup_raw_sym(
                dl.0,
                c"peghs_grammar_load",
                path,
            )?)
        },
        peghs_grammar_free: unsafe {
            std::mem::transmute::<*mut std::ffi::c_void, PegHsGrammarFreeFn>(lookup_raw_sym(
                dl.0,
                c"peghs_grammar_free",
                path,
            )?)
        },
        peghs_parse: unsafe {
            std::mem::transmute::<*mut std::ffi::c_void, PegHsParseFn>(lookup_raw_sym(
                dl.0,
                c"peghs_parse",
                path,
            )?)
        },
        peghs_free: unsafe {
            std::mem::transmute::<*mut std::ffi::c_void, PegHsFreeFn>(lookup_raw_sym(
                dl.0,
                c"peghs_free",
                path,
            )?)
        },
        peghs_version: unsafe {
            std::mem::transmute::<*mut std::ffi::c_void, PegHsVersionFn>(lookup_raw_sym(
                dl.0,
                c"peghs_version",
                path,
            )?)
        },
    };

    let version = read_version(vtable);
    Ok(LibPegHs {
        inner: Arc::new(LibPegHsInner {
            _dl: Some(dl),
            vtable,
            version,
        }),
    })
}

#[cfg(all(any(unix, windows), not(target_env = "musl"), not(feature = "peghs")))]
fn platform_libpeghs_filename() -> &'static str {
    if cfg!(target_os = "macos") {
        "libpeghs.dylib"
    } else if cfg!(windows) {
        "libpeghs.dll"
    } else {
        "libpeghs.so"
    }
}

#[cfg(all(any(unix, windows), not(target_env = "musl"), not(feature = "peghs")))]
fn find_in_peghs_dir(dir: &Path) -> Option<PathBuf> {
    let filename = platform_libpeghs_filename();
    let mut candidates = vec![
        dir.join(filename),
        dir.join("shared").join(filename),
        dir.join("lib").join("shared").join(filename),
    ];
    if cfg!(windows) {
        candidates.push(dir.join("bin").join(filename));
    }
    candidates.into_iter().find(|candidate| candidate.is_file())
}

#[cfg(all(any(unix, windows), not(target_env = "musl"), not(feature = "peghs")))]
fn open_from_env_and_defaults() -> Result<LibPegHs, DiagnosticBag> {
    if let Some(env_file) = std::env::var_os("LIBPEGHS")
        && !env_file.is_empty()
    {
        return dlopen_and_bind(Path::new(&env_file));
    }

    if let Some(env_dir) = std::env::var_os("PEGHS_LIB_DIR")
        && !env_dir.is_empty()
    {
        let dir = Path::new(&env_dir);
        let found = find_in_peghs_dir(dir).ok_or_else(|| {
            cbor_diag_bag(
                0,
                format!(
                    "could not locate `{}` under `PEGHS_LIB_DIR` (`{}`)",
                    platform_libpeghs_filename(),
                    dir.display()
                ),
            )
        })?;
        return dlopen_and_bind(&found);
    }

    let filename = platform_libpeghs_filename();
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        candidates.push(exe_dir.join(filename));
        candidates.push(exe_dir.join("shared").join(filename));
    }
    if let Some(home) = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
    {
        candidates.push(PathBuf::from(home).join(".local/lib").join(filename));
    }
    #[cfg(target_os = "macos")]
    candidates.push(PathBuf::from("/opt/homebrew/lib").join(filename));
    #[cfg(unix)]
    candidates.push(PathBuf::from("/usr/local/lib").join(filename));

    for path in candidates {
        if path.is_file()
            && let Ok(lib) = dlopen_and_bind(&path)
        {
            return Ok(lib);
        }
    }

    dlopen_and_bind(Path::new(filename)).map_err(|_| {
        cbor_diag_bag(
            0,
            format!(
                "could not locate `{filename}` via `--libpeghs`, `LIBPEGHS`, `PEGHS_LIB_DIR`, or standard library search paths"
            ),
        )
    })
}

fn format_warning_item(item: &JsonValue) -> String {
    match item {
        JsonValue::String(s) => s.clone(),
        JsonValue::Object(_) => {
            let msg = item
                .get("message")
                .and_then(JsonValue::as_str)
                .map_or_else(|| render_json(item), str::to_owned);
            let file = item.get("file").and_then(JsonValue::as_str);
            let line = item.get("line").and_then(JsonValue::as_u64);
            let col = item.get("column").and_then(JsonValue::as_u64);
            match (file, line, col) {
                (Some(f), Some(l), Some(c)) => format!("{f}:{l}:{c}: {msg}"),
                (None, Some(l), Some(c)) => format!("{l}:{c}: {msg}"),
                (Some(f), _, _) => format!("{f}: {msg}"),
                _ => msg,
            }
        }
        other => render_json(other),
    }
}

fn decode_load_warnings(diag_bytes: &[u8]) -> Result<Vec<String>, String> {
    if diag_bytes.is_empty() {
        return Ok(Vec::new());
    }
    let text = std::str::from_utf8(diag_bytes)
        .map_err(|e| format!("invalid UTF-8 in libpeghs warnings payload: {e}"))?;
    let val =
        parse_json(text).map_err(|e| format!("invalid JSON in libpeghs warnings payload: {e}"))?;
    let items = val
        .as_array()
        .ok_or_else(|| "expected JSON array for libpeghs warnings payload".to_owned())?;
    Ok(items.iter().map(format_warning_item).collect())
}

fn decode_load_errors(diag_bytes: &[u8]) -> DiagnosticBag {
    let mut bag = DiagnosticBag::new();
    let fallback = |msg: String| {
        let mut b = DiagnosticBag::new();
        b.push(Diagnostic::error(
            DiagnosticCode::from_static("E01014"),
            Span::new("<peg-grammar>", 1, 1, ByteRange::new(0, 0)),
            msg,
        ));
        b
    };

    if diag_bytes.is_empty() {
        return fallback("libpeghs failed to load grammar (empty diagnostics)".to_owned());
    }
    let Ok(text) = std::str::from_utf8(diag_bytes) else {
        return fallback("libpeghs returned non-UTF-8 grammar diagnostics".to_owned());
    };
    let Ok(val) = parse_json(text) else {
        return fallback(format!("libpeghs grammar error: {text}"));
    };
    let Some(items) = val.as_array() else {
        return fallback(format!("libpeghs grammar error: {text}"));
    };
    if items.is_empty() {
        return fallback("libpeghs failed to load grammar (empty diagnostic list)".to_owned());
    }

    for item in items {
        let file = item
            .get("file")
            .and_then(JsonValue::as_str)
            .unwrap_or("<peg-grammar>");
        let line = item
            .get("line")
            .and_then(JsonValue::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .filter(|&n| n >= 1)
            .unwrap_or(1);
        let column = item
            .get("column")
            .and_then(JsonValue::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .filter(|&n| n >= 1)
            .unwrap_or(1);
        let msg = item
            .get("message")
            .and_then(JsonValue::as_str)
            .map_or_else(|| render_json(item), str::to_owned);
        bag.push(Diagnostic::error(
            DiagnosticCode::from_static("E01014"),
            Span::new(file, line, column, ByteRange::new(0, 0)),
            msg,
        ));
    }
    bag
}

fn decode_load_bad_request(diag_bytes: &[u8]) -> DiagnosticBag {
    if let Ok(text) = std::str::from_utf8(diag_bytes)
        && let Ok(val) = parse_json(text)
        && let Some(reason) = val.get("error").and_then(JsonValue::as_str)
    {
        return cbor_diag_bag(0, format!("invalid libpeghs grammar request: {reason}"));
    }
    cbor_diag_bag(0, "invalid libpeghs grammar request (status 2)")
}

fn decode_non_utf8_parse_error(out_bytes: &[u8], format: PegPayloadFormat) -> DiagnosticBag {
    let parsed = match format {
        PegPayloadFormat::Cbor => parse_cbor(out_bytes).ok(),
        PegPayloadFormat::Json => std::str::from_utf8(out_bytes)
            .ok()
            .and_then(|s| parse_json(s).ok()),
    };

    if let Some(val) = parsed {
        let msg = val
            .get("error")
            .and_then(JsonValue::as_str)
            .unwrap_or("invalid UTF-8 input");
        let offset = val
            .get("offset")
            .and_then(JsonValue::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(0);
        let line = val
            .get("line")
            .and_then(JsonValue::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .filter(|&n| n >= 1)
            .unwrap_or(1);
        let column = val
            .get("column")
            .and_then(JsonValue::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .filter(|&n| n >= 1)
            .unwrap_or(1);
        let mut bag = DiagnosticBag::new();
        bag.push(Diagnostic::error(
            DiagnosticCode::from_static("E01014"),
            Span::new("<peg-input>", line, column, ByteRange::new(offset, offset)),
            msg,
        ));
        return bag;
    }

    cbor_diag_bag(0, "peghs_parse reported non-UTF-8 input (status 2)")
}

impl LibPegHs {
    /// Opens `libpeghs` according to explicit path, linked feature, environment variables,
    /// and standard platform library search paths.
    pub fn open(explicit: Option<&Path>) -> Result<Self, DiagnosticBag> {
        #[cfg(not(all(any(unix, windows), not(target_env = "musl"))))]
        {
            let _ = explicit;
            Err(cbor_diag_bag(
                0,
                "in-process `libpeghs` loading is not supported on this target platform",
            ))
        }

        #[cfg(all(any(unix, windows), not(target_env = "musl")))]
        {
            if let Some(path) = explicit {
                return dlopen_and_bind(path);
            }

            #[cfg(all(
                feature = "peghs",
                not(target_arch = "wasm32"),
                any(target_os = "macos", target_os = "linux")
            ))]
            {
                let vtable = linked_peghs::vtable();
                let version = read_version(vtable);
                Ok(Self {
                    inner: Arc::new(LibPegHsInner {
                        _dl: None,
                        vtable,
                        version,
                    }),
                })
            }

            #[cfg(not(all(
                feature = "peghs",
                not(target_arch = "wasm32"),
                any(target_os = "macos", target_os = "linux")
            )))]
            {
                open_from_env_and_defaults()
            }
        }
    }

    /// Returns the `peghs_version()` string reported by the loaded library.
    #[must_use]
    pub fn version(&self) -> &str {
        &self.inner.version
    }

    /// Compiles and loads a `.hpeg` grammar in memory with optional `entry` rule and `%import` sources.
    pub fn load_grammar(
        &self,
        grammar: &str,
        entry: Option<&str>,
        imports: &BTreeMap<String, String>,
    ) -> Result<LoadedPegGrammar, DiagnosticBag> {
        let entry_val = match entry {
            Some(e) => JsonValue::String(e.to_owned()),
            None => JsonValue::Null,
        };
        let imports_val = JsonValue::Object(
            imports
                .iter()
                .map(|(k, v)| (k.clone(), JsonValue::String(v.clone())))
                .collect(),
        );
        let request = render_json(&JsonValue::Object(vec![
            ("grammar".to_owned(), JsonValue::String(grammar.to_owned())),
            ("entry".to_owned(), entry_val),
            ("imports".to_owned(), imports_val),
        ]));
        let req_bytes = request.as_bytes();
        let req_ptr = if req_bytes.is_empty() {
            c"".as_ptr().cast::<u8>()
        } else {
            req_bytes.as_ptr()
        };

        let mut raw_grammar: *mut RawPegHsGrammar = std::ptr::null_mut();
        let mut diag_ptr: *mut u8 = std::ptr::null_mut();
        let mut diag_len: usize = 0;

        let rc = unsafe {
            (self.inner.vtable.peghs_grammar_load)(
                req_ptr,
                req_bytes.len(),
                &raw mut raw_grammar,
                &raw mut diag_ptr,
                &raw mut diag_len,
            )
        };

        let _diag_guard = PegHsBytesGuard {
            ptr: diag_ptr,
            free_fn: self.inner.vtable.peghs_free,
        };
        let mut grammar_guard = PegHsGrammarGuard {
            ptr: raw_grammar,
            free_fn: self.inner.vtable.peghs_grammar_free,
        };

        let diag_bytes: &[u8] = if diag_ptr.is_null() || diag_len == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(diag_ptr, diag_len) }
        };

        match rc {
            0 => {
                if grammar_guard.ptr.is_null() {
                    return Err(cbor_diag_bag(
                        0,
                        "peghs_grammar_load returned status 0 with null grammar handle",
                    ));
                }
                let warnings =
                    decode_load_warnings(diag_bytes).map_err(|msg| cbor_diag_bag(0, msg))?;
                let raw = grammar_guard.disarm();
                Ok(LoadedPegGrammar {
                    lib: Arc::new(self.clone()),
                    raw,
                    warnings,
                    cst_format_rejected: std::sync::atomic::AtomicBool::new(false),
                })
            }
            1 => Err(decode_load_errors(diag_bytes)),
            2 => Err(decode_load_bad_request(diag_bytes)),
            -1 => Err(cbor_diag_bag(
                0,
                "peghs_grammar_load failed: invalid argument (-1)",
            )),
            -2 => Err(cbor_diag_bag(
                0,
                "peghs_grammar_load failed: Haskell runtime exception (-2)",
            )),
            other => Err(cbor_diag_bag(
                0,
                format!("peghs_grammar_load failed with unexpected status {other}"),
            )),
        }
    }
}

/// Why `peghs_parse` gave no value: -1 (invalid argument, which an older libpeghs also
/// returns for an unknown format), or a failure with its diagnostics.
enum Rejected {
    InvalidArgument,
    Bag(DiagnosticBag),
}

impl Rejected {
    fn into_bag(self) -> DiagnosticBag {
        match self {
            Self::InvalidArgument => cbor_diag_bag(0, "peghs_parse failed: invalid argument (-1)"),
            Self::Bag(bag) => bag,
        }
    }
}

impl LoadedPegGrammar {
    /// Returns any grammar-load warnings emitted when compiling this `.hpeg` grammar.
    #[must_use]
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// Parses UTF-8 input bytes into `{ cst, ast, errors }` using CBOR (`PEGHS_CBOR`).
    pub fn parse_cbor_bytes(&self, input: &[u8]) -> Result<PegParseOutput, DiagnosticBag> {
        self.parse_bytes(input, PegPayloadFormat::Cbor)
    }

    /// Parses UTF-8 input bytes into `{ cst, ast: null, errors }` with `PEGHS_CBOR_CST`
    /// (Emet ADR 0072). When `peghs_parse` returns -1 (a libpeghs older than peg-hs ADR
    /// 0135), the input is parsed again with `PEGHS_CBOR`, and this grammar uses
    /// `PEGHS_CBOR` from then on.
    pub fn parse_cst_cbor_bytes(&self, input: &[u8]) -> Result<PegParseOutput, DiagnosticBag> {
        self.parse_cst_with(input, decode_peg_cbor)
    }

    /// Whether `peghs_parse` rejected `PEGHS_CBOR_CST` for this grammar, so that
    /// [`Self::parse_cst_cbor_bytes`] uses `PEGHS_CBOR`.
    #[must_use]
    pub fn cst_format_rejected(&self) -> bool {
        self.cst_format_rejected
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The CBOR payload that [`Self::parse_cst_cbor_bytes`] decodes, as bytes.
    pub fn parse_cbor_payload(&self, input: &[u8]) -> Result<Vec<u8>, DiagnosticBag> {
        self.parse_cst_with(input, |bytes| Ok(bytes.to_vec()))
    }

    fn parse_cst_with<T>(
        &self,
        input: &[u8],
        decode: impl Fn(&[u8]) -> Result<T, DiagnosticBag>,
    ) -> Result<T, DiagnosticBag> {
        use std::sync::atomic::Ordering;
        if !self.cst_format_rejected.load(Ordering::Relaxed) {
            match self.parse_bytes_with(input, PEGHS_CBOR_CST, PegPayloadFormat::Cbor, &decode) {
                Err(Rejected::InvalidArgument) => {
                    self.cst_format_rejected.store(true, Ordering::Relaxed);
                }
                other => return other.map_err(Rejected::into_bag),
            }
        }
        self.parse_bytes_with(input, PEGHS_CBOR, PegPayloadFormat::Cbor, &decode)
            .map_err(Rejected::into_bag)
    }

    /// Parses UTF-8 input bytes using the requested [`PegPayloadFormat`].
    pub fn parse_bytes(
        &self,
        input: &[u8],
        format: PegPayloadFormat,
    ) -> Result<PegParseOutput, DiagnosticBag> {
        let c_format = match format {
            PegPayloadFormat::Json => PEGHS_JSON,
            PegPayloadFormat::Cbor => PEGHS_CBOR,
        };
        self.parse_bytes_with(input, c_format, format, &|bytes| {
            decode_peg_payload(bytes, format)
        })
        .map_err(Rejected::into_bag)
    }

    fn parse_bytes_with<T>(
        &self,
        input: &[u8],
        c_format: c_int,
        format: PegPayloadFormat,
        decode: &dyn Fn(&[u8]) -> Result<T, DiagnosticBag>,
    ) -> Result<T, Rejected> {
        let in_ptr = if input.is_empty() {
            c"".as_ptr().cast::<u8>()
        } else {
            input.as_ptr()
        };

        let mut out_ptr: *mut u8 = std::ptr::null_mut();
        let mut out_len: usize = 0;
        let rc = unsafe {
            (self.lib.inner.vtable.peghs_parse)(
                self.raw,
                in_ptr,
                input.len(),
                c_format,
                &raw mut out_ptr,
                &raw mut out_len,
            )
        };

        let _out_guard = PegHsBytesGuard {
            ptr: out_ptr,
            free_fn: self.lib.inner.vtable.peghs_free,
        };
        let out_bytes: &[u8] = if out_ptr.is_null() || out_len == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(out_ptr, out_len) }
        };

        match rc {
            0 | 1 => {
                if out_ptr.is_null() || out_len == 0 {
                    return Err(Rejected::Bag(cbor_diag_bag(
                        0,
                        format!("peghs_parse returned status {rc} with empty or null payload"),
                    )));
                }
                decode(out_bytes).map_err(Rejected::Bag)
            }
            2 => Err(Rejected::Bag(decode_non_utf8_parse_error(
                out_bytes, format,
            ))),
            -1 => Err(Rejected::InvalidArgument),
            -2 => Err(Rejected::Bag(cbor_diag_bag(
                0,
                "peghs_parse failed: Haskell runtime exception (-2)",
            ))),
            other => Err(Rejected::Bag(cbor_diag_bag(
                0,
                format!("peghs_parse failed with unexpected status {other}"),
            ))),
        }
    }

    /// Parses `input` with CBOR, records syntax errors as diagnostics, and lowers AST into [`Module`].
    pub fn parse_str_to_module(
        &self,
        file: &str,
        input: &str,
        bag: &mut DiagnosticBag,
    ) -> Option<Module> {
        match self.parse_cbor_bytes(input.as_bytes()) {
            Ok(peg_out) => peg_ast_to_module(file, &peg_out, bag),
            Err(err_bag) => {
                bag.extend_bag(err_bag);
                None
            }
        }
    }
}

fn cbor_diag_bag(offset: usize, message: impl Into<String>) -> DiagnosticBag {
    let mut bag = DiagnosticBag::new();
    bag.push(Diagnostic::error(
        DiagnosticCode::from_static("E01014"),
        Span::new("<peg-cbor>", 1, 1, ByteRange::new(offset, offset)),
        message,
    ));
    bag
}

/// Detects whether raw `peg-hs parse` output bytes are JSON (`{ ... }`) or CBOR.
#[must_use]
pub fn detect_peg_payload_format(bytes: &[u8]) -> PegPayloadFormat {
    let first_non_ws = bytes
        .iter()
        .copied()
        .find(|b| !matches!(b, b' ' | b'\t' | b'\n' | b'\r'));
    if first_non_ws == Some(b'{') {
        PegPayloadFormat::Json
    } else {
        PegPayloadFormat::Cbor
    }
}

/// Decodes a `peg-hs` rc8 CBOR payload into [`PegParseOutput`], reporting errors with `E01014`.
///
/// The payload is read without recursion and without a nesting limit (Emet ADR 0068).
///
/// A payload without syntax errors in the form that peg-hs writes is read straight into the
/// syntax tree. Every other payload, including each malformed one, is read by way of
/// [`JsonValue`], which also gives the diagnostics.
pub fn decode_peg_cbor(bytes: &[u8]) -> Result<PegParseOutput, DiagnosticBag> {
    if let Some(cst) = crate::cst_cbor::decode_clean_cst(bytes) {
        return Ok(PegParseOutput {
            cst,
            ast: None,
            errors: Vec::new(),
        });
    }
    decode_peg_cbor_generally(bytes)
}

/// [`decode_peg_cbor`] by way of [`JsonValue`]: any order of members, an AST, syntax
/// errors, and the diagnostics of a malformed payload.
pub(crate) fn decode_peg_cbor_generally(bytes: &[u8]) -> Result<PegParseOutput, DiagnosticBag> {
    decode_cbor_root(parse_unbounded_cbor(bytes))
}

fn decode_cbor_root(root: Result<JsonValue, CborError>) -> Result<PegParseOutput, DiagnosticBag> {
    let root = match root {
        Ok(v) => v,
        Err(err) => {
            return Err(cbor_diag_bag(
                err.offset,
                format!("invalid CBOR: {}", err.message),
            ));
        }
    };

    let decoded = decode_root(&root).map_err(|msg| cbor_diag_bag(0, msg));
    drop_json_iteratively(root);
    decoded
}

/// Decodes a `peg-hs` payload using an explicit [`PegPayloadFormat`].
pub fn decode_peg_payload(
    bytes: &[u8],
    format: PegPayloadFormat,
) -> Result<PegParseOutput, DiagnosticBag> {
    match format {
        PegPayloadFormat::Json => match std::str::from_utf8(bytes) {
            Ok(s) => decode_peg_json(s),
            Err(err) => {
                let mut bag = DiagnosticBag::new();
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E01012"),
                    Span::new(
                        "<peg-json>",
                        1,
                        1,
                        ByteRange::new(err.valid_up_to(), err.valid_up_to()),
                    ),
                    format!("invalid UTF-8 in peg-hs JSON payload: {err}"),
                ));
                Err(bag)
            }
        },
        PegPayloadFormat::Cbor => decode_peg_cbor(bytes),
    }
}

/// Decodes a `peg-hs` payload by auto-detecting JSON vs CBOR from its leading byte.
pub fn decode_peg_auto(bytes: &[u8]) -> Result<PegParseOutput, DiagnosticBag> {
    decode_peg_payload(bytes, detect_peg_payload_format(bytes))
}

/// Extracts `--peg-hs <PATH>` / `--peg-hs=<PATH>` and `--libpeghs <PATH>` / `--libpeghs=<PATH>`
/// from CLI arguments if present.
pub fn parse_peg_hs_flag(args: &[String]) -> Result<(PegHsConfig, Vec<String>), DiagnosticBag> {
    let mut cfg = PegHsConfig::default();
    let mut rest = Vec::with_capacity(args.len());
    let mut idx = 0usize;
    while idx < args.len() {
        let arg = args[idx].as_str();
        if arg == "--peg-hs" {
            let Some(val) = args.get(idx + 1) else {
                return Err(cbor_diag_bag(0, "`--peg-hs` requires a binary path"));
            };
            if val.trim().is_empty() {
                return Err(cbor_diag_bag(0, "`--peg-hs` path must not be empty"));
            }
            cfg.peg_hs_path = Some(PathBuf::from(val));
            idx += 2;
        } else if let Some(val) = arg.strip_prefix("--peg-hs=") {
            if val.trim().is_empty() {
                return Err(cbor_diag_bag(0, "`--peg-hs=` path must not be empty"));
            }
            cfg.peg_hs_path = Some(PathBuf::from(val));
            idx += 1;
        } else if arg == "--libpeghs" {
            let Some(val) = args.get(idx + 1) else {
                return Err(cbor_diag_bag(0, "`--libpeghs` requires a library path"));
            };
            if val.trim().is_empty() {
                return Err(cbor_diag_bag(0, "`--libpeghs` path must not be empty"));
            }
            cfg.libpeghs_path = Some(PathBuf::from(val));
            idx += 2;
        } else if let Some(val) = arg.strip_prefix("--libpeghs=") {
            if val.trim().is_empty() {
                return Err(cbor_diag_bag(0, "`--libpeghs=` path must not be empty"));
            }
            cfg.libpeghs_path = Some(PathBuf::from(val));
            idx += 1;
        } else {
            rest.push(args[idx].clone());
            idx += 1;
        }
    }
    Ok((cfg, rest))
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            let exe = dir.join(format!("{name}.exe"));
            if exe.is_file() {
                return Some(exe);
            }
        }
    }
    None
}

fn validate_candidate_bin(candidate: &Path, source: &str) -> Result<PathBuf, DiagnosticBag> {
    let has_separator = candidate.components().count() > 1;
    if has_separator {
        if candidate.is_file() {
            return Ok(candidate.to_path_buf());
        }
        #[cfg(windows)]
        if candidate.extension().is_none() {
            let exe = candidate.with_extension("exe");
            if exe.is_file() {
                return Ok(exe);
            }
        }
        return Err(cbor_diag_bag(
            0,
            format!(
                "`peg-hs` binary from {source} not found at `{}`",
                candidate.display()
            ),
        ));
    }
    if candidate.is_file() {
        return Ok(candidate.to_path_buf());
    }
    #[cfg(windows)]
    if candidate.extension().is_none() {
        let exe = candidate.with_extension("exe");
        if exe.is_file() {
            return Ok(exe);
        }
    }
    if let Some(name) = candidate.to_str()
        && let Some(found) = find_in_path(name)
    {
        return Ok(found);
    }
    Err(cbor_diag_bag(
        0,
        format!(
            "`peg-hs` binary `{}` from {source} was not found",
            candidate.display()
        ),
    ))
}

/// Resolves the `peg-hs` executable from `--peg-hs`, `PEG_HS`, or `PATH`.
pub fn resolve_peg_hs_bin(explicit: Option<&Path>) -> Result<PathBuf, DiagnosticBag> {
    if let Some(path) = explicit {
        return validate_candidate_bin(path, "`--peg-hs`");
    }
    if let Some(env_val) = std::env::var_os("PEG_HS")
        && !env_val.is_empty()
    {
        return validate_candidate_bin(Path::new(&env_val), "`PEG_HS`");
    }
    find_in_path("peg-hs").ok_or_else(|| {
        cbor_diag_bag(
            0,
            "could not locate `peg-hs` binary via `--peg-hs`, `PEG_HS`, or `PATH`",
        )
    })
}

fn validate_peg_import_path(raw: &str) -> Result<(), DiagnosticBag> {
    if raw.is_empty()
        || raw.starts_with('/')
        || raw.ends_with('/')
        || raw.contains('\\')
        || raw.bytes().any(|b| b.is_ascii_whitespace() || b == 0)
        || !raw.ends_with(".hpeg")
    {
        return Err(cbor_diag_bag(
            0,
            format!("invalid `%import` path `{raw}`: expected relative `.hpeg` path"),
        ));
    }
    for seg in raw.split('/') {
        let valid_seg = !seg.is_empty()
            && seg != "."
            && seg != ".."
            && seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'));
        if !valid_seg {
            return Err(cbor_diag_bag(
                0,
                format!("invalid `%import` path component `{seg}` in `{raw}`"),
            ));
        }
    }
    Ok(())
}

fn scan_import_directives(source: &str) -> Result<Vec<String>, DiagnosticBag> {
    let mut found = Vec::new();
    let mut in_haskell_block = false;
    for line in source.lines() {
        let trimmed = line.trim();
        if in_haskell_block {
            if trimmed.contains("}%") {
                in_haskell_block = false;
            }
            continue;
        }
        if trimmed.starts_with("%{") && !trimmed.contains("}%") {
            in_haskell_block = true;
            continue;
        }
        let Some(after) = trimmed.strip_prefix("%import") else {
            continue;
        };
        if !after.starts_with([' ', '\t']) && !after.is_empty() {
            continue;
        }
        let raw = after.split("--").next().unwrap_or("").trim();
        validate_peg_import_path(raw)?;
        found.push(raw.to_owned());
    }
    Ok(found)
}

fn read_contained_import(root_dir: &Path, raw: &str) -> Result<String, DiagnosticBag> {
    validate_peg_import_path(raw)?;
    let mut cur = root_dir.to_path_buf();
    for seg in raw.split('/') {
        cur.push(seg);
        let meta = fs::symlink_metadata(&cur).map_err(|err| {
            cbor_diag_bag(
                0,
                format!(
                    "failed to inspect `%import {raw}` at `{}`: {err}",
                    cur.display()
                ),
            )
        })?;
        if meta.file_type().is_symlink() {
            return Err(cbor_diag_bag(
                0,
                format!(
                    "`%import {raw}` must not traverse symlinks (`{}`)",
                    cur.display()
                ),
            ));
        }
    }
    let meta = fs::symlink_metadata(&cur).map_err(|err| {
        cbor_diag_bag(
            0,
            format!(
                "failed to stat `%import {raw}` at `{}`: {err}",
                cur.display()
            ),
        )
    })?;
    if !meta.is_file() {
        return Err(cbor_diag_bag(
            0,
            format!(
                "`%import {raw}` at `{}` is not a regular file",
                cur.display()
            ),
        ));
    }
    fs::read_to_string(&cur).map_err(|err| {
        cbor_diag_bag(
            0,
            format!(
                "failed to read `%import {raw}` at `{}`: {err}",
                cur.display()
            ),
        )
    })
}

fn collect_peg_imports(
    root_dir: &Path,
    root_grammar: &str,
) -> Result<BTreeMap<String, String>, DiagnosticBag> {
    let mut imports = BTreeMap::new();
    let mut queue = VecDeque::new();
    for imp in scan_import_directives(root_grammar)? {
        queue.push_back(imp);
    }
    while let Some(rel) = queue.pop_front() {
        if imports.contains_key(&rel) {
            continue;
        }
        let content = read_contained_import(root_dir, &rel)?;
        for nested in scan_import_directives(&content)? {
            if !imports.contains_key(&nested) {
                queue.push_back(nested);
            }
        }
        imports.insert(rel, content);
    }
    Ok(imports)
}

fn run_inprocess_libpeghs(
    lib: &LibPegHs,
    grammar_path: &Path,
    input_path: &Path,
    config: &PegHsConfig,
) -> Result<PegParseOutput, DiagnosticBag> {
    let grammar_src = fs::read_to_string(grammar_path).map_err(|err| {
        cbor_diag_bag(
            0,
            format!(
                "failed to read grammar file `{}`: {err}",
                grammar_path.display()
            ),
        )
    })?;
    let input_bytes = fs::read(input_path).map_err(|err| {
        cbor_diag_bag(
            0,
            format!(
                "failed to read input file `{}`: {err}",
                input_path.display()
            ),
        )
    })?;
    let root_dir = match grammar_path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let imports = collect_peg_imports(root_dir, &grammar_src)?;
    let loaded = lib.load_grammar(&grammar_src, config.entry.as_deref(), &imports)?;
    loaded.parse_cbor_bytes(&input_bytes)
}

fn env_libpeghs_explicitly_set() -> bool {
    std::env::var_os("LIBPEGHS").is_some_and(|v| !v.is_empty())
        || std::env::var_os("PEGHS_LIB_DIR").is_some_and(|v| !v.is_empty())
}

/// Runs `peg-hs parse --format cbor` on files already on disk (Emet ADR 0063).
pub fn run_peg_hs_cli_on_file(
    grammar_path: &Path,
    input_path: &Path,
    config: &PegHsConfig,
) -> Result<PegParseOutput, DiagnosticBag> {
    run_external_peg_hs_cli(grammar_path, input_path, config)
}

fn run_external_peg_hs_cli(
    grammar_path: &Path,
    input_path: &Path,
    config: &PegHsConfig,
) -> Result<PegParseOutput, DiagnosticBag> {
    let bin = resolve_peg_hs_bin(config.peg_hs_path.as_deref())?;
    let mut cmd = Command::new(&bin);
    cmd.args(["parse", "--format", "cbor"]);
    if config.interpret {
        cmd.arg("--interpret");
    }
    if let Some(entry) = &config.entry {
        cmd.args(["--entry", entry]);
    }
    for ghc_arg in &config.ghc_args {
        cmd.args(["--ghc-arg", ghc_arg]);
    }
    cmd.arg(grammar_path).arg(input_path);

    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|err| {
        cbor_diag_bag(
            0,
            format!("failed to execute `peg-hs` at `{}`: {err}", bin.display()),
        )
    })?;

    let mut stderr = child.stderr.take().expect("stderr is piped");
    let stderr_reader = std::thread::Builder::new().spawn(move || {
        let mut bytes = Vec::new();
        stderr.read_to_end(&mut bytes).map(|_| bytes)
    });
    let stderr_reader = match stderr_reader {
        Ok(reader) => reader,
        Err(err) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(cbor_diag_bag(
                0,
                format!("failed to read `peg-hs` stderr: {err}"),
            ));
        }
    };

    let mut stdout = BufReader::new(child.stdout.take().expect("stdout is piped"));
    let (has_output, decoded) = loop {
        match stdout.fill_buf() {
            Ok(prefix) => {
                break (
                    !prefix.is_empty(),
                    decode_cbor_root(parse_unbounded_cbor_reader(&mut stdout)),
                );
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => {
                break (
                    false,
                    Err(cbor_diag_bag(
                        0,
                        format!("failed to read `peg-hs` stdout: {err}"),
                    )),
                );
            }
        }
    };
    // On a decoding failure the child may still be writing. Drain the rest before waiting.
    let drained = io::copy(&mut stdout, &mut io::sink());
    drop(stdout);
    let status = child.wait();
    let stderr = stderr_reader.join();

    let status =
        status.map_err(|err| cbor_diag_bag(0, format!("failed to wait for `peg-hs`: {err}")))?;
    let stderr = stderr
        .map_err(|_| cbor_diag_bag(0, "failed to read `peg-hs` stderr".to_owned()))?
        .map_err(|err| cbor_diag_bag(0, format!("failed to read `peg-hs` stderr: {err}")))?;
    drained.map_err(|err| cbor_diag_bag(0, format!("failed to read `peg-hs` stdout: {err}")))?;

    let stderr_text = String::from_utf8_lossy(&stderr);
    let stderr_text = stderr_text.trim();
    if status.success() {
        return decoded.map_err(|mut bag| {
            if !stderr_text.is_empty() {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E01014"),
                    Span::new("<peg-cbor>", 1, 1, ByteRange::new(0, 0)),
                    format!("`peg-hs` stderr: {stderr_text}"),
                ));
            }
            bag
        });
    }

    // `peg-hs parse --format cbor` exits with code 1 while still writing a recovering
    // `{ cst, ast, errors }` CBOR payload to stdout when input has syntax errors.
    if status.code() == Some(1) && has_output {
        return decoded.map_err(|_| {
            let detail = if stderr_text.is_empty() {
                "invalid CBOR output on exit status 1"
            } else {
                stderr_text
            };
            cbor_diag_bag(0, format!("`peg-hs parse --format cbor` failed: {detail}"))
        });
    }

    let code_desc = status
        .code()
        .map_or_else(|| "signal".to_owned(), |c| c.to_string());
    let detail = if stderr_text.is_empty() {
        format!("exit status {code_desc} with empty stderr")
    } else {
        stderr_text.to_owned()
    };
    Err(cbor_diag_bag(
        0,
        format!("`peg-hs parse --format cbor` exited with {code_desc}: {detail}"),
    ))
}

/// Parses `input_path` using `grammar_path` via `libpeghs` (in-process) or external `peg-hs` CLI,
/// decoding the CBOR output or reporting errors as `E01014`.
pub fn run_peg_hs_parse_cbor(
    grammar_path: &Path,
    input_path: &Path,
    config: &PegHsConfig,
) -> Result<PegParseOutput, DiagnosticBag> {
    if let Some(explicit_lib) = config.libpeghs_path.as_deref() {
        let lib = LibPegHs::open(Some(explicit_lib))?;
        return run_inprocess_libpeghs(&lib, grammar_path, input_path, config);
    }

    if config.peg_hs_path.is_some() {
        return run_external_peg_hs_cli(grammar_path, input_path, config);
    }

    match LibPegHs::open(None) {
        Ok(lib) => run_inprocess_libpeghs(&lib, grammar_path, input_path, config),
        Err(err) => {
            if env_libpeghs_explicitly_set() {
                Err(err)
            } else {
                run_external_peg_hs_cli(grammar_path, input_path, config)
            }
        }
    }
}

/// Parses `input` with an arbitrary `.hpeg` `grammar_source` into raw `peg-hs` CBOR CST bytes,
/// reusing `libpeghs` (`dlopen`) when available and falling back to the `peg-hs` CLI.
pub fn parse_grammar_cbor_bytes(grammar_source: &str, input: &str) -> Result<Vec<u8>, String> {
    use std::sync::Mutex;

    static GRAMMAR_CACHE: std::sync::OnceLock<Mutex<BTreeMap<u64, Arc<LoadedPegGrammar>>>> =
        std::sync::OnceLock::new();
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    let diag_to_string = |bag: DiagnosticBag| -> String {
        bag.resolve()
            .iter()
            .map(Diagnostic::message)
            .collect::<Vec<_>>()
            .join("; ")
    };

    let hash = crate::cst::source_hash(grammar_source);
    let cache = GRAMMAR_CACHE.get_or_init(|| Mutex::new(BTreeMap::new()));
    let cached = cache.lock().ok().and_then(|map| map.get(&hash).cloned());
    if let Some(grammar) = cached {
        return grammar
            .parse_cbor_payload(input.as_bytes())
            .map_err(diag_to_string);
    }

    match LibPegHs::open(None) {
        Ok(lib) => {
            let loaded = Arc::new(
                lib.load_grammar(grammar_source, None, &BTreeMap::new())
                    .map_err(diag_to_string)?,
            );
            if let Ok(mut map) = cache.lock() {
                map.entry(hash).or_insert_with(|| Arc::clone(&loaded));
            }
            loaded
                .parse_cbor_payload(input.as_bytes())
                .map_err(diag_to_string)
        }
        Err(err) => {
            if env_libpeghs_explicitly_set() {
                return Err(diag_to_string(err));
            }
            let bin = resolve_peg_hs_bin(None).map_err(diag_to_string)?;
            let dir = std::env::temp_dir().join("emet-grammar");
            fs::create_dir_all(&dir)
                .map_err(|e| format!("cannot create `{}`: {e}", dir.display()))?;
            let grammar_path = dir.join(format!("Grammar-{hash:016x}.hpeg"));
            if fs::read_to_string(&grammar_path).ok().as_deref() != Some(grammar_source) {
                let tmp = dir.join(format!(
                    ".Grammar-{}-{}.tmp",
                    std::process::id(),
                    SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                ));
                fs::write(&tmp, grammar_source)
                    .and_then(|()| fs::rename(&tmp, &grammar_path))
                    .map_err(|e| {
                        let _ = fs::remove_file(&tmp);
                        format!("cannot write `{}`: {e}", grammar_path.display())
                    })?;
            }
            let input_path = std::env::temp_dir().join(format!(
                "emet-hs-parse-{}-{}.hs",
                std::process::id(),
                SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            fs::write(&input_path, input)
                .map_err(|e| format!("cannot write `{}`: {e}", input_path.display()))?;
            let out = Command::new(&bin)
                .args(["parse", "--format", "cbor", "--interpret"])
                .arg(&grammar_path)
                .arg(&input_path)
                .stdin(Stdio::null())
                .output();
            let _ = fs::remove_file(&input_path);
            let out = out.map_err(|e| format!("failed to execute `{}`: {e}", bin.display()))?;
            if out.status.success() || (out.status.code() == Some(1) && !out.stdout.is_empty()) {
                Ok(out.stdout)
            } else {
                let stderr_text = String::from_utf8_lossy(&out.stderr);
                Err(format!(
                    "`peg-hs parse --format cbor --interpret` failed: {}",
                    stderr_text.trim()
                ))
            }
        }
    }
}

fn decode_root(root: &JsonValue) -> Result<PegParseOutput, String> {
    let cst_val = root.get("cst").ok_or("missing top-level `cst` member")?;
    let ast_val = root.get("ast").ok_or("missing top-level `ast` member")?;
    let errs_val = root
        .get("errors")
        .and_then(JsonValue::as_array)
        .ok_or("missing or non-array top-level `errors` member")?;

    let cst = decode_cst(cst_val)?;
    let ast = if ast_val.is_null() {
        None
    } else {
        Some(decode_ast(ast_val)?)
    };
    let mut errors = Vec::with_capacity(errs_val.len());
    for err in errs_val {
        errors.push(decode_syntax_error(err)?);
    }

    Ok(PegParseOutput { cst, ast, errors })
}

fn decode_pos(val: &JsonValue) -> Result<PegPos, String> {
    let offset = val
        .get("offset")
        .and_then(JsonValue::as_u64)
        .ok_or("missing `offset` in position")? as usize;
    let line = val
        .get("line")
        .and_then(JsonValue::as_u64)
        .ok_or("missing `line` in position")? as usize;
    let column = val
        .get("column")
        .and_then(JsonValue::as_u64)
        .ok_or("missing `column` in position")? as usize;
    Ok(PegPos {
        offset,
        line,
        column,
    })
}

fn decode_range(val: &JsonValue) -> Result<PegRange, String> {
    let start = val
        .get("start")
        .ok_or_else(|| "missing `start` in range".to_owned())
        .and_then(decode_pos)?;
    let end = val
        .get("end")
        .ok_or_else(|| "missing `end` in range".to_owned())
        .and_then(decode_pos)?;
    Ok(PegRange { start, end })
}

fn decode_opt_str(val: Option<&JsonValue>, field: &str) -> Result<Option<String>, String> {
    match val {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::String(s)) => Ok(Some(s.clone())),
        _ => Err(format!("expected string or null for `{field}`")),
    }
}

/// Decodes a syntax tree of any depth without recursion (Emet ADR 0068).
fn decode_cst(root: &JsonValue) -> Result<CstNode, String> {
    let mut open: Vec<(CstNode, std::slice::Iter<'_, JsonValue>)> = Vec::new();
    let mut val = root;
    loop {
        let (node, kids) = decode_cst_head(val)?;
        match kids {
            Some(kids) if !kids.is_empty() => open.push((node, kids.iter())),
            _ => match open.last_mut() {
                Some((parent, _)) => parent.children.push(node),
                None => return Ok(node),
            },
        }
        val = loop {
            let Some((_, rest)) = open.last_mut() else {
                unreachable!("a node is open while its children are read")
            };
            if let Some(next) = rest.next() {
                break next;
            }
            let Some((done, _)) = open.pop() else {
                unreachable!("a node is open while its children are read")
            };
            match open.last_mut() {
                Some((parent, _)) => parent.children.push(done),
                None => return Ok(done),
            }
        };
    }
}

/// One syntax tree node without its children, and the children to decode.
fn decode_cst_head(val: &JsonValue) -> Result<(CstNode, Option<&[JsonValue]>), String> {
    let ty_str = val
        .get("type")
        .and_then(JsonValue::as_str)
        .ok_or("missing CST `type`")?;
    let node_type = match ty_str {
        "rule" => CstElementType::Rule,
        "error" => CstElementType::Error,
        "token" => CstElementType::Token,
        other => return Err(format!("unknown CST element type `{other}`")),
    };
    let kind = val
        .get("kind")
        .and_then(JsonValue::as_str)
        .ok_or("missing CST `kind`")?
        .to_owned();
    let label = decode_opt_str(val.get("label"), "label")?;
    let range = val
        .get("range")
        .ok_or_else(|| "missing CST `range`".to_owned())
        .and_then(decode_range)?;

    let (kids, text) = match node_type {
        CstElementType::Rule | CstElementType::Error => {
            let arr = val
                .get("children")
                .and_then(JsonValue::as_array)
                .ok_or("missing `children` on CST node")?;
            (Some(arr), None)
        }
        CstElementType::Token => {
            let txt = val
                .get("text")
                .and_then(JsonValue::as_str)
                .ok_or("missing `text` on CST token")?
                .to_owned();
            (None, Some(txt))
        }
    };

    Ok((
        CstNode {
            node_type,
            kind,
            label,
            range,
            children: Vec::with_capacity(kids.map_or(0, <[JsonValue]>::len)),
            text,
        },
        kids,
    ))
}

fn decode_syntax_error(val: &JsonValue) -> Result<PegSyntaxError, String> {
    let range = val
        .get("range")
        .ok_or_else(|| "missing `range` in peg error".to_owned())
        .and_then(decode_range)?;
    let label = decode_opt_str(val.get("label"), "label")?;
    let message = decode_opt_str(val.get("message"), "message")?;
    let rendered = val
        .get("rendered")
        .and_then(JsonValue::as_str)
        .ok_or("missing `rendered` in peg error")?
        .to_owned();
    let exp_arr = val
        .get("expected")
        .and_then(JsonValue::as_array)
        .ok_or("missing `expected` array in peg error")?;
    let mut expected = Vec::with_capacity(exp_arr.len());
    for item in exp_arr {
        let kind = item
            .get("kind")
            .and_then(JsonValue::as_str)
            .ok_or("missing `kind` in expected item")?
            .to_owned();
        let text = decode_opt_str(item.get("text"), "text")?;
        expected.push(PegExpected { kind, text });
    }
    Ok(PegSyntaxError {
        range,
        label,
        message,
        expected,
        rendered,
    })
}

/// Decodes an AST value of any depth without recursion (Emet ADR 0068).
fn decode_ast(root: &JsonValue) -> Result<AstValue, String> {
    let mut open: Vec<(AstValue, std::slice::Iter<'_, JsonValue>)> = Vec::new();
    let mut val = root;
    loop {
        let (node, kids) = decode_ast_head(val)?;
        match kids {
            Some(kids) if !kids.is_empty() => open.push((node, kids.iter())),
            _ => match open.last_mut() {
                Some((parent, _)) => parent.push_child(node),
                None => return Ok(node),
            },
        }
        val = loop {
            let Some((_, rest)) = open.last_mut() else {
                unreachable!("a value is open while its items are read")
            };
            if let Some(next) = rest.next() {
                break next;
            }
            let Some((done, _)) = open.pop() else {
                unreachable!("a value is open while its items are read")
            };
            match open.last_mut() {
                Some((parent, _)) => parent.push_child(done),
                None => return Ok(done),
            }
        };
    }
}

/// One AST value without its items, and the items to decode.
fn decode_ast_head(val: &JsonValue) -> Result<(AstValue, Option<&[JsonValue]>), String> {
    match val {
        JsonValue::Null => Ok((AstValue::Null, None)),
        JsonValue::String(s) => Ok((AstValue::Text(s.clone()), None)),
        JsonValue::Array(items) => Ok((
            AstValue::List(Vec::with_capacity(items.len())),
            Some(items.as_slice()),
        )),
        JsonValue::Object(_) => {
            let ty = val
                .get("type")
                .and_then(JsonValue::as_str)
                .ok_or("missing `type` in AST node")?
                .to_owned();
            let constructor = val
                .get("constructor")
                .and_then(JsonValue::as_str)
                .ok_or("missing `constructor` in AST node")?
                .to_owned();
            let fields_arr = val
                .get("fields")
                .and_then(JsonValue::as_array)
                .ok_or("missing `fields` array in AST node")?;
            Ok((
                AstValue::Node {
                    ty,
                    constructor,
                    fields: Vec::with_capacity(fields_arr.len()),
                },
                Some(fields_arr),
            ))
        }
        other => Err(format!("unexpected JSON value in AST: {other:?}")),
    }
}

/// Converts a decoded [`PegParseOutput`] into Emet's core [`Module`] AST.
pub fn peg_ast_to_module(
    file: &str,
    peg: &PegParseOutput,
    bag: &mut DiagnosticBag,
) -> Option<Module> {
    if !peg.errors.is_empty() {
        for err in &peg.errors {
            let msg = err.message.clone().unwrap_or_else(|| err.rendered.clone());
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E01009"),
                err.range.to_span(file),
                msg,
            ));
        }
        return None;
    }

    let Some(ast) = &peg.ast else {
        bag.push(Diagnostic::error(
            DiagnosticCode::from_static("E01012"),
            peg.cst.range.to_span(file),
            "peg-hs JSON has empty `ast` despite no syntax errors",
        ));
        return None;
    };

    match convert_module(ast, bag, file) {
        Ok(m) => Some(m),
        Err(msg) => {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E01012"),
                peg.cst.range.to_span(file),
                msg,
            ));
            None
        }
    }
}

fn zero_span() -> ByteRange {
    ByteRange::new(0, 0)
}

fn ast_text(v: &AstValue) -> Result<&str, String> {
    match v {
        AstValue::Text(s) => Ok(s.as_str()),
        _ => Err(format!("expected AST text, found {v:?}")),
    }
}

fn ast_list(v: &AstValue) -> Result<&[AstValue], String> {
    match v {
        AstValue::List(xs) => Ok(xs.as_slice()),
        _ => Err(format!("expected AST list, found {v:?}")),
    }
}

fn convert_module(ast: &AstValue, bag: &mut DiagnosticBag, file: &str) -> Result<Module, String> {
    match ast {
        AstValue::Node {
            constructor,
            fields,
            ..
        } if constructor == "Module" => {
            let decls_val = fields.first().ok_or("Module node missing decls field")?;
            let mut decls = Vec::new();
            for d in ast_list(decls_val)? {
                decls.push(Spanned::new(convert_decl(d, bag, file)?, zero_span()));
            }
            Ok(Module { decls })
        }
        _ => Err(format!("expected Module AST node, found {ast:?}")),
    }
}

fn convert_vis(v: Option<&AstValue>) -> VisibilitySpec {
    match v {
        Some(AstValue::Text(s)) => match s.as_str() {
            "pub" => VisibilitySpec::Pub,
            "pub(package)" => VisibilitySpec::PubPackage,
            "pub(super)" => VisibilitySpec::PubSuper,
            _ => VisibilitySpec::Private,
        },
        _ => VisibilitySpec::Private,
    }
}

fn convert_annotations(v: Option<&AstValue>) -> Result<Vec<Annotation>, String> {
    let Some(val) = v else {
        return Ok(Vec::new());
    };
    if matches!(val, AstValue::Null) {
        return Ok(Vec::new());
    }
    ast_list(val)?.iter().map(convert_annotation).collect()
}

fn convert_annotation(v: &AstValue) -> Result<Annotation, String> {
    let AstValue::Node {
        constructor,
        fields,
        ..
    } = v
    else {
        return Err(format!("expected Annotation node, found {v:?}"));
    };
    if constructor != "Annotation" {
        return Err(format!(
            "expected Annotation constructor, found `{constructor}`"
        ));
    }
    let name = ast_text(fields.first().ok_or("Annotation missing name")?)?.to_owned();
    let args = match fields.get(1) {
        None | Some(AstValue::Null) => Vec::new(),
        Some(args_val) => ast_list(args_val)?
            .iter()
            .map(convert_annotation_arg)
            .collect::<Result<Vec<_>, _>>()?,
    };
    Ok(Annotation {
        name,
        args,
        span: zero_span(),
    })
}

fn convert_annotation_arg(v: &AstValue) -> Result<AnnotationArg, String> {
    match v {
        AstValue::Node {
            constructor,
            fields,
            ..
        } if constructor == "PositionalArg" => Ok(AnnotationArg {
            key: None,
            key_quoted: false,
            value: convert_annotation_value(fields.first().ok_or("PositionalArg missing value")?)?,
        }),
        AstValue::Node {
            constructor,
            fields,
            ..
        } if constructor == "NamedArg" => {
            let key = ast_text(fields.first().ok_or("NamedArg missing key")?)?.to_owned();
            let value = convert_annotation_value(fields.get(1).ok_or("NamedArg missing value")?)?;
            let key_quoted = matches!(
                fields.get(2),
                Some(AstValue::Text(s)) if s == "quoted" || s == "true"
            ) || matches!(
                fields.get(2),
                Some(AstValue::Node { constructor, .. }) if constructor == "True"
            );
            Ok(AnnotationArg {
                key: Some(key),
                key_quoted,
                value,
            })
        }
        AstValue::Node {
            constructor,
            fields,
            ..
        } if constructor == "AnnotationArg" => {
            let key = match fields.first() {
                None | Some(AstValue::Null) => None,
                Some(k) => Some(ast_text(k)?.to_owned()),
            };
            if fields.len() >= 3 {
                let key_quoted = matches!(
                    fields.get(1),
                    Some(AstValue::Text(s)) if s == "quoted" || s == "true"
                ) || matches!(
                    fields.get(1),
                    Some(AstValue::Node { constructor, .. }) if constructor == "True"
                );
                let value = convert_annotation_value(&fields[2])?;
                Ok(AnnotationArg {
                    key,
                    key_quoted,
                    value,
                })
            } else {
                let value =
                    convert_annotation_value(fields.get(1).ok_or("AnnotationArg missing value")?)?;
                Ok(AnnotationArg {
                    key,
                    key_quoted: false,
                    value,
                })
            }
        }
        other => Ok(AnnotationArg {
            key: None,
            key_quoted: false,
            value: convert_annotation_value(other)?,
        }),
    }
}

fn convert_annotation_value(v: &AstValue) -> Result<AnnotationValue, String> {
    match v {
        AstValue::Null => Ok(AnnotationValue::Unit),
        AstValue::Text(s) => match s.as_str() {
            "True" => Ok(AnnotationValue::Bool(true)),
            "False" => Ok(AnnotationValue::Bool(false)),
            "()" => Ok(AnnotationValue::Unit),
            _ => Ok(AnnotationValue::Ident(s.clone())),
        },
        AstValue::List(xs) => Ok(AnnotationValue::List(
            xs.iter()
                .map(convert_annotation_value)
                .collect::<Result<Vec<_>, _>>()?,
        )),
        AstValue::Node {
            constructor,
            fields,
            ..
        } => match constructor.as_str() {
            "AnnUnit" | "Unit" | "UnitLit" | "ExprUnit" => Ok(AnnotationValue::Unit),
            "AnnBool" | "Bool" | "BoolLit" => {
                match ast_text(fields.first().ok_or("Bool missing val")?)? {
                    "True" | "true" => Ok(AnnotationValue::Bool(true)),
                    "False" | "false" => Ok(AnnotationValue::Bool(false)),
                    other => Err(format!("invalid boolean `{other}`")),
                }
            }
            "True" => Ok(AnnotationValue::Bool(true)),
            "False" => Ok(AnnotationValue::Bool(false)),
            "AnnInt" | "Int" | "IntLit" | "ExprNat" => {
                let raw = ast_text(fields.first().ok_or("Int missing digits")?)?;
                parse_nat_literal(raw)
                    .map(|n| AnnotationValue::Int(BigInt::from_nat(n)))
                    .map_err(|e| e.to_string())
            }
            "AnnRat" | "Rat" | "RatLit" | "ExprRat" => {
                let raw = ast_text(fields.first().ok_or("Rat missing literal")?)?;
                BigRat::from_literal(raw)
                    .map(AnnotationValue::Rat)
                    .map_err(|e| e.to_string())
            }
            "AnnString" | "String" | "StringLit" | "ExprString" => Ok(AnnotationValue::String(
                ast_text(fields.first().ok_or("String missing text")?)?.to_owned(),
            )),
            "AnnChar" | "Char" | "CharLit" => {
                let raw = ast_text(fields.first().ok_or("Char missing text")?)?;
                let mut chars = raw.chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None) => Ok(AnnotationValue::Char(c)),
                    _ => Err(format!("invalid char literal `{raw}`")),
                }
            }
            "AnnSymbol" | "Symbol" | "SymbolLit" | "ExprSymbol" => Ok(AnnotationValue::Symbol(
                ast_text(fields.first().ok_or("Symbol missing name")?)?.to_owned(),
            )),
            "AnnIdent" | "Ident" | "ExprVar" => Ok(AnnotationValue::Ident(
                ast_text(fields.first().ok_or("Ident missing name")?)?.to_owned(),
            )),
            "AnnList" | "List" | "ListLit" => {
                let elems = ast_list(fields.first().ok_or("List missing elems")?)?
                    .iter()
                    .map(convert_annotation_value)
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(AnnotationValue::List(elems))
            }
            "AnnTuple" | "Tuple" | "TupleLit" => {
                let elems = ast_list(fields.first().ok_or("Tuple missing elems")?)?
                    .iter()
                    .map(convert_annotation_value)
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(AnnotationValue::Tuple(elems))
            }
            "AnnNeg" | "Neg" | "ExprNeg" => {
                let inner = convert_annotation_value(fields.first().ok_or("Neg missing inner")?)?;
                match inner {
                    AnnotationValue::Int(n) => Ok(AnnotationValue::Int(n.negate())),
                    AnnotationValue::Rat(r) => Ok(AnnotationValue::Rat(r.negate())),
                    other => Err(format!("cannot negate annotation value {other:?}")),
                }
            }
            other => Err(format!("unknown annotation value constructor `{other}`")),
        },
    }
}

fn prepend_annotations(mut decl: Decl, mut extra: Vec<Annotation>) -> Decl {
    if extra.is_empty() {
        return decl;
    }
    match &mut decl {
        Decl::Import { annotations, .. }
        | Decl::Data { annotations, .. }
        | Decl::TypeAlias { annotations, .. }
        | Decl::Class { annotations, .. }
        | Decl::Effect { annotations, .. }
        | Decl::Instance { annotations, .. }
        | Decl::Default { annotations, .. }
        | Decl::TypeSig { annotations, .. } => {
            extra.append(annotations);
            *annotations = extra;
        }
        Decl::FunEq(eq) => {
            extra.append(&mut eq.annotations);
            eq.annotations = extra;
        }
    }
    decl
}

fn convert_decl(v: &AstValue, bag: &mut DiagnosticBag, file: &str) -> Result<Decl, String> {
    let AstValue::Node {
        constructor,
        fields,
        ..
    } = v
    else {
        return Err(format!("expected Decl node, found {v:?}"));
    };

    match constructor.as_str() {
        "AnnotatedDecl" => {
            let anns = convert_annotations(fields.first())?;
            let inner = convert_decl(
                fields.get(1).ok_or("AnnotatedDecl missing inner decl")?,
                bag,
                file,
            )?;
            Ok(prepend_annotations(inner, anns))
        }
        "ImportDecl" => {
            let path = ast_text(fields.first().ok_or("ImportDecl missing path")?)?;
            let (items, empty) = match fields.get(2) {
                None | Some(AstValue::Null) => (ImportItems::Module, false),
                Some(AstValue::Text(s)) => match s.as_str() {
                    "empty" => (ImportItems::Empty, true),
                    "all" => (ImportItems::All, false),
                    _ => (ImportItems::Module, false),
                },
                Some(AstValue::List(xs)) => {
                    let names = xs
                        .iter()
                        .map(|x| ast_text(x).map(str::to_owned))
                        .collect::<Result<Vec<_>, _>>()?;
                    (ImportItems::Named(names), false)
                }
                Some(AstValue::Node {
                    constructor,
                    fields: ifields,
                    ..
                }) => match constructor.as_str() {
                    "Empty" | "True" => (ImportItems::Empty, true),
                    "All" => (ImportItems::All, false),
                    "Named" => {
                        let names = ast_list(ifields.first().ok_or("Named import missing list")?)?
                            .iter()
                            .map(|x| ast_text(x).map(str::to_owned))
                            .collect::<Result<Vec<_>, _>>()?;
                        (ImportItems::Named(names), false)
                    }
                    _ => (ImportItems::Module, false),
                },
            };
            let annotations = convert_annotations(fields.get(3))?;
            Ok(Decl::Import {
                annotations,
                vis: convert_vis(fields.get(1)),
                target: ImportTarget::RelativePath(path.to_owned()),
                items,
                empty,
            })
        }
        "TypeAliasDecl" => {
            let name = ast_text(fields.first().ok_or("TypeAliasDecl missing name")?)?.to_owned();
            let params_arr = ast_list(fields.get(1).ok_or("TypeAliasDecl missing params")?)?;
            let params = params_arr
                .iter()
                .map(convert_type_param)
                .collect::<Result<Vec<_>, _>>()?;
            let ty = convert_type(fields.get(2).ok_or("TypeAliasDecl missing ty")?)?;
            let annotations = convert_annotations(fields.get(4))?;
            Ok(Decl::TypeAlias {
                annotations,
                vis: convert_vis(fields.get(3)),
                name,
                params,
                ty: Spanned::new(ty, zero_span()),
            })
        }
        "DataDecl" => {
            let name = ast_text(fields.first().ok_or("DataDecl missing name")?)?.to_owned();
            let params_arr = ast_list(fields.get(1).ok_or("DataDecl missing params")?)?;
            let params = params_arr
                .iter()
                .map(convert_type_param)
                .collect::<Result<Vec<_>, _>>()?;
            let ctors_arr = ast_list(fields.get(2).ok_or("DataDecl missing ctors")?)?;
            let mut ctors = Vec::with_capacity(ctors_arr.len());
            for c in ctors_arr {
                ctors.push(Spanned::new(convert_data_ctor(c, bag, file)?, zero_span()));
            }
            let deriving = match fields.get(4) {
                Some(v) if !matches!(v, AstValue::Null) => ast_list(v)?
                    .iter()
                    .map(|d| ast_text(d).map(str::to_owned))
                    .collect::<Result<Vec<_>, _>>()?,
                _ => Vec::new(),
            };
            let annotations = convert_annotations(fields.get(5))?;
            Ok(Decl::Data {
                annotations,
                vis: convert_vis(fields.get(3)),
                name,
                params,
                ctors,
                deriving,
                deriving_via: Vec::new(),
                is_newtype: false,
            })
        }
        "ClassDecl" => {
            let supers = ast_list(fields.first().ok_or("ClassDecl missing supers")?)?
                .iter()
                .map(|c| convert_constraint(c).map(|tc| Spanned::new(tc, zero_span())))
                .collect::<Result<Vec<_>, _>>()?;
            let name = ast_text(fields.get(1).ok_or("ClassDecl missing name")?)?.to_owned();
            let params = ast_list(fields.get(2).ok_or("ClassDecl missing params")?)?
                .iter()
                .map(convert_type_param)
                .collect::<Result<Vec<_>, _>>()?;
            let methods = ast_list(fields.get(3).ok_or("ClassDecl missing methods")?)?
                .iter()
                .map(|m| {
                    let pair = ast_list(m)?;
                    let mname = ast_text(pair.first().ok_or("Method missing name")?)?.to_owned();
                    let mty = convert_type(pair.get(1).ok_or("Method missing type")?)?;
                    Ok(Spanned::new(
                        ClassMethodSig {
                            name: mname,
                            ty: Spanned::new(mty, zero_span()),
                        },
                        zero_span(),
                    ))
                })
                .collect::<Result<Vec<_>, String>>()?;
            let vis = convert_vis(fields.get(4));
            let annotations = convert_annotations(fields.get(5))?;
            Ok(Decl::Class {
                annotations,
                vis,
                supers,
                name,
                params,
                methods,
                defaults: Vec::new(),
            })
        }
        "EffectDecl" => {
            let name = ast_text(fields.first().ok_or("EffectDecl missing name")?)?.to_owned();
            let params = ast_list(fields.get(1).ok_or("EffectDecl missing params")?)?
                .iter()
                .map(convert_type_param)
                .collect::<Result<Vec<_>, _>>()?;
            let ops = ast_list(fields.get(2).ok_or("EffectDecl missing ops")?)?
                .iter()
                .map(|op| {
                    let pair = ast_list(op)?;
                    let op_name =
                        ast_text(pair.first().ok_or("EffectOp missing name")?)?.to_owned();
                    let op_ty = convert_type(pair.get(1).ok_or("EffectOp missing type")?)?;
                    Ok(Spanned::new(
                        EffectOpSig {
                            name: op_name,
                            ty: Spanned::new(op_ty, zero_span()),
                        },
                        zero_span(),
                    ))
                })
                .collect::<Result<Vec<_>, String>>()?;
            let vis = convert_vis(fields.get(3));
            let annotations = convert_annotations(fields.get(4))?;
            Ok(Decl::Effect {
                annotations,
                vis,
                name,
                params,
                ops,
            })
        }
        "InstanceDecl" => {
            let constraints = ast_list(fields.first().ok_or("InstanceDecl missing constraints")?)?
                .iter()
                .map(|c| convert_constraint(c).map(|tc| Spanned::new(tc, zero_span())))
                .collect::<Result<Vec<_>, _>>()?;
            let class_name =
                ast_text(fields.get(1).ok_or("InstanceDecl missing class")?)?.to_owned();
            let args = ast_list(fields.get(2).ok_or("InstanceDecl missing args")?)?
                .iter()
                .map(|a| convert_type(a).map(|t| Spanned::new(t, zero_span())))
                .collect::<Result<Vec<_>, _>>()?;
            let methods_arr = ast_list(fields.get(3).ok_or("InstanceDecl missing methods")?)?;
            let mut methods = Vec::with_capacity(methods_arr.len());
            for m in methods_arr {
                let AstValue::Node {
                    fields: mfields, ..
                } = m
                else {
                    return Err(format!("expected FunEqDecl in InstanceDecl, found {m:?}"));
                };
                methods.push(Spanned::new(
                    convert_fun_eq(mfields, bag, file)?,
                    zero_span(),
                ));
            }
            let annotations = convert_annotations(fields.get(4))?;
            Ok(Decl::Instance {
                annotations,
                constraints,
                class_name,
                args,
                methods,
            })
        }
        "DefaultDecl" => {
            let types = ast_list(fields.first().ok_or("DefaultDecl missing types")?)?
                .iter()
                .map(|t| convert_type(t).map(|ty| Spanned::new(ty, zero_span())))
                .collect::<Result<Vec<_>, _>>()?;
            let annotations = convert_annotations(fields.get(1))?;
            Ok(Decl::Default { annotations, types })
        }
        "TypeSigDecl" => {
            let name = ast_text(fields.first().ok_or("TypeSigDecl missing name")?)?.to_owned();
            let ty = convert_type(fields.get(1).ok_or("TypeSigDecl missing ty")?)?;
            let vis = convert_vis(fields.get(2));
            let annotations = convert_annotations(fields.get(3))?;
            Ok(Decl::TypeSig {
                annotations,
                vis,
                name,
                is_lazy: false,
                ty: Spanned::new(ty, zero_span()),
            })
        }
        "FunEqDecl" => Ok(Decl::FunEq(convert_fun_eq(fields, bag, file)?)),
        other => Err(format!("unknown Decl constructor `{other}`")),
    }
}

fn convert_data_ctor(
    v: &AstValue,
    bag: &mut DiagnosticBag,
    file: &str,
) -> Result<DataCtor, String> {
    let AstValue::Node {
        constructor,
        fields,
        ..
    } = v
    else {
        return Err(format!("expected DataCtor node, found {v:?}"));
    };
    match constructor.as_str() {
        "PositionalCtor" => {
            let name = ast_text(fields.first().ok_or("PositionalCtor missing name")?)?.to_owned();
            let args = ast_list(fields.get(1).ok_or("PositionalCtor missing args")?)?
                .iter()
                .map(|a| convert_type(a).map(|t| Spanned::new(t, zero_span())))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(DataCtor {
                name,
                kind: CtorKind::Positional(args),
            })
        }
        "RecordCtor" => {
            let name = ast_text(fields.first().ok_or("RecordCtor missing name")?)?.to_owned();
            let f_arr = ast_list(fields.get(1).ok_or("RecordCtor missing fields")?)?;
            if f_arr.is_empty() {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E01011"),
                    Span::new(file, 1, 1, zero_span()),
                    format!("empty record constructor `{name} {{}}` is not allowed"),
                ));
            }
            let mut rec_fields = Vec::with_capacity(f_arr.len());
            for f in f_arr {
                let AstValue::Node { fields: ff, .. } = f else {
                    return Err(format!("expected Field node, found {f:?}"));
                };
                let fname = ast_text(ff.first().ok_or("Field missing name")?)?.to_owned();
                let fty = convert_type(ff.get(1).ok_or("Field missing type")?)?;
                rec_fields.push(Spanned::new(
                    RecordField {
                        vis: convert_vis(ff.get(2)),
                        name: fname,
                        ty: Spanned::new(fty, zero_span()),
                    },
                    zero_span(),
                ));
            }
            Ok(DataCtor {
                name,
                kind: CtorKind::Record(rec_fields),
            })
        }
        "GadtCtor" => {
            let name = ast_text(fields.first().ok_or("GadtCtor missing name")?)?.to_owned();
            let ty = convert_type(fields.get(1).ok_or("GadtCtor missing type")?)?;
            Ok(DataCtor {
                name,
                kind: CtorKind::Gadt(Spanned::new(ty, zero_span())),
            })
        }
        other => Err(format!("unknown DataCtor constructor `{other}`")),
    }
}

fn convert_fun_eq(
    fields: &[AstValue],
    bag: &mut DiagnosticBag,
    file: &str,
) -> Result<FunEq, String> {
    let name = ast_text(fields.first().ok_or("FunEqDecl missing name")?)?.to_owned();
    let params = ast_list(fields.get(1).ok_or("FunEqDecl missing params")?)?
        .iter()
        .map(|p| convert_pat(p).map(|pat| Spanned::new(pat, zero_span())))
        .collect::<Result<Vec<_>, _>>()?;
    let body_val = fields.get(2).ok_or("FunEqDecl missing body")?;
    let body = convert_body(body_val)?;
    let where_val = fields.get(3).ok_or("FunEqDecl missing where")?;
    let where_list = ast_list(where_val)?;
    let mut where_clauses = Vec::new();
    if !where_list.is_empty() {
        let mut items = Vec::with_capacity(where_list.len());
        for w in where_list {
            items.push(Spanned::new(convert_where_item(w, bag, file)?, zero_span()));
        }
        where_clauses.push(Spanned::new(items, zero_span()));
    }
    let annotations = convert_annotations(fields.get(4))?;
    Ok(FunEq {
        annotations,
        name,
        is_lazy: false,
        params,
        body,
        where_clauses,
    })
}

fn convert_body(v: &AstValue) -> Result<EqBody, String> {
    if let AstValue::Node {
        constructor,
        fields,
        ..
    } = v
        && constructor == "GuardedBody"
    {
        let branches = ast_list(fields.first().ok_or("GuardedBody missing branches")?)?;
        let mut out = Vec::with_capacity(branches.len());
        for b in branches {
            let pair = ast_list(b)?;
            let cond = match pair.first() {
                Some(AstValue::Text(s)) if s == "otherwise" => GuardCond::Otherwise,
                Some(e) => GuardCond::Expr(Spanned::new(convert_expr(e)?, zero_span())),
                None => return Err("missing guard condition".to_owned()),
            };
            let rhs = convert_expr(pair.get(1).ok_or("missing guard rhs")?)?;
            out.push(Spanned::new(
                GuardBranch {
                    cond: Spanned::new(cond, zero_span()),
                    body: Spanned::new(rhs, zero_span()),
                },
                zero_span(),
            ));
        }
        return Ok(EqBody::Guarded(out));
    }
    Ok(EqBody::Simple(Spanned::new(convert_expr(v)?, zero_span())))
}

fn convert_where_item(
    v: &AstValue,
    bag: &mut DiagnosticBag,
    file: &str,
) -> Result<WhereItem, String> {
    let AstValue::Node {
        constructor,
        fields,
        ..
    } = v
    else {
        return Err(format!("expected WhereBind node, found {v:?}"));
    };
    match constructor.as_str() {
        "WhereSig" => {
            let name = ast_text(fields.first().ok_or("WhereSig missing name")?)?.to_owned();
            let ty = convert_type(fields.get(1).ok_or("WhereSig missing ty")?)?;
            Ok(WhereItem::Sig {
                name,
                is_lazy: false,
                ty: Spanned::new(ty, zero_span()),
            })
        }
        "WhereEq" | "WhereLazyEq" => {
            let name = ast_text(fields.first().ok_or("WhereEq missing name")?)?.to_owned();
            let params = ast_list(fields.get(1).ok_or("WhereEq missing params")?)?
                .iter()
                .map(|p| convert_pat(p).map(|pat| Spanned::new(pat, zero_span())))
                .collect::<Result<Vec<_>, _>>()?;
            let body = convert_body(fields.get(2).ok_or("WhereEq missing body")?)?;
            if let Some(nested) = fields.get(3)
                && !ast_list(nested)?.is_empty()
            {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E01008"),
                    Span::new(file, 1, 1, zero_span()),
                    "nested `where` inside a `where` binding is not allowed",
                ));
            }
            Ok(WhereItem::Eq(FunEq {
                annotations: Vec::new(),
                name,
                is_lazy: constructor == "WhereLazyEq",
                params,
                body,
                where_clauses: Vec::new(),
            }))
        }
        other => Err(format!("unknown WhereBind constructor `{other}`")),
    }
}

fn convert_type_param(v: &AstValue) -> Result<TypeParam, String> {
    match v {
        AstValue::Text(s) => Ok(TypeParam::unannotated(s)),
        AstValue::Node {
            constructor,
            fields,
            ..
        } if constructor == "TypeParam" => {
            let name = ast_text(fields.first().ok_or("TypeParam missing name")?)?.to_owned();
            let kind = match fields.get(1) {
                Some(AstValue::Null) | None => None,
                Some(kv) => Some(Spanned::new(convert_kind(kv)?, zero_span())),
            };
            Ok(TypeParam { name, kind })
        }
        other => Err(format!("expected TypeParam, found {other:?}")),
    }
}

fn convert_kind(v: &AstValue) -> Result<KindExpr, String> {
    let AstValue::Node {
        constructor,
        fields,
        ..
    } = v
    else {
        return Err(format!("expected Kind node, found {v:?}"));
    };
    match constructor.as_str() {
        "KindStar" => Ok(KindExpr::Star),
        "KindValue" => Ok(KindExpr::Value(
            ast_text(fields.first().ok_or("KindValue missing name")?)?.to_owned(),
        )),
        "KindArrow" => {
            let l = convert_kind(fields.first().ok_or("KindArrow missing lhs")?)?;
            let r = convert_kind(fields.get(1).ok_or("KindArrow missing rhs")?)?;
            Ok(KindExpr::Arrow(
                Box::new(Spanned::new(l, zero_span())),
                Box::new(Spanned::new(r, zero_span())),
            ))
        }
        other => Err(format!("unknown Kind constructor `{other}`")),
    }
}

fn convert_constraint(v: &AstValue) -> Result<TypeConstraint, String> {
    let AstValue::Node {
        constructor,
        fields,
        ..
    } = v
    else {
        return Err(format!("expected Constraint node, found {v:?}"));
    };
    if constructor != "Constraint" {
        return Err(format!("unknown Constraint constructor `{constructor}`"));
    }
    let class_name = ast_text(fields.first().ok_or("Constraint missing class")?)?.to_owned();
    let args = ast_list(fields.get(1).ok_or("Constraint missing args")?)?
        .iter()
        .map(|a| convert_type(a).map(|t| Spanned::new(t, zero_span())))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(TypeConstraint { class_name, args })
}

fn convert_type(v: &AstValue) -> Result<TypeExpr, String> {
    let AstValue::Node {
        constructor,
        fields,
        ..
    } = v
    else {
        return Err(format!("expected Type node, found {v:?}"));
    };
    match constructor.as_str() {
        "TyUnit" => Ok(TypeExpr::Unit),
        "TyCon" => {
            let name = ast_text(fields.first().ok_or("TyCon missing name")?)?;
            if name == "Unit" {
                Ok(TypeExpr::Unit)
            } else {
                Ok(TypeExpr::Con(name.to_owned()))
            }
        }
        "TyVar" => Ok(TypeExpr::Var(
            ast_text(fields.first().ok_or("TyVar missing name")?)?.to_owned(),
        )),
        "TyApp" => {
            let f = convert_type(fields.first().ok_or("TyApp missing fun")?)?;
            let a = convert_type(fields.get(1).ok_or("TyApp missing arg")?)?;
            Ok(TypeExpr::App(
                Box::new(Spanned::new(f, zero_span())),
                Box::new(Spanned::new(a, zero_span())),
            ))
        }
        "TyTuple" => {
            let elems = ast_list(fields.first().ok_or("TyTuple missing elems")?)?
                .iter()
                .map(|e| convert_type(e).map(|t| Spanned::new(t, zero_span())))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(TypeExpr::Tuple(elems))
        }
        "TyFun" => {
            let p = convert_type(fields.first().ok_or("TyFun missing param")?)?;
            let r = convert_type(fields.get(1).ok_or("TyFun missing ret")?)?;
            let effect = match fields.get(2) {
                Some(AstValue::Null) | None => None,
                Some(ev) => Some(convert_effect_row(ev)?),
            };
            Ok(TypeExpr::Fun {
                multiplicity: Multiplicity::Many,
                param: Box::new(Spanned::new(p, zero_span())),
                effect,
                ret: Box::new(Spanned::new(r, zero_span())),
            })
        }
        "TyDepFun" => {
            let param_name =
                ast_text(fields.first().ok_or("TyDepFun missing param_name")?)?.to_owned();
            let p = convert_type(fields.get(1).ok_or("TyDepFun missing param")?)?;
            let r = convert_type(fields.get(2).ok_or("TyDepFun missing ret")?)?;
            let effect = match fields.get(3) {
                Some(AstValue::Null) | None => None,
                Some(ev) => Some(convert_effect_row(ev)?),
            };
            Ok(TypeExpr::DepFun {
                multiplicity: Multiplicity::Many,
                param_name,
                param: Box::new(Spanned::new(p, zero_span())),
                effect,
                ret: Box::new(Spanned::new(r, zero_span())),
            })
        }
        "TyEffectAnnotated" => {
            let row = convert_effect_row(fields.first().ok_or("TyEffectAnnotated missing row")?)?;
            let inner = convert_type(fields.get(1).ok_or("TyEffectAnnotated missing ty")?)?;
            Ok(TypeExpr::EffectAnnotated {
                effect: row,
                ty: Box::new(Spanned::new(inner, zero_span())),
            })
        }
        "TyConstrained" => {
            let constraints = ast_list(fields.first().ok_or("TyConstrained missing constraints")?)?
                .iter()
                .map(|c| convert_constraint(c).map(|tc| Spanned::new(tc, zero_span())))
                .collect::<Result<Vec<_>, _>>()?;
            let ty = convert_type(fields.get(1).ok_or("TyConstrained missing ty")?)?;
            Ok(TypeExpr::Constrained {
                constraints,
                ty: Box::new(Spanned::new(ty, zero_span())),
            })
        }
        "TyRefined" | "TyRefinement" => {
            let var = ast_text(fields.first().ok_or("TyRefined missing var")?)?.to_owned();
            let base = convert_type(fields.get(1).ok_or("TyRefined missing base")?)?;
            let pred = convert_expr(fields.get(2).ok_or("TyRefined missing pred")?)?;
            Ok(TypeExpr::Refined {
                var,
                base: Box::new(Spanned::new(base, zero_span())),
                pred: Box::new(Spanned::new(pred, zero_span())),
            })
        }
        "TyIntLit" => {
            let raw = ast_text(fields.first().ok_or("TyIntLit missing val")?)?;
            let n = parse_nat_literal(raw)
                .map(BigInt::from_nat)
                .map_err(|e| e.to_string())?;
            Ok(TypeExpr::IntLit(n))
        }
        "TyArith" => {
            let op = match ast_text(fields.first().ok_or("TyArith missing op")?)? {
                "+" => TypeArithOp::Add,
                "-" => TypeArithOp::Sub,
                "*" => TypeArithOp::Mul,
                other => return Err(format!("unknown TyArith op `{other}`")),
            };
            let lhs = convert_type(fields.get(1).ok_or("TyArith missing lhs")?)?;
            let rhs = convert_type(fields.get(2).ok_or("TyArith missing rhs")?)?;
            Ok(TypeExpr::Arith {
                op,
                lhs: Box::new(Spanned::new(lhs, zero_span())),
                rhs: Box::new(Spanned::new(rhs, zero_span())),
            })
        }
        "TyLazy" => {
            let inner = convert_type(fields.first().ok_or("TyLazy missing inner")?)?;
            Ok(TypeExpr::Lazy(Box::new(Spanned::new(inner, zero_span()))))
        }
        other => Err(format!("unknown Type constructor `{other}`")),
    }
}

fn convert_pat(v: &AstValue) -> Result<Pattern, String> {
    let AstValue::Node {
        constructor,
        fields,
        ..
    } = v
    else {
        return Err(format!("expected Pat node, found {v:?}"));
    };
    match constructor.as_str() {
        "PatWildcard" => Ok(Pattern::Wildcard),
        "PatUnit" => Ok(Pattern::Unit),
        "PatVar" => Ok(Pattern::Var(
            ast_text(fields.first().ok_or("PatVar missing name")?)?.to_owned(),
        )),
        "PatLazy" => Ok(Pattern::Lazy(Box::new(Spanned::new(
            convert_pat(fields.first().ok_or("PatLazy missing inner")?)?,
            zero_span(),
        )))),
        "PatBool" => match ast_text(fields.first().ok_or("PatBool missing value")?)? {
            "True" => Ok(Pattern::Bool(true)),
            "False" => Ok(Pattern::Bool(false)),
            other => Err(format!("invalid PatBool `{other}`")),
        },
        "PatNat" => {
            let raw = ast_text(fields.first().ok_or("PatNat missing digits")?)?;
            let n = parse_nat_literal(raw).map_err(|e| e.to_string())?;
            Ok(Pattern::Nat(n))
        }
        "PatRat" => {
            let raw = ast_text(fields.first().ok_or("PatRat missing literal")?)?;
            let r = BigRat::from_literal(raw).map_err(|e| e.to_string())?;
            Ok(Pattern::Rat(r))
        }
        "PatString" => Ok(Pattern::String(
            ast_text(fields.first().ok_or("PatString missing text")?)?.to_owned(),
        )),
        "PatSymbol" => Ok(Pattern::Symbol(
            ast_text(fields.first().ok_or("PatSymbol missing name")?)?.to_owned(),
        )),
        "PatTuple" => {
            let elems = ast_list(fields.first().ok_or("PatTuple missing elems")?)?
                .iter()
                .map(|e| convert_pat(e).map(|p| Spanned::new(p, zero_span())))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Pattern::Tuple(elems))
        }
        "PatList" => {
            let elems = ast_list(fields.first().ok_or("PatList missing elems")?)?
                .iter()
                .map(|e| convert_pat(e).map(|p| Spanned::new(p, zero_span())))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Pattern::List(elems))
        }
        "PatCon" => {
            let name = ast_text(fields.first().ok_or("PatCon missing name")?)?.to_owned();
            let args = ast_list(fields.get(1).ok_or("PatCon missing args")?)?
                .iter()
                .map(|a| convert_pat(a).map(|p| Spanned::new(p, zero_span())))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Pattern::Con { name, args })
        }
        "PatRecord" => {
            let name = ast_text(fields.first().ok_or("PatRecord missing name")?)?.to_owned();
            let pair_list = ast_list(fields.get(1).ok_or("PatRecord missing fields")?)?;
            let mut out = Vec::with_capacity(pair_list.len());
            for pair_val in pair_list {
                let pair = ast_list(pair_val)?;
                let fname =
                    ast_text(pair.first().ok_or("PatRecord field missing name")?)?.to_owned();
                let fpat = convert_pat(pair.get(1).ok_or("PatRecord field missing pat")?)?;
                out.push((fname, Spanned::new(fpat, zero_span())));
            }
            Ok(Pattern::Record { name, fields: out })
        }
        other => Err(format!("unknown Pat constructor `{other}`")),
    }
}

fn convert_expr(v: &AstValue) -> Result<Expr, String> {
    let AstValue::Node {
        constructor,
        fields,
        ..
    } = v
    else {
        return Err(format!("expected Expr node, found {v:?}"));
    };
    match constructor.as_str() {
        "ExprUnit" => Ok(Expr::Unit),
        "ExprVar" => Ok(Expr::Var(
            ast_text(fields.first().ok_or("ExprVar missing name")?)?.to_owned(),
        )),
        "ExprCon" => Ok(Expr::Con(
            ast_text(fields.first().ok_or("ExprCon missing name")?)?.to_owned(),
        )),
        "ExprNat" => {
            let raw = ast_text(fields.first().ok_or("ExprNat missing digits")?)?;
            Ok(Expr::Nat(
                parse_nat_literal(raw).map_err(|e| e.to_string())?,
            ))
        }
        "ExprRat" => {
            let raw = ast_text(fields.first().ok_or("ExprRat missing literal")?)?;
            Ok(Expr::Rat(
                BigRat::from_literal(raw).map_err(|e| e.to_string())?,
            ))
        }
        "ExprString" => Ok(Expr::String(
            ast_text(fields.first().ok_or("ExprString missing text")?)?.to_owned(),
        )),
        "ExprSymbol" => Ok(Expr::Symbol(
            ast_text(fields.first().ok_or("ExprSymbol missing name")?)?.to_owned(),
        )),
        "ExprNeg" => Ok(Expr::Neg(Box::new(Spanned::new(
            convert_expr(fields.first().ok_or("ExprNeg missing inner")?)?,
            zero_span(),
        )))),
        "ExprLazy" => Ok(Expr::Lazy(Box::new(Spanned::new(
            convert_expr(fields.first().ok_or("ExprLazy missing inner")?)?,
            zero_span(),
        )))),
        "ExprApp" => {
            let f = convert_expr(fields.first().ok_or("ExprApp missing fun")?)?;
            let a = convert_expr(fields.get(1).ok_or("ExprApp missing arg")?)?;
            Ok(Expr::App(
                Box::new(Spanned::new(f, zero_span())),
                Box::new(Spanned::new(a, zero_span())),
            ))
        }
        "ExprBinOp" => {
            let op_str = ast_text(fields.first().ok_or("ExprBinOp missing op")?)?;
            let op = match op_str {
                "**" => BinOp::Pow,
                "*" => BinOp::Mul,
                "/" => BinOp::Div,
                "%" => BinOp::Mod,
                "+" => BinOp::Add,
                "-" => BinOp::Sub,
                "++" => BinOp::Concat,
                ":" => BinOp::Cons,
                "==" => BinOp::Eq,
                "/=" => BinOp::Ne,
                "<" => BinOp::Lt,
                "<=" => BinOp::Le,
                ">" => BinOp::Gt,
                ">=" => BinOp::Ge,
                "&&" => BinOp::And,
                "||" => BinOp::Or,
                other => return Err(format!("unknown binary operator `{other}`")),
            };
            let lhs = convert_expr(fields.get(1).ok_or("ExprBinOp missing lhs")?)?;
            let rhs = convert_expr(fields.get(2).ok_or("ExprBinOp missing rhs")?)?;
            Ok(Expr::BinOp {
                op,
                lhs: Box::new(Spanned::new(lhs, zero_span())),
                rhs: Box::new(Spanned::new(rhs, zero_span())),
            })
        }
        "ExprTernary" => {
            let cond = convert_expr(fields.first().ok_or("ExprTernary missing cond")?)?;
            let then_br = convert_expr(fields.get(1).ok_or("ExprTernary missing then")?)?;
            let else_br = convert_expr(fields.get(2).ok_or("ExprTernary missing else")?)?;
            Ok(Expr::Ternary {
                cond: Box::new(Spanned::new(cond, zero_span())),
                then_br: Box::new(Spanned::new(then_br, zero_span())),
                else_br: Box::new(Spanned::new(else_br, zero_span())),
            })
        }
        "ExprTuple" => {
            let elems = ast_list(fields.first().ok_or("ExprTuple missing elems")?)?
                .iter()
                .map(|e| convert_expr(e).map(|ex| Spanned::new(ex, zero_span())))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Expr::Tuple(elems))
        }
        "ExprList" => {
            let elems = ast_list(fields.first().ok_or("ExprList missing elems")?)?
                .iter()
                .map(|e| convert_expr(e).map(|ex| Spanned::new(ex, zero_span())))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Expr::List(elems))
        }
        "ExprRecord" => {
            let name = ast_text(fields.first().ok_or("ExprRecord missing name")?)?.to_owned();
            let pair_list = ast_list(fields.get(1).ok_or("ExprRecord missing fields")?)?;
            let mut out = Vec::with_capacity(pair_list.len());
            for pair_val in pair_list {
                let pair = ast_list(pair_val)?;
                let fname =
                    ast_text(pair.first().ok_or("ExprRecord field missing name")?)?.to_owned();
                let fval = convert_expr(pair.get(1).ok_or("ExprRecord field missing expr")?)?;
                out.push((fname, Spanned::new(fval, zero_span())));
            }
            Ok(Expr::Record { name, fields: out })
        }
        "ExprCase" => {
            let scrutinee = convert_expr(fields.first().ok_or("ExprCase missing scrutinee")?)?;
            let branch_list = ast_list(fields.get(1).ok_or("ExprCase missing branches")?)?;
            let mut branches = Vec::with_capacity(branch_list.len());
            for b in branch_list {
                let pair = ast_list(b)?;
                let pat = convert_pat(pair.first().ok_or("CaseBranch missing pat")?)?;
                let body = convert_body(pair.get(1).ok_or("CaseBranch missing body")?)?;
                branches.push(Spanned::new(
                    CaseBranch {
                        pat: Spanned::new(pat, zero_span()),
                        body,
                    },
                    zero_span(),
                ));
            }
            Ok(Expr::Case {
                scrutinee: Box::new(Spanned::new(scrutinee, zero_span())),
                branches,
            })
        }
        "ExprAssume" => {
            let cond = convert_expr(fields.first().ok_or("ExprAssume missing cond")?)?;
            let body = convert_expr(fields.get(1).ok_or("ExprAssume missing body")?)?;
            Ok(Expr::Assume {
                cond: Box::new(Spanned::new(cond, zero_span())),
                body: Box::new(Spanned::new(body, zero_span())),
            })
        }
        "ExprPerform" => {
            let effect = match fields.first() {
                Some(AstValue::Null) | None => None,
                Some(v) => Some(ast_text(v)?.to_owned()),
            };
            let op = ast_text(fields.get(1).ok_or("ExprPerform missing op")?)?.to_owned();
            let args = ast_list(fields.get(2).ok_or("ExprPerform missing args")?)?
                .iter()
                .map(|a| convert_expr(a).map(|e| Spanned::new(e, zero_span())))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Expr::Perform { effect, op, args })
        }
        "ExprHandle" => {
            let body = convert_expr(fields.first().ok_or("ExprHandle missing body")?)?;
            let ret_arr = ast_list(fields.get(1).ok_or("ExprHandle missing return_clauses")?)?;
            let mut return_clauses = Vec::with_capacity(ret_arr.len());
            for rc in ret_arr {
                let pair = ast_list(rc)?;
                let pat = convert_pat(pair.first().ok_or("ReturnClause missing pat")?)?;
                let rbody = convert_expr(pair.get(1).ok_or("ReturnClause missing body")?)?;
                return_clauses.push(Spanned::new(
                    HandleReturnClause {
                        pat: Spanned::new(pat, zero_span()),
                        body: Spanned::new(rbody, zero_span()),
                    },
                    zero_span(),
                ));
            }
            let op_arr = ast_list(fields.get(2).ok_or("ExprHandle missing op_clauses")?)?;
            let mut op_clauses = Vec::with_capacity(op_arr.len());
            for oc in op_arr {
                let items = ast_list(oc)?;
                let eff = match items.first() {
                    Some(AstValue::Null) | None => None,
                    Some(v) => Some(ast_text(v)?.to_owned()),
                };
                let op = ast_text(items.get(1).ok_or("OpClause missing op")?)?.to_owned();
                let params = ast_list(items.get(2).ok_or("OpClause missing params")?)?
                    .iter()
                    .map(|p| convert_pat(p).map(|pat| Spanned::new(pat, zero_span())))
                    .collect::<Result<Vec<_>, _>>()?;
                let obody = convert_expr(items.get(3).ok_or("OpClause missing body")?)?;
                op_clauses.push(Spanned::new(
                    HandleOpClause {
                        effect: eff,
                        op,
                        params,
                        body: Spanned::new(obody, zero_span()),
                    },
                    zero_span(),
                ));
            }
            Ok(Expr::Handle {
                body: Box::new(Spanned::new(body, zero_span())),
                return_clauses,
                op_clauses,
            })
        }
        "ExprResume" => Ok(Expr::Resume),
        other => Err(format!("unknown Expr constructor `{other}`")),
    }
}

fn convert_effect_row(v: &AstValue) -> Result<EffectRowExpr, String> {
    let AstValue::Node {
        constructor,
        fields,
        ..
    } = v
    else {
        return Err(format!("expected EffRow node, found {v:?}"));
    };
    if constructor != "EffRow" {
        return Err(format!("unknown EffRow constructor `{constructor}`"));
    }
    let effs = ast_list(fields.first().ok_or("EffRow missing effects")?)?
        .iter()
        .map(|e| convert_type(e).map(|t| Spanned::new(t, zero_span())))
        .collect::<Result<Vec<_>, _>>()?;
    let tail = match fields.get(1) {
        Some(AstValue::Null) | None => None,
        Some(tv) => Some(Spanned::new(ast_text(tv)?.to_owned(), zero_span())),
    };
    Ok(EffectRowExpr {
        effects: effs,
        tail,
        bare_vars: Vec::new(),
    })
}
