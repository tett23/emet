//! Zero-dependency C ABI boundary (`extern "C"`) and RFC 8949 CBOR bridge
//! for embedding `emet` in host runtimes such as GHC Haskell (ADR 0024).

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::slice;
use std::sync::Arc;

use crate::cbor::{CborError, CborWriter, encode_cbor, parse_cbor};
use crate::compiler::TargetTriple;
use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, Span};
use crate::embed::{
    AbiManifest, AnnotationInfo, CompileConstraints, EmbedCompileOptions, EmbedEmitKind,
    EmbedEngine, ExportInfo, HostDispatchMode, HostEffectOpSpec, HostEffectSpec, HostFnCallback,
    HostFunctionSpec, HostModuleSpec, HostOpaqueTypeSpec, IdeCodeAction, IdeCompletionItem,
    IdeDocumentSymbol, IdeHover, IdeInlayHint, IdeLocation, IdePosition, IdeQueryOptions, IdeRange,
    IdeTextEdit, LoadedProgram, MeteringMode, MimoidValType, TrapMode, TypeStruct,
    code_actions_at_with_options, completions_at_with_options, definition_at_with_options,
    document_symbols_with_options, format_text, hover_at_with_options, inlay_hints_at_with_options,
    lint_project_with_options, references_at_with_options, rename_at_with_options,
    semantic_tokens_with_options, type_definition_at_with_options,
};
use crate::eval::{DEFAULT_STEP_LIMIT, EvalConfig, EvalOutcome, HostEffectHandler, Value};
use crate::explain::DiagnosticRegistry;
use crate::floating::Floating;
use crate::json::JsonValue;
use crate::lsp::{annotation_to_json, annotation_value_to_json};
use crate::numeric::{BigInt, BigNat, BigRat, NumericError, RatLimit, StepLimit};
use crate::syntax::{
    Annotation, Decl, FloatWidth, ImportItems, ImportTarget, parse_module_recover,
};

/// Heap-allocated byte buffer transferred across the C ABI boundary.
///
/// Must be released exactly once via [`emet_buffer_free`].
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct EmetBytes {
    pub ptr: *mut u8,
    pub len: usize,
    pub cap: usize,
}

impl EmetBytes {
    /// Returns an empty null buffer requiring no heap deallocation.
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            ptr: std::ptr::null_mut(),
            len: 0,
            cap: 0,
        }
    }

    fn from_vec(v: Vec<u8>) -> Self {
        if v.is_empty() {
            return Self::empty();
        }
        let mut md = ManuallyDrop::new(v);
        Self {
            ptr: md.as_mut_ptr(),
            len: md.len(),
            cap: md.capacity(),
        }
    }
}

/// C callback function pointer for executing host effects across the C ABI.
pub type EmetHostCallback = Option<
    unsafe extern "C" fn(
        user_data: *mut c_void,
        effect_ptr: *const u8,
        effect_len: usize,
        op_ptr: *const u8,
        op_len: usize,
        args_cbor_ptr: *const u8,
        args_cbor_len: usize,
        out_result_cbor: *mut EmetBytes,
    ) -> i32,
>;

/// C callback function pointer for executing host-module functions across the C ABI.
pub type EmetHostFnCallback = Option<
    unsafe extern "C" fn(
        user_data: *mut c_void,
        module_ptr: *const u8,
        module_len: usize,
        fn_ptr: *const u8,
        fn_len: usize,
        args_cbor_ptr: *const u8,
        args_cbor_len: usize,
        out_result_cbor: *mut EmetBytes,
    ) -> i32,
>;

/// Opaque engine handle managed across the C ABI.
pub struct EmetEngine {
    inner: EmbedEngine,
}

/// Opaque loaded program handle managed across the C ABI.
pub struct EmetProgram {
    inner: LoadedProgram,
}

fn encode_host_args_cbor(args: &[Value]) -> Result<Vec<u8>, Box<Diagnostic>> {
    encode_cbor(&JsonValue::Array(args.iter().map(value_to_json).collect())).map_err(|e| {
        Box::new(Diagnostic::error(
            DiagnosticCode::from_static("E04001"),
            Span::new("<ffi>", 1, 1, ByteRange::new(0, 0)),
            format!("failed to encode host args to CBOR: {e}"),
        ))
    })
}

fn decode_c_callback_result(
    rc: i32,
    out: EmetBytes,
    context: &str,
) -> Result<Value, Box<Diagnostic>> {
    let result_json = if !out.ptr.is_null() && out.len > 0 {
        let bytes = unsafe { slice::from_raw_parts(out.ptr, out.len) };
        let parsed = parse_cbor(bytes);
        unsafe { emet_buffer_free(out) };
        Some(parsed)
    } else {
        unsafe { emet_buffer_free(out) };
        None
    };

    if rc != 0 {
        let msg = match result_json {
            Some(Ok(JsonValue::String(s))) => s,
            _ => format!("host callback returned error code {rc} for `{context}`"),
        };
        return Err(Box::new(Diagnostic::error(
            DiagnosticCode::from_static("E04001"),
            Span::new("<ffi>", 1, 1, ByteRange::new(0, 0)),
            msg,
        )));
    }

    match result_json {
        None => Ok(Value::Unit),
        Some(Ok(j)) => json_to_value(&j).map_err(|msg| {
            Box::new(Diagnostic::error(
                DiagnosticCode::from_static("E04001"),
                Span::new("<ffi>", 1, 1, ByteRange::new(0, 0)),
                msg,
            ))
        }),
        Some(Err(e)) => Err(Box::new(Diagnostic::error(
            DiagnosticCode::from_static("E04001"),
            Span::new("<ffi>", 1, 1, ByteRange::new(0, 0)),
            format!("invalid CBOR returned by host callback: {e}"),
        ))),
    }
}

struct CAbiHostHandler {
    callback: unsafe extern "C" fn(
        *mut c_void,
        *const u8,
        usize,
        *const u8,
        usize,
        *const u8,
        usize,
        *mut EmetBytes,
    ) -> i32,
    user_data_addr: usize,
}

impl HostEffectHandler for CAbiHostHandler {
    fn handle_host_effect(
        &self,
        effect: &str,
        op: &str,
        args: &[Value],
    ) -> Result<Value, Diagnostic> {
        let encoded_args = encode_host_args_cbor(args).map_err(|b| *b)?;
        let mut out = EmetBytes::empty();
        let rc = unsafe {
            (self.callback)(
                self.user_data_addr as *mut c_void,
                effect.as_ptr(),
                effect.len(),
                op.as_ptr(),
                op.len(),
                encoded_args.as_ptr(),
                encoded_args.len(),
                &mut out,
            )
        };
        let bytes = if out.ptr.is_null() {
            &[]
        } else {
            unsafe { slice::from_raw_parts(out.ptr, out.len) }
        };
        crate::ffi_record::event(
            b'H',
            0,
            rc,
            &[effect.as_bytes(), op.as_bytes(), &encoded_args, bytes],
        );
        decode_c_callback_result(rc, out, &format!("{effect}.{op}")).map_err(|b| *b)
    }
}

/// Allocates an owned [`EmetBytes`] buffer by copying `len` bytes from `ptr`.
///
/// Returns [`EmetBytes::empty`] (`cap == 0`) when `len == 0` or `ptr` is null.
///
/// # Safety
///
/// When `len > 0` and `ptr` is non-null, `ptr` must be readable for `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn emet_bytes_new(ptr: *const u8, len: usize) -> EmetBytes {
    catch_unwind(AssertUnwindSafe(|| {
        if len == 0 || ptr.is_null() {
            return EmetBytes::empty();
        }
        let bytes = unsafe { slice::from_raw_parts(ptr, len) }.to_vec();
        EmetBytes::from_vec(bytes)
    }))
    .unwrap_or_else(|_| EmetBytes::empty())
}

/// Allocates a new opaque [`EmetEngine`] handle.
#[unsafe(no_mangle)]
pub extern "C" fn emet_engine_new() -> *mut EmetEngine {
    match catch_unwind(AssertUnwindSafe(|| {
        Box::into_raw(Box::new(EmetEngine {
            inner: EmbedEngine::new(),
        }))
    })) {
        Ok(ptr) => ptr,
        Err(_) => std::ptr::null_mut(),
    }
}

/// Frees an [`EmetEngine`] previously created by [`emet_engine_new`].
///
/// # Safety
///
/// `engine` must either be null or a valid pointer returned by [`emet_engine_new`]
/// that has not already been freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn emet_engine_free(engine: *mut EmetEngine) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if !engine.is_null() {
            unsafe {
                drop(Box::from_raw(engine));
            }
        }
    }));
}

/// Registers or clears a C ABI host effect callback on `engine`.
///
/// Passing `None` (`NULL`) clears any previously registered host callback.
///
/// # Safety
///
/// `engine` must be a valid non-null pointer to an [`EmetEngine`], and if
/// `callback` is `Some`, `user_data` must remain valid for any calls performed
/// by programs loaded from `engine`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn emet_engine_set_host_callback(
    engine: *mut EmetEngine,
    callback: EmetHostCallback,
    user_data: *mut c_void,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if engine.is_null() {
            return 2;
        }
        let eng = unsafe { &mut *engine };
        if let Some(cb) = callback {
            eng.inner.set_host_handler(Arc::new(CAbiHostHandler {
                callback: cb,
                user_data_addr: user_data as usize,
            }));
        } else {
            eng.inner.clear_host_handler();
        }
        0
    }))
    .unwrap_or(-1)
}

/// Validates and registers (or replaces) a host module specification encoded as RFC 8949 CBOR.
///
/// # Safety
///
/// `engine` must be a valid non-null pointer to [`EmetEngine`]. `spec_cbor_ptr` must
/// be readable for `spec_cbor_len` bytes, and `out_diag_cbor` must be valid when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn emet_engine_register_host_module_cbor(
    engine: *mut EmetEngine,
    spec_cbor_ptr: *const u8,
    spec_cbor_len: usize,
    fn_callback: EmetHostFnCallback,
    user_data: *mut c_void,
    out_diag_cbor: *mut EmetBytes,
) -> i32 {
    let rc = crate::ir_counts::phase("emet_engine_register_host_module_cbor", || unsafe {
        emet_engine_register_host_module_cbor_inner(
            engine,
            spec_cbor_ptr,
            spec_cbor_len,
            fn_callback,
            user_data,
            out_diag_cbor,
        )
    });
    if let Some(spec) = unsafe { read_cbor_slice(spec_cbor_ptr, spec_cbor_len) } {
        crate::ffi_record::event(b'M', engine as usize, rc, &[spec]);
    }
    rc
}

unsafe fn emet_engine_register_host_module_cbor_inner(
    engine: *mut EmetEngine,
    spec_cbor_ptr: *const u8,
    spec_cbor_len: usize,
    fn_callback: EmetHostFnCallback,
    user_data: *mut c_void,
    out_diag_cbor: *mut EmetBytes,
) -> i32 {
    match catch_unwind(AssertUnwindSafe(|| {
        if !out_diag_cbor.is_null() {
            unsafe {
                *out_diag_cbor = EmetBytes::empty();
            }
        }
        if engine.is_null() {
            write_err_cbor(out_diag_cbor, "null engine pointer", None);
            return 2;
        }
        let Some(spec_bytes) = (unsafe { read_cbor_slice(spec_cbor_ptr, spec_cbor_len) }) else {
            write_err_cbor(out_diag_cbor, "null CBOR host module spec pointer", None);
            return 2;
        };
        let decoded = match parse_cbor(spec_bytes) {
            Ok(v) => v,
            Err(e) => {
                write_err_cbor(
                    out_diag_cbor,
                    &format!("invalid CBOR host module spec: {e}"),
                    None,
                );
                return 2;
            }
        };
        let spec = match parse_host_module_spec_cbor(&decoded, fn_callback, user_data) {
            Ok(s) => s,
            Err(msg) => {
                write_err_cbor(out_diag_cbor, &msg, None);
                return 2;
            }
        };
        let eng = unsafe { &mut *engine };
        match eng.inner.try_register_host_module(spec) {
            Ok(()) => 0,
            Err(diag) => {
                let msg = diag.message().to_owned();
                let bag = DiagnosticBag::new().with(diag);
                write_err_cbor(out_diag_cbor, &msg, Some(&bag));
                1
            }
        }
    })) {
        Ok(rc) => rc,
        Err(payload) => {
            let msg = format!("panic caught at FFI boundary: {}", panic_msg(payload));
            write_err_cbor(out_diag_cbor, &msg, None);
            -1
        }
    }
}

/// Unregisters a previously registered host module by UTF-8 name.
///
/// # Safety
///
/// `engine` must be a valid non-null pointer to [`EmetEngine`], and `name_ptr`
/// must be readable for `name_len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn emet_engine_unregister_host_module(
    engine: *mut EmetEngine,
    name_ptr: *const u8,
    name_len: usize,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if engine.is_null() {
            return 2;
        }
        let Some(name_bytes) = (unsafe { read_cbor_slice(name_ptr, name_len) }) else {
            return 2;
        };
        let Ok(name) = std::str::from_utf8(name_bytes) else {
            return 2;
        };
        if name.trim().is_empty() {
            return 2;
        }
        let eng = unsafe { &mut *engine };
        eng.inner.unregister_host_module(name);
        0
    }))
    .unwrap_or(-1)
}

/// Clears all registered host modules from `engine`.
///
/// # Safety
///
/// `engine` must be a valid non-null pointer to [`EmetEngine`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn emet_engine_clear_host_modules(engine: *mut EmetEngine) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if engine.is_null() {
            return 2;
        }
        let eng = unsafe { &mut *engine };
        eng.inner.clear_host_modules();
        0
    }))
    .unwrap_or(-1)
}

/// Loads and typechecks an in-memory project encoded as RFC 8949 CBOR.
///
/// # Safety
///
/// `engine`, `out_program`, and (when non-null) `out_diag_cbor` must point to
/// valid memory. `files_cbor_ptr` must be readable for `files_cbor_len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn emet_load_memory_project(
    engine: *const EmetEngine,
    files_cbor_ptr: *const u8,
    files_cbor_len: usize,
    out_program: *mut *mut EmetProgram,
    out_diag_cbor: *mut EmetBytes,
) -> i32 {
    let rc = crate::ir_counts::phase("emet_load_memory_project", || unsafe {
        emet_load_memory_project_inner(
            engine,
            files_cbor_ptr,
            files_cbor_len,
            out_program,
            out_diag_cbor,
        )
    });
    if let Some(files) = unsafe { read_cbor_slice(files_cbor_ptr, files_cbor_len) }
        && !out_program.is_null()
    {
        let program = (unsafe { *out_program } as u64).to_le_bytes();
        crate::ffi_record::event(b'L', engine as usize, rc, &[files, &program]);
    }
    rc
}

unsafe fn emet_load_memory_project_inner(
    engine: *const EmetEngine,
    files_cbor_ptr: *const u8,
    files_cbor_len: usize,
    out_program: *mut *mut EmetProgram,
    out_diag_cbor: *mut EmetBytes,
) -> i32 {
    match catch_unwind(AssertUnwindSafe(|| {
        if !out_program.is_null() {
            unsafe {
                *out_program = std::ptr::null_mut();
            }
        }
        if !out_diag_cbor.is_null() {
            unsafe {
                *out_diag_cbor = EmetBytes::empty();
            }
        }
        if engine.is_null() || out_program.is_null() {
            write_err_cbor(out_diag_cbor, "null engine or output pointer", None);
            return 2;
        }
        let Some(cbor_bytes) = (unsafe { read_cbor_slice(files_cbor_ptr, files_cbor_len) }) else {
            write_err_cbor(out_diag_cbor, "null CBOR input pointer", None);
            return 2;
        };
        let decoded = match parse_cbor(cbor_bytes) {
            Ok(v) => v,
            Err(e) => {
                write_err_cbor(out_diag_cbor, &format!("invalid CBOR input: {e}"), None);
                return 2;
            }
        };

        let eng = unsafe { &*engine };
        let (files, cfg_override) = match parse_files_and_config(&decoded, eng.inner.eval_config())
        {
            Ok(pair) => pair,
            Err(msg) => {
                write_err_cbor(out_diag_cbor, &msg, None);
                return 2;
            }
        };

        let res = if let Some(cfg) = cfg_override {
            let mut cloned = eng.inner.clone();
            cloned.set_eval_config(cfg);
            cloned.load_memory_project(&files)
        } else {
            eng.inner.load_memory_project(&files)
        };

        match res {
            Ok(prog) => {
                unsafe {
                    *out_program = Box::into_raw(Box::new(EmetProgram { inner: prog }));
                }
                0
            }
            Err(bag) => {
                write_err_cbor(out_diag_cbor, "project load failed", Some(&bag));
                1
            }
        }
    })) {
        Ok(rc) => rc,
        Err(payload) => {
            let msg = format!("panic caught at FFI boundary: {}", panic_msg(payload));
            write_err_cbor(out_diag_cbor, &msg, None);
            -1
        }
    }
}

/// Frees an [`EmetProgram`] previously returned by [`emet_load_memory_project`].
///
/// # Safety
///
/// `program` must either be null or a valid pointer returned by
/// [`emet_load_memory_project`] that has not already been freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn emet_program_free(program: *mut EmetProgram) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if !program.is_null() {
            crate::ffi_record::event(b'F', program as usize, 0, &[]);
            unsafe {
                drop(Box::from_raw(program));
            }
        }
    }));
}

/// Invokes a function in `program` with CBOR-encoded request and response payloads.
///
/// # Safety
///
/// `program` must be a valid non-null pointer to [`EmetProgram`], `req_cbor_ptr`
/// must be readable for `req_cbor_len` bytes, and `out_resp_cbor` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn emet_call_cbor(
    program: *const EmetProgram,
    req_cbor_ptr: *const u8,
    req_cbor_len: usize,
    out_resp_cbor: *mut EmetBytes,
) -> i32 {
    let rc = crate::ir_counts::phase("emet_call_cbor", || unsafe {
        emet_call_cbor_inner(program, req_cbor_ptr, req_cbor_len, out_resp_cbor)
    });
    if let Some(req) = unsafe { read_cbor_slice(req_cbor_ptr, req_cbor_len) }
        && !out_resp_cbor.is_null()
    {
        let out = unsafe { &*out_resp_cbor };
        let resp = unsafe { read_cbor_slice(out.ptr, out.len) }.unwrap_or(&[]);
        crate::ffi_record::event(b'C', program as usize, rc, &[req, resp]);
    }
    rc
}

unsafe fn emet_call_cbor_inner(
    program: *const EmetProgram,
    req_cbor_ptr: *const u8,
    req_cbor_len: usize,
    out_resp_cbor: *mut EmetBytes,
) -> i32 {
    match catch_unwind(AssertUnwindSafe(|| {
        if !out_resp_cbor.is_null() {
            unsafe {
                *out_resp_cbor = EmetBytes::empty();
            }
        }
        if program.is_null() {
            write_err_cbor(out_resp_cbor, "null program pointer", None);
            return 2;
        }
        let Some(req_bytes) = (unsafe { read_cbor_slice(req_cbor_ptr, req_cbor_len) }) else {
            write_err_cbor(out_resp_cbor, "null CBOR request pointer", None);
            return 2;
        };
        let req = match parse_cbor(req_bytes) {
            Ok(v) => v,
            Err(e) => {
                write_err_cbor(out_resp_cbor, &format!("invalid CBOR request: {e}"), None);
                return 2;
            }
        };

        let Some(fn_name) = req.get("fn").and_then(JsonValue::as_str) else {
            write_err_cbor(out_resp_cbor, "missing string field `fn`", None);
            return 2;
        };
        let raw_args = req.get("args").and_then(JsonValue::as_array).unwrap_or(&[]);
        let mut args = Vec::with_capacity(raw_args.len());
        for a in raw_args {
            match json_to_value(a) {
                Ok(v) => args.push(v),
                Err(msg) => {
                    write_err_cbor(out_resp_cbor, &msg, None);
                    return 2;
                }
            }
        }

        let prog = unsafe { &*program };
        let outcome_res = if let Some(cfg_json) = req.get("config") {
            let cfg = parse_eval_config(cfg_json, &EvalConfig::default());
            prog.inner.call_function_with_config(fn_name, args, &cfg)
        } else {
            prog.inner.call_function(fn_name, args)
        };

        match outcome_res {
            Ok(outcome) if crate::ir_counts::trial(2) => {
                crate::ir_counts::phase("call: value to cbor", || {
                    write_outcome(out_resp_cbor, &outcome);
                });
                0
            }
            Ok(outcome) => {
                let stats_obj = JsonValue::Object(vec![
                    (
                        "steps".into(),
                        JsonValue::Number(outcome.result.stats.steps.to_string()),
                    ),
                    (
                        "tail_calls".into(),
                        JsonValue::Number(outcome.result.stats.tail_calls.to_string()),
                    ),
                    (
                        "max_non_tail_depth".into(),
                        JsonValue::Number(outcome.result.stats.max_non_tail_depth.to_string()),
                    ),
                ]);
                let exit_val = outcome
                    .exit_code
                    .map_or(JsonValue::Null, |c| JsonValue::Number(c.to_string()));
                let resp = JsonValue::Object(vec![
                    ("ok".into(), JsonValue::Bool(true)),
                    (
                        "value".into(),
                        crate::ir_counts::phase("call: value to json", || {
                            value_to_json(&outcome.result.value)
                        }),
                    ),
                    ("stats".into(), stats_obj),
                    ("exit_code".into(), exit_val),
                ]);
                crate::ir_counts::phase("call: json to cbor", || {
                    write_json_as_cbor(out_resp_cbor, &resp);
                    drop(resp);
                });
                0
            }
            Err(bag) => {
                write_err_cbor(out_resp_cbor, "evaluation error", Some(&bag));
                1
            }
        }
    })) {
        Ok(rc) => rc,
        Err(payload) => {
            let msg = format!("panic caught at FFI boundary: {}", panic_msg(payload));
            write_err_cbor(out_resp_cbor, &msg, None);
            -1
        }
    }
}

/// Compiles a loaded [`EmetProgram`] to target bytes via `mimoid` and returns raw output bytes
/// in `out_artifact` plus CBOR-encoded `AbiManifest` metadata in `out_resp_cbor`.
///
/// # Safety
///
/// `program` must be a valid non-null pointer to [`EmetProgram`], `req_cbor_ptr` must be
/// readable for `req_cbor_len` bytes, and `out_artifact` / `out_resp_cbor` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn emet_compile_cbor(
    program: *const EmetProgram,
    req_cbor_ptr: *const u8,
    req_cbor_len: usize,
    out_artifact: *mut EmetBytes,
    out_resp_cbor: *mut EmetBytes,
) -> i32 {
    match catch_unwind(AssertUnwindSafe(|| {
        if !out_artifact.is_null() {
            unsafe {
                *out_artifact = EmetBytes::empty();
            }
        }
        if !out_resp_cbor.is_null() {
            unsafe {
                *out_resp_cbor = EmetBytes::empty();
            }
        }
        if program.is_null() {
            write_err_cbor(out_resp_cbor, "null program pointer", None);
            return 2;
        }
        let Some(req_bytes) = (unsafe { read_cbor_slice(req_cbor_ptr, req_cbor_len) }) else {
            write_err_cbor(out_resp_cbor, "null CBOR request pointer", None);
            return 2;
        };
        let req = match parse_cbor(req_bytes) {
            Ok(v) => v,
            Err(e) => {
                write_err_cbor(out_resp_cbor, &format!("invalid CBOR request: {e}"), None);
                return 2;
            }
        };

        let opts = match parse_compile_options(&req) {
            Ok(o) => o,
            Err(msg) => {
                write_err_cbor(out_resp_cbor, &msg, None);
                return 2;
            }
        };

        let prog = unsafe { &*program };
        match prog.inner.compile(&opts) {
            Ok(compiled) => {
                if !out_artifact.is_null() {
                    unsafe {
                        *out_artifact = EmetBytes::from_vec(compiled.artifact);
                    }
                }
                let resp = JsonValue::Object(vec![
                    ("ok".into(), JsonValue::Bool(true)),
                    (
                        "target".into(),
                        JsonValue::String(compiled.target.as_str().to_owned()),
                    ),
                    ("abi".into(), abi_manifest_to_json(&compiled.abi)),
                ]);
                write_json_as_cbor(out_resp_cbor, &resp);
                0
            }
            Err(bag) => {
                write_err_cbor(out_resp_cbor, "compile failed", Some(&bag));
                1
            }
        }
    })) {
        Ok(rc) => rc,
        Err(payload) => {
            let msg = format!("panic caught at FFI boundary: {}", panic_msg(payload));
            write_err_cbor(out_resp_cbor, &msg, None);
            -1
        }
    }
}

/// Executes a pure IDE query (`format`, `lint`, `semantic_tokens`, `document_symbols`,
/// `hover`, `definition`, `type_definition`, `references`, `completions`, `rename`,
/// `code_actions`, `annotations`, `exports`, `imports`) over CBOR.
///
/// # Safety
///
/// `engine` must be a valid non-null pointer to [`EmetEngine`], `req_cbor_ptr`
/// must be readable for `req_cbor_len` bytes, and `out_resp_cbor` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn emet_ide_query_cbor(
    engine: *const EmetEngine,
    req_cbor_ptr: *const u8,
    req_cbor_len: usize,
    out_resp_cbor: *mut EmetBytes,
) -> i32 {
    let rc = crate::ir_counts::phase("emet_ide_query_cbor", || unsafe {
        emet_ide_query_cbor_inner(engine, req_cbor_ptr, req_cbor_len, out_resp_cbor)
    });
    if let Some(req) = unsafe { read_cbor_slice(req_cbor_ptr, req_cbor_len) } {
        crate::ffi_record::event(b'Q', engine as usize, rc, &[req]);
    }
    rc
}

unsafe fn emet_ide_query_cbor_inner(
    engine: *const EmetEngine,
    req_cbor_ptr: *const u8,
    req_cbor_len: usize,
    out_resp_cbor: *mut EmetBytes,
) -> i32 {
    match catch_unwind(AssertUnwindSafe(|| {
        if !out_resp_cbor.is_null() {
            unsafe {
                *out_resp_cbor = EmetBytes::empty();
            }
        }
        if engine.is_null() {
            write_err_cbor(out_resp_cbor, "null engine pointer", None);
            return 2;
        }
        let Some(req_bytes) = (unsafe { read_cbor_slice(req_cbor_ptr, req_cbor_len) }) else {
            write_err_cbor(out_resp_cbor, "null CBOR request pointer", None);
            return 2;
        };
        let req = match parse_cbor(req_bytes) {
            Ok(v) => v,
            Err(e) => {
                write_err_cbor(out_resp_cbor, &format!("invalid CBOR request: {e}"), None);
                return 2;
            }
        };

        let Some(kind) = req.get("kind").and_then(JsonValue::as_str) else {
            write_err_cbor(out_resp_cbor, "missing string field `kind`", None);
            return 2;
        };

        let eng = unsafe { &*engine };
        match dispatch_ide_query(&eng.inner, kind, &req) {
            Ok(result) => {
                let resp = JsonValue::Object(vec![
                    ("ok".into(), JsonValue::Bool(true)),
                    ("result".into(), result),
                ]);
                write_json_as_cbor(out_resp_cbor, &resp);
                0
            }
            Err((code, msg, bag)) => {
                write_err_cbor(out_resp_cbor, &msg, bag.as_ref());
                code
            }
        }
    })) {
        Ok(rc) => rc,
        Err(payload) => {
            let msg = format!("panic caught at FFI boundary: {}", panic_msg(payload));
            write_err_cbor(out_resp_cbor, &msg, None);
            -1
        }
    }
}

/// Looks up built-in diagnostic explanation metadata for a code such as `"E02102"`.
///
/// # Safety
///
/// `code_ptr` must be readable for `code_len` bytes, and `out_resp_cbor` must be
/// valid when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn emet_explain_cbor(
    code_ptr: *const u8,
    code_len: usize,
    out_resp_cbor: *mut EmetBytes,
) -> i32 {
    match catch_unwind(AssertUnwindSafe(|| {
        if !out_resp_cbor.is_null() {
            unsafe {
                *out_resp_cbor = EmetBytes::empty();
            }
        }
        let Some(code_bytes) = (unsafe { read_cbor_slice(code_ptr, code_len) }) else {
            write_err_cbor(out_resp_cbor, "null diagnostic code pointer", None);
            return 2;
        };
        let Ok(code_str) = std::str::from_utf8(code_bytes) else {
            write_err_cbor(out_resp_cbor, "invalid UTF-8 diagnostic code", None);
            return 2;
        };
        match explain_entry_fields(code_str) {
            Ok(fields) => {
                let mut entries = vec![("ok".into(), JsonValue::Bool(true))];
                entries.extend(fields);
                write_json_as_cbor(out_resp_cbor, &JsonValue::Object(entries));
                0
            }
            Err((rc, msg)) => {
                write_err_cbor(out_resp_cbor, &msg, None);
                rc
            }
        }
    })) {
        Ok(rc) => rc,
        Err(payload) => {
            let msg = format!("panic caught at FFI boundary: {}", panic_msg(payload));
            write_err_cbor(out_resp_cbor, &msg, None);
            -1
        }
    }
}

/// Frees an [`EmetBytes`] buffer previously allocated by the Emet C ABI.
///
/// # Safety
///
/// `buf` must have been returned by an Emet C ABI function or be `EmetBytes::empty()`,
/// and must not be freed more than once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn emet_buffer_free(buf: EmetBytes) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if !buf.ptr.is_null() && buf.cap > 0 {
            unsafe {
                drop(Vec::from_raw_parts(buf.ptr, buf.len, buf.cap));
            }
        }
    }));
}

/// Registers the parser callback of the host for the whole process (Emet ADR 0063).
///
/// `parse` receives UTF-8 source and returns the `{ cst, ast, errors }` CBOR of peg-hs for
/// `grammar/Emet.hpeg` (see [`emet_grammar_source`]). Emet calls `free` exactly once for
/// every non-NULL `out_cbor`, whatever `parse` returned. Returns 0, or 1 when `parse` or
/// `free` is NULL.
///
/// # Safety
///
/// `parse` and `free` must be callable from any thread with `user` until
/// `emet_clear_parser_callback` or a replacing `emet_set_parser_callback` returns.
/// Neither `parse` nor `free` may call `emet_set_parser_callback` or
/// `emet_clear_parser_callback` re-entrantly on the same thread; those functions wait for
/// in-flight `parse_source` callback calls to finish and would deadlock (Emet ADR 0129).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn emet_set_parser_callback(
    parse: Option<crate::parser_backend::EmetParserCallback>,
    free: Option<crate::parser_backend::EmetParserFree>,
    user: *mut c_void,
) -> i32 {
    match (parse, free) {
        (Some(parse), Some(free)) => {
            crate::parser_backend::set_parser_callback(crate::parser_backend::HostParser::new(
                parse, free, user,
            ));
            0
        }
        _ => 1,
    }
}

/// Removes the parser callback of the host (Emet ADR 0063). Returns 0.
///
/// Waits for any in-flight `parse_source` callback call to finish before returning. Must
/// not be called re-entrantly from inside the callback on the same thread (Emet ADR 0129).
#[unsafe(no_mangle)]
pub extern "C" fn emet_clear_parser_callback() -> i32 {
    crate::parser_backend::clear_parser_callback();
    0
}

/// Returns the UTF-8 text of `grammar/Emet.hpeg` (Emet ADR 0063).
/// Release it with [`emet_buffer_free`].
#[unsafe(no_mangle)]
pub extern "C" fn emet_grammar_source() -> EmetBytes {
    EmetBytes::from_vec(crate::cst::GRAMMAR_SOURCE.as_bytes().to_vec())
}

unsafe fn read_cbor_slice<'a>(ptr: *const u8, len: usize) -> Option<&'a [u8]> {
    if len == 0 {
        return Some(&[]);
    }
    if ptr.is_null() {
        return None;
    }
    Some(unsafe { slice::from_raw_parts(ptr, len) })
}

fn dispatch_ide_query(
    engine: &EmbedEngine,
    kind: &str,
    req: &JsonValue,
) -> Result<JsonValue, (i32, String, Option<DiagnosticBag>)> {
    let files = extract_files_map(req.get("files")).unwrap_or_default();
    let file = req
        .get("file")
        .and_then(JsonValue::as_str)
        .unwrap_or("src/main.emet");
    let line = req
        .get("line")
        .and_then(JsonValue::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(0);
    let character = req
        .get("character")
        .and_then(JsonValue::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(0);

    let cfg = parse_eval_config(req, engine.eval_config());
    let opts = IdeQueryOptions {
        host_modules: engine.host_modules(),
        closure_only: cfg.closure_only,
        allowed_effects: cfg.allowed_effects.as_ref(),
    };

    match kind {
        "format" => {
            let src = req
                .get("source")
                .and_then(JsonValue::as_str)
                .or_else(|| files.get(file).map(String::as_str))
                .ok_or_else(|| (2, "missing `source` or matching file".to_owned(), None))?;
            format_text(file, src)
                .map(JsonValue::String)
                .map_err(|bag| (1, "format error".to_owned(), Some(bag)))
        }
        "lint" => {
            let bag = lint_project_with_options(&files, opts);
            Ok(diagnostics_to_json(&bag))
        }
        "semantic_tokens" => {
            let tokens = semantic_tokens_with_options(&files, file, opts);
            Ok(JsonValue::Array(
                tokens
                    .into_iter()
                    .map(|n| JsonValue::Number(n.to_string()))
                    .collect(),
            ))
        }
        "document_symbols" => {
            let syms = document_symbols_with_options(&files, file, opts);
            Ok(JsonValue::Array(
                syms.iter().map(doc_symbol_to_json).collect(),
            ))
        }
        "hover" => Ok(hover_at_with_options(&files, file, line, character, opts)
            .map_or(JsonValue::Null, |h| hover_to_json(&h))),
        "definition" => Ok(
            definition_at_with_options(&files, file, line, character, opts)
                .map_or(JsonValue::Null, |l| location_to_json(&l)),
        ),
        "type_definition" => {
            let locs = type_definition_at_with_options(&files, file, line, character, opts);
            Ok(JsonValue::Array(
                locs.iter().map(location_to_json).collect(),
            ))
        }
        "references" => {
            let include_decl = req
                .get("include_declaration")
                .and_then(JsonValue::as_bool)
                .unwrap_or(true);
            let locs =
                references_at_with_options(&files, file, line, character, include_decl, opts);
            Ok(JsonValue::Array(
                locs.iter().map(location_to_json).collect(),
            ))
        }
        "completions" => {
            let items = completions_at_with_options(&files, file, line, character, opts);
            Ok(JsonValue::Array(
                items.iter().map(completion_to_json).collect(),
            ))
        }
        "rename" => {
            let new_name = req
                .get("new_name")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| (2, "missing `new_name` for rename query".to_owned(), None))?;
            rename_at_with_options(&files, file, line, character, new_name, opts)
                .map(|m| changes_to_json(&m))
                .map_err(|bag| (1, "rename failed".to_owned(), Some(bag)))
        }
        "code_actions" => {
            let (end_line, end_char) = range_end(req, line, character);
            let actions = code_actions_at_with_options(
                &files, file, line, character, end_line, end_char, opts,
            );
            Ok(JsonValue::Array(
                actions.iter().map(code_action_to_json).collect(),
            ))
        }
        "inlay_hints" => {
            let (end_line, end_char) = range_end(req, line, character);
            let hints = inlay_hints_at_with_options(
                &files, file, line, character, end_line, end_char, opts,
            );
            Ok(JsonValue::Array(
                hints.iter().map(inlay_hint_to_json).collect(),
            ))
        }
        "annotations" => {
            let clean = file.trim_start_matches("./").trim_start_matches('/');
            let src = req
                .get("source")
                .and_then(JsonValue::as_str)
                .or_else(|| {
                    files
                        .get(file)
                        .or_else(|| files.get(clean))
                        .map(String::as_str)
                })
                .ok_or_else(|| (2, "missing `source` or matching file".to_owned(), None))?;
            Ok(query_annotations_json(file, src))
        }
        "exports" => {
            let clean = file.trim_start_matches("./").trim_start_matches('/');
            let (exports, bag) = if !files.is_empty() {
                if let Some(src_override) = req.get("source").and_then(JsonValue::as_str) {
                    let mut merged = files;
                    merged.insert(clean.to_owned(), src_override.to_owned());
                    engine.query_exports(&merged, clean)
                } else if files.contains_key(file) || files.contains_key(clean) {
                    engine.query_exports(&files, file)
                } else {
                    return Err((2, "missing `source` or matching file".to_owned(), None));
                }
            } else if let Some(src) = req.get("source").and_then(JsonValue::as_str) {
                engine.query_exports_source(file, src)
            } else {
                return Err((2, "missing `source` or matching file".to_owned(), None));
            };
            Ok(JsonValue::Object(vec![
                (
                    "exports".into(),
                    JsonValue::Array(exports.iter().map(export_info_to_json).collect()),
                ),
                ("diagnostics".into(), diagnostics_to_json(&bag)),
            ]))
        }
        "imports" => {
            let clean = file.trim_start_matches("./").trim_start_matches('/');
            let src = req
                .get("source")
                .and_then(JsonValue::as_str)
                .or_else(|| {
                    files
                        .get(file)
                        .or_else(|| files.get(clean))
                        .map(String::as_str)
                })
                .ok_or_else(|| (2, "missing `source` or matching file".to_owned(), None))?;
            Ok(query_imports_json(file, src))
        }
        "explain" => {
            let code_str = req
                .get("code")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| (2, "missing string field `code`".to_owned(), None))?;
            explain_entry_fields(code_str)
                .map(JsonValue::Object)
                .map_err(|(rc, msg)| (rc, msg, None))
        }
        other => Err((2, format!("unknown IDE query kind `{other}`"), None)),
    }
}

fn explain_entry_fields(code_str: &str) -> Result<Vec<(String, JsonValue)>, (i32, String)> {
    let trimmed = code_str.trim();
    if trimmed.is_empty() {
        return Err((2, "empty diagnostic code".to_owned()));
    }
    let code = DiagnosticCode::parse_normalized(trimmed).map_err(|e| (2, e.to_string()))?;
    let Some(entry) = DiagnosticRegistry::builtin().get(code) else {
        return Err((1, format!("unknown diagnostic code `{code}`")));
    };
    Ok(vec![
        (
            "code".into(),
            JsonValue::String(entry.code.as_str().to_owned()),
        ),
        ("title".into(), JsonValue::String(entry.title.to_owned())),
        ("cause".into(), JsonValue::String(entry.cause.to_owned())),
        (
            "explanation".into(),
            JsonValue::String(entry.explanation.to_owned()),
        ),
        (
            "example".into(),
            JsonValue::String(entry.example.to_owned()),
        ),
        (
            "text".into(),
            JsonValue::String(DiagnosticRegistry::render_entry(entry)),
        ),
    ])
}

fn extract_files_map(val: Option<&JsonValue>) -> Result<BTreeMap<String, String>, String> {
    let Some(JsonValue::Object(entries)) = val else {
        return Err("expected CBOR map of relative paths to source strings".to_owned());
    };
    let mut out = BTreeMap::new();
    for (k, v) in entries {
        let Some(text) = v.as_str() else {
            return Err(format!("file `{k}` content must be a UTF-8 string"));
        };
        out.insert(k.clone(), text.to_owned());
    }
    Ok(out)
}

fn parse_files_and_config(
    val: &JsonValue,
    base_config: &EvalConfig,
) -> Result<(BTreeMap<String, String>, Option<EvalConfig>), String> {
    if let Some(files_val) = val.get("files")
        && matches!(files_val, JsonValue::Object(_))
    {
        let files = extract_files_map(Some(files_val))?;
        let cfg = val.get("config").map(|c| parse_eval_config(c, base_config));
        return Ok((files, cfg));
    }
    let files = extract_files_map(Some(val))?;
    Ok((files, None))
}

fn parse_string_array(val: Option<&JsonValue>, field: &str) -> Result<Vec<String>, String> {
    let Some(v) = val else {
        return Ok(Vec::new());
    };
    let Some(arr) = v.as_array() else {
        return Err(format!("`{field}` must be an array of strings"));
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(s) = item.as_str() else {
            return Err(format!("all elements of `{field}` must be strings"));
        };
        out.push(s.to_owned());
    }
    Ok(out)
}

fn make_c_host_fn_callback(
    module_name: String,
    fn_name: String,
    fn_callback: EmetHostFnCallback,
    user_data_addr: usize,
) -> HostFnCallback {
    match fn_callback {
        Some(cb) => Arc::new(move |_ctx, args| {
            let encoded_args = encode_host_args_cbor(args)?;
            let mut out = EmetBytes::empty();
            let rc = unsafe {
                cb(
                    user_data_addr as *mut c_void,
                    module_name.as_ptr(),
                    module_name.len(),
                    fn_name.as_ptr(),
                    fn_name.len(),
                    encoded_args.as_ptr(),
                    encoded_args.len(),
                    &mut out,
                )
            };
            decode_c_callback_result(rc, out, &format!("{module_name}.{fn_name}"))
        }),
        None => Arc::new(move |_ctx, _args| {
            Err(Box::new(Diagnostic::error(
                DiagnosticCode::from_static("E04001"),
                Span::new("<ffi>", 1, 1, ByteRange::new(0, 0)),
                format!(
                    "host function `{module_name}.{fn_name}` called without registered C ABI function callback"
                ),
            )))
        }),
    }
}

fn parse_host_module_spec_cbor(
    val: &JsonValue,
    fn_callback: EmetHostFnCallback,
    user_data: *mut c_void,
) -> Result<HostModuleSpec, String> {
    let module_name = val
        .get("module_name")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "missing string field `module_name`".to_owned())?
        .to_owned();

    let mut opaque_types = Vec::new();
    if let Some(ot_val) = val.get("opaque_types") {
        let arr = ot_val
            .as_array()
            .ok_or_else(|| "`opaque_types` must be an array".to_owned())?;
        for item in arr {
            let name = item
                .get("name")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| "opaque type entry missing string `name`".to_owned())?
                .to_owned();
            let type_params = parse_string_array(item.get("type_params"), "type_params")?;
            opaque_types.push(HostOpaqueTypeSpec { name, type_params });
        }
    }

    let user_data_addr = user_data as usize;
    let mut functions = Vec::new();
    if let Some(fns_val) = val.get("functions") {
        let arr = fns_val
            .as_array()
            .ok_or_else(|| "`functions` must be an array".to_owned())?;
        for item in arr {
            let name = item
                .get("name")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| "host function entry missing string `name`".to_owned())?
                .to_owned();
            let signature = item
                .get("signature")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| "host function entry missing string `signature`".to_owned())?
                .to_owned();
            let arity = match item.get("arity") {
                Some(v) => {
                    let raw = v.as_u64().ok_or_else(|| {
                        "host function `arity` must be an unsigned integer".to_owned()
                    })?;
                    usize::try_from(raw)
                        .map_err(|_| format!("host function `arity` {raw} overflows usize"))?
                }
                None => signature.split("->").count().saturating_sub(1),
            };
            let required_effect = match item.get("required_effect") {
                None | Some(JsonValue::Null) => None,
                Some(JsonValue::String(s)) => Some(s.clone()),
                Some(_) => {
                    return Err("host function `required_effect` must be string or null".to_owned());
                }
            };
            let callback = make_c_host_fn_callback(
                module_name.clone(),
                name.clone(),
                fn_callback,
                user_data_addr,
            );
            functions.push(HostFunctionSpec {
                name,
                signature,
                arity,
                required_effect,
                callback,
            });
        }
    }

    let mut effects = Vec::new();
    if let Some(effs_val) = val.get("effects") {
        let arr = effs_val
            .as_array()
            .ok_or_else(|| "`effects` must be an array".to_owned())?;
        for item in arr {
            let name = item
                .get("name")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| "host effect entry missing string `name`".to_owned())?
                .to_owned();
            let mut ops = Vec::new();
            if let Some(ops_val) = item.get("ops") {
                let ops_arr = ops_val
                    .as_array()
                    .ok_or_else(|| "host effect `ops` must be an array".to_owned())?;
                for op_item in ops_arr {
                    let op = op_item
                        .get("op")
                        .and_then(JsonValue::as_str)
                        .ok_or_else(|| "host effect op entry missing string `op`".to_owned())?
                        .to_owned();
                    let args = parse_string_array(op_item.get("args"), "args")?;
                    let ret = op_item
                        .get("ret")
                        .and_then(JsonValue::as_str)
                        .ok_or_else(|| "host effect op entry missing string `ret`".to_owned())?
                        .to_owned();
                    ops.push(HostEffectOpSpec { op, args, ret });
                }
            }
            effects.push(HostEffectSpec { name, ops });
        }
    }

    Ok(HostModuleSpec {
        module_name,
        opaque_types,
        functions,
        effects,
    })
}

fn parse_eval_config(val: &JsonValue, base: &EvalConfig) -> EvalConfig {
    let mut cfg = base.clone();
    if let Some(steps) = val.get("step_limit").and_then(JsonValue::as_u64) {
        cfg.step_limit = steps;
    }
    if let Some(depth) = val
        .get("max_non_tail_depth")
        .and_then(JsonValue::as_u64)
        .and_then(|v| usize::try_from(v).ok())
    {
        cfg.max_non_tail_depth = depth;
    }
    if let Some(spread) = val.get("max_return_spread").and_then(JsonValue::as_u64) {
        cfg.max_return_spread = Some(spread);
    }
    if let Some(arr) = val.get("allowed_effects").and_then(JsonValue::as_array) {
        let mut set = BTreeSet::new();
        for item in arr {
            if let Some(s) = item.as_str() {
                set.insert(s.to_owned());
            }
        }
        cfg.allowed_effects = Some(set);
    }
    if let Some(closure_only) = val.get("closure_only").and_then(JsonValue::as_bool) {
        cfg.closure_only = closure_only;
    }
    cfg
}

fn write_json_as_cbor(out: *mut EmetBytes, val: &JsonValue) {
    if out.is_null() {
        return;
    }
    if let Ok(bytes) = encode_cbor(val) {
        unsafe {
            *out = EmetBytes::from_vec(bytes);
        }
    }
}

fn write_err_cbor(out: *mut EmetBytes, message: &str, bag: Option<&DiagnosticBag>) {
    if out.is_null() {
        return;
    }
    let diags_json = bag.map_or_else(|| JsonValue::Array(Vec::new()), diagnostics_to_json);
    let obj = JsonValue::Object(vec![
        ("ok".into(), JsonValue::Bool(false)),
        ("error".into(), JsonValue::String(message.to_owned())),
        ("diagnostics".into(), diags_json),
    ]);
    write_json_as_cbor(out, &obj);
}

fn diagnostics_to_json(bag: &DiagnosticBag) -> JsonValue {
    let arr = bag
        .resolve()
        .into_iter()
        .map(|d| {
            JsonValue::Object(vec![
                (
                    "code".into(),
                    JsonValue::String(d.code().as_str().to_owned()),
                ),
                (
                    "severity".into(),
                    JsonValue::String(format!("{:?}", d.severity())),
                ),
                ("message".into(), JsonValue::String(d.message().to_owned())),
                ("file".into(), JsonValue::String(d.span().file.clone())),
                ("line".into(), JsonValue::Number(d.span().line.to_string())),
                (
                    "column".into(),
                    JsonValue::Number(d.span().column.to_string()),
                ),
            ])
        })
        .collect();
    JsonValue::Array(arr)
}

/// Writes the response of a call. The bytes are those of the JSON value that
/// [`value_to_json`] gives, but no such value is made.
fn write_outcome(out: *mut EmetBytes, outcome: &EvalOutcome) {
    if out.is_null() {
        return;
    }
    let encode = || -> Result<Vec<u8>, CborError> {
        let mut to = CborWriter::default();
        let stats = &outcome.result.stats;
        to.object(4)?;
        to.text("ok");
        to.bool(true);
        to.text("value");
        write_value(&outcome.result.value, &mut to)?;
        to.text("stats");
        to.object(3)?;
        to.text("steps");
        to.number(&stats.steps.to_string());
        to.text("tail_calls");
        to.number(&stats.tail_calls.to_string());
        to.text("max_non_tail_depth");
        to.number(&stats.max_non_tail_depth.to_string());
        to.end();
        to.text("exit_code");
        match outcome.exit_code {
            None => to.null(),
            Some(code) => to.number(&code.to_string()),
        }
        to.end();
        Ok(to.into_bytes())
    };
    if let Ok(bytes) = encode() {
        unsafe {
            *out = EmetBytes::from_vec(bytes);
        }
    }
}

/// Writes `val` as [`value_to_json`] and the encoder of JSON values write it.
fn write_value(val: &Value, to: &mut CborWriter) -> Result<(), CborError> {
    fn tagged(tag: &str, text: &str, to: &mut CborWriter) -> Result<(), CborError> {
        to.object(1)?;
        to.text(tag);
        to.text(text);
        to.end();
        Ok(())
    }
    fn array(items: &[Value], to: &mut CborWriter) -> Result<(), CborError> {
        to.array(items.len())?;
        for item in items {
            write_value(item, to)?;
        }
        to.end();
        Ok(())
    }
    match val {
        Value::Unit => to.null(),
        Value::Bool(b) => to.bool(*b),
        Value::Nat(n) => match n.to_u64() {
            Some(n) => to.uint(n),
            None => tagged("$nat", &n.to_string(), to)?,
        },
        Value::Int(i) => {
            let text = i.to_string();
            if text.parse::<i64>().is_ok() {
                to.number(&text);
            } else {
                tagged("$int", &text, to)?;
            }
        }
        Value::Rat(r) => tagged("$rat", &r.to_string(), to)?,
        Value::String(s) => to.text(s),
        Value::Text(text) => tagged("$text", text, to)?,
        Value::Symbol(s) => tagged("$symbol", s, to)?,
        Value::Function(name) => tagged("$function", name, to)?,
        Value::Tuple(xs) => {
            to.object(1)?;
            to.text("$tuple");
            array(xs, to)?;
            to.end();
        }
        Value::List(xs) => array(xs, to)?,
        Value::Data {
            type_name,
            ctor_name,
            type_module,
            fields,
            field_names,
        } => {
            to.object(1)?;
            to.text("$data");
            to.object(4 + usize::from(field_names.is_some()))?;
            to.text("type");
            to.text(type_name);
            to.text("ctor");
            to.text(ctor_name);
            to.text("module");
            match type_module {
                None => to.null(),
                Some(module) => to.text(module),
            }
            to.text("fields");
            array(fields, to)?;
            if let Some(names) = field_names {
                to.text("field_names");
                to.array(names.len())?;
                for name in names {
                    to.text(name);
                }
                to.end();
            }
            to.end();
            to.end();
        }
        Value::Float(_)
        | Value::Double(_)
        | Value::Char(_)
        | Value::ByteString(_)
        | Value::HostOpaque { .. } => to.json(&value_to_json(val))?,
    }
    Ok(())
}

fn value_to_json(val: &Value) -> JsonValue {
    match val {
        Value::Unit => JsonValue::Null,
        Value::Bool(b) => JsonValue::Bool(*b),
        Value::Nat(n) => {
            let s = n.to_string();
            if s.parse::<u64>().is_ok() {
                JsonValue::Number(s)
            } else {
                JsonValue::Object(vec![("$nat".into(), JsonValue::String(s))])
            }
        }
        Value::Int(i) => {
            let s = i.to_string();
            if s.parse::<i64>().is_ok() {
                JsonValue::Number(s)
            } else {
                JsonValue::Object(vec![("$int".into(), JsonValue::String(s))])
            }
        }
        Value::Rat(r) => JsonValue::Object(vec![("$rat".into(), JsonValue::String(r.to_string()))]),
        Value::Float(x) => {
            let text = Floating::Float(*x).to_string();
            JsonValue::Object(vec![("$float".into(), JsonValue::String(text))])
        }
        Value::Double(x) => {
            let text = Floating::Double(*x).to_string();
            JsonValue::Object(vec![("$double".into(), JsonValue::String(text))])
        }
        Value::Char(c) => {
            JsonValue::Object(vec![("$char".into(), JsonValue::String(c.to_string()))])
        }
        Value::String(s) => JsonValue::String(s.clone()),
        Value::ByteString(bytes) => {
            const HEX: &[u8; 16] = b"0123456789abcdef";
            let hex: String = bytes
                .iter()
                .flat_map(|&byte| {
                    [
                        char::from(HEX[usize::from(byte >> 4)]),
                        char::from(HEX[usize::from(byte & 15)]),
                    ]
                })
                .collect();
            JsonValue::Object(vec![("$bytestring".into(), JsonValue::String(hex))])
        }
        Value::Text(text) => {
            JsonValue::Object(vec![("$text".into(), JsonValue::String(text.clone()))])
        }
        Value::Symbol(s) => {
            JsonValue::Object(vec![("$symbol".into(), JsonValue::String(s.clone()))])
        }
        Value::Tuple(xs) => JsonValue::Object(vec![(
            "$tuple".into(),
            JsonValue::Array(xs.iter().map(value_to_json).collect()),
        )]),
        Value::List(xs) => JsonValue::Array(xs.iter().map(value_to_json).collect()),
        Value::Data {
            type_name,
            ctor_name,
            type_module,
            fields,
            field_names,
        } => {
            let mut entries = vec![
                ("type".into(), JsonValue::String(type_name.clone())),
                ("ctor".into(), JsonValue::String(ctor_name.clone())),
                (
                    "module".into(),
                    type_module
                        .as_ref()
                        .map_or(JsonValue::Null, |m| JsonValue::String(m.clone())),
                ),
                (
                    "fields".into(),
                    JsonValue::Array(fields.iter().map(value_to_json).collect()),
                ),
            ];
            if let Some(names) = field_names {
                entries.push((
                    "field_names".into(),
                    JsonValue::Array(names.iter().map(|n| JsonValue::String(n.clone())).collect()),
                ));
            }
            JsonValue::Object(vec![("$data".into(), JsonValue::Object(entries))])
        }
        Value::Function(name) => {
            JsonValue::Object(vec![("$function".into(), JsonValue::String(name.clone()))])
        }
        Value::HostOpaque { type_tag, handle } => JsonValue::Object(vec![(
            "$host_opaque".into(),
            JsonValue::Object(vec![
                ("type_tag".into(), JsonValue::String(type_tag.clone())),
                ("handle".into(), JsonValue::Number(handle.to_string())),
            ]),
        )]),
    }
}

/// The value of `val`. The numbers in it have the limits of a run with the default
/// configuration.
fn json_to_value(val: &JsonValue) -> Result<Value, String> {
    json_part_to_value(val, &mut StepLimit::new(DEFAULT_STEP_LIMIT))
}

fn json_part_to_value(val: &JsonValue, meter: &mut StepLimit) -> Result<Value, String> {
    match val {
        JsonValue::Null => Ok(Value::Unit),
        JsonValue::Bool(b) => Ok(Value::Bool(*b)),
        JsonValue::Number(raw) => {
            if let Ok(i) = raw.parse::<i64>() {
                Ok(Value::Int(BigInt::from_i64(i)))
            } else if let Ok(u) = raw.parse::<u64>() {
                Ok(Value::Nat(BigNat::from_u64(u)))
            } else {
                BigInt::from_decimal(raw, meter)
                    .map(Value::Int)
                    .map_err(|e| format!("invalid CBOR integer `{raw}`: {e}"))
            }
        }
        JsonValue::String(s) => Ok(Value::String(s.clone())),
        JsonValue::Array(xs) => {
            let mut out = Vec::with_capacity(xs.len());
            for x in xs {
                out.push(json_part_to_value(x, meter)?);
            }
            Ok(Value::List(out))
        }
        JsonValue::Object(_) => {
            if let Some(val) = val.get("$bytestring") {
                let hex = val
                    .as_str()
                    .ok_or("expected hexadecimal string in $bytestring")?;
                if !hex.len().is_multiple_of(2) {
                    return Err("invalid $bytestring: odd hexadecimal length".into());
                }
                let decode = |byte| {
                    char::from(byte)
                        .to_digit(16)
                        .map(|n| n as u8)
                        .ok_or("invalid $bytestring: expected hexadecimal digits")
                };
                let (pairs, tail) = hex.as_bytes().as_chunks::<2>();
                debug_assert!(tail.is_empty());
                let bytes = pairs
                    .iter()
                    .map(|[hi, lo]| Ok((decode(*hi)? << 4) | decode(*lo)?))
                    .collect::<Result<Vec<_>, &str>>()?;
                return Ok(Value::ByteString(bytes));
            }
            if let Some(val) = val.get("$text") {
                return val
                    .as_str()
                    .map(|text| Value::Text(text.to_owned()))
                    .ok_or_else(|| "expected UTF-8 string in $text".into());
            }
            if let Some(nat_str) = val.get("$nat").and_then(JsonValue::as_str) {
                return BigNat::from_decimal(nat_str, meter)
                    .map(Value::Nat)
                    .map_err(|e| format!("invalid $nat `{nat_str}`: {e}"));
            }
            if let Some(int_str) = val.get("$int").and_then(JsonValue::as_str) {
                return BigInt::from_decimal(int_str, meter)
                    .map(Value::Int)
                    .map_err(|e| format!("invalid $int `{int_str}`: {e}"));
            }
            if let Some(rat_str) = val.get("$rat").and_then(JsonValue::as_str) {
                return parse_rat_str(rat_str, meter)
                    .map(Value::Rat)
                    .map_err(|e| format!("invalid $rat `{rat_str}`: {e}"));
            }
            for (key, width) in [("$float", FloatWidth::F32), ("$double", FloatWidth::F64)] {
                if let Some(text) = val.get(key).and_then(JsonValue::as_str) {
                    return Floating::read(width, text)
                        .map(Value::from)
                        .ok_or_else(|| format!("invalid {key} `{text}`"));
                }
            }
            if let Some(ch_str) = val.get("$char").and_then(JsonValue::as_str) {
                let mut chars = ch_str.chars();
                if let (Some(c), None) = (chars.next(), chars.next()) {
                    return Ok(Value::Char(c));
                }
                return Err(format!("invalid $char `{ch_str}`"));
            }
            if let Some(sym) = val.get("$symbol").and_then(JsonValue::as_str) {
                return Ok(Value::Symbol(sym.to_owned()));
            }
            if let Some(tuple_arr) = val.get("$tuple").and_then(JsonValue::as_array) {
                let mut out = Vec::with_capacity(tuple_arr.len());
                for x in tuple_arr {
                    out.push(json_part_to_value(x, meter)?);
                }
                return Ok(Value::Tuple(out));
            }
            if let Some(opaque) = val.get("$host_opaque") {
                let tag = opaque
                    .get("type_tag")
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| "missing $host_opaque.type_tag".to_owned())?;
                let handle = opaque
                    .get("handle")
                    .and_then(JsonValue::as_u64)
                    .ok_or_else(|| "missing $host_opaque.handle".to_owned())?;
                return Ok(Value::HostOpaque {
                    type_tag: tag.to_owned(),
                    handle,
                });
            }
            if let Some(data) = val.get("$data") {
                let type_name = data
                    .get("type")
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| "missing $data.type".to_owned())?
                    .to_owned();
                let ctor_name = data
                    .get("ctor")
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| "missing $data.ctor".to_owned())?
                    .to_owned();
                let type_module = match data.get("module") {
                    None | Some(JsonValue::Null) => None,
                    Some(JsonValue::String(s)) => Some(s.clone()),
                    Some(_) => {
                        return Err("invalid $data.module (expected string or null)".to_owned());
                    }
                };
                let raw_fields = data
                    .get("fields")
                    .and_then(JsonValue::as_array)
                    .unwrap_or(&[]);
                let field_names =
                    data.get("field_names")
                        .and_then(JsonValue::as_array)
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|n| n.as_str().map(str::to_owned))
                                .collect()
                        });
                // CBOR unsigned integers decode as Int when they fit in i64.
                // The built-in Bytes schema supplies the Nat field type.
                if type_name == "Bytes"
                    && ctor_name == "Bytes"
                    && type_module.is_none()
                    && field_names.is_none()
                    && let [JsonValue::Array(items)] = raw_fields
                    && let Some(bytes) = items
                        .iter()
                        .map(|item| item.as_u64().and_then(|n| u8::try_from(n).ok()))
                        .collect::<Option<Vec<_>>>()
                {
                    return Ok(crate::runtime::bytes_to_value(&bytes));
                }
                let mut fields = Vec::with_capacity(raw_fields.len());
                for f in raw_fields {
                    fields.push(json_part_to_value(f, meter)?);
                }
                return Ok(Value::Data {
                    type_name,
                    ctor_name,
                    type_module,
                    fields,
                    field_names,
                });
            }
            Err("unsupported CBOR object value representation".to_owned())
        }
    }
}

/// Reads `$rat`: a fraction, or a decimal number. An exponent can make a large number from a
/// short text, so the parts of a number with one have the limit of a literal.
pub(crate) fn parse_rat_str(raw: &str, meter: &mut StepLimit) -> Result<BigRat, NumericError> {
    if let Some((num, den)) = raw.split_once('/') {
        let num = BigInt::from_decimal(num.trim(), meter)?;
        let den = BigNat::from_decimal(den.trim(), meter)?;
        return BigRat::new(num, den, meter);
    }
    let limit = if raw.contains('e') {
        RatLimit::Literal
    } else {
        RatLimit::Value
    };
    let digits = raw.strip_prefix('-');
    let r = BigRat::from_decimal(digits.unwrap_or(raw), limit, meter)?;
    Ok(if digits.is_some() { r.negate() } else { r })
}

fn pos_to_json(p: IdePosition) -> JsonValue {
    JsonValue::Object(vec![
        ("line".into(), JsonValue::Number(p.line.to_string())),
        (
            "character".into(),
            JsonValue::Number(p.character.to_string()),
        ),
    ])
}

fn range_to_json(r: IdeRange) -> JsonValue {
    JsonValue::Object(vec![
        ("start".into(), pos_to_json(r.start)),
        ("end".into(), pos_to_json(r.end)),
    ])
}

fn location_to_json(loc: &IdeLocation) -> JsonValue {
    JsonValue::Object(vec![
        ("file".into(), JsonValue::String(loc.file.clone())),
        ("range".into(), range_to_json(loc.range)),
    ])
}

fn hover_to_json(h: &IdeHover) -> JsonValue {
    let mut entries = vec![("contents".into(), JsonValue::String(h.contents.clone()))];
    if let Some(r) = h.range {
        entries.push(("range".into(), range_to_json(r)));
    }
    JsonValue::Object(entries)
}

fn completion_to_json(c: &IdeCompletionItem) -> JsonValue {
    let mut entries = vec![
        ("label".into(), JsonValue::String(c.label.clone())),
        ("kind".into(), JsonValue::Number(c.kind.to_string())),
    ];
    if let Some(d) = &c.detail {
        entries.push(("detail".into(), JsonValue::String(d.clone())));
    }
    JsonValue::Object(entries)
}

fn edit_to_json(e: &IdeTextEdit) -> JsonValue {
    JsonValue::Object(vec![
        ("range".into(), range_to_json(e.range)),
        ("new_text".into(), JsonValue::String(e.new_text.clone())),
    ])
}

fn changes_to_json(changes: &BTreeMap<String, Vec<IdeTextEdit>>) -> JsonValue {
    JsonValue::Object(
        changes
            .iter()
            .map(|(file, edits)| {
                (
                    file.clone(),
                    JsonValue::Array(edits.iter().map(edit_to_json).collect()),
                )
            })
            .collect(),
    )
}

/// The `end_line` and `end_character` of a range query, defaulting to its start.
fn range_end(req: &JsonValue, line: usize, character: usize) -> (usize, usize) {
    let field = |key: &str| {
        req.get(key)
            .and_then(JsonValue::as_u64)
            .and_then(|v| usize::try_from(v).ok())
    };
    (
        field("end_line").unwrap_or(line),
        field("end_character").unwrap_or(character),
    )
}

fn inlay_hint_to_json(h: &IdeInlayHint) -> JsonValue {
    let mut entries = vec![
        (
            "line".into(),
            JsonValue::Number(h.position.line.to_string()),
        ),
        (
            "character".into(),
            JsonValue::Number(h.position.character.to_string()),
        ),
        ("label".into(), JsonValue::String(h.label.clone())),
    ];
    if let Some(tooltip) = &h.tooltip {
        entries.push(("tooltip".into(), JsonValue::String(tooltip.clone())));
    }
    JsonValue::Object(entries)
}

fn code_action_to_json(a: &IdeCodeAction) -> JsonValue {
    JsonValue::Object(vec![
        ("title".into(), JsonValue::String(a.title.clone())),
        ("kind".into(), JsonValue::String(a.kind.clone())),
        ("edits".into(), changes_to_json(&a.edits)),
    ])
}

fn doc_symbol_to_json(s: &IdeDocumentSymbol) -> JsonValue {
    let mut entries = vec![
        ("name".into(), JsonValue::String(s.name.clone())),
        ("kind".into(), JsonValue::Number(s.kind.to_string())),
        ("range".into(), range_to_json(s.range)),
        ("selection_range".into(), range_to_json(s.selection_range)),
        (
            "children".into(),
            JsonValue::Array(s.children.iter().map(doc_symbol_to_json).collect()),
        ),
        (
            "annotations".into(),
            JsonValue::Array(s.annotations.iter().map(annotation_info_to_json).collect()),
        ),
    ];
    if let Some(d) = &s.detail {
        entries.push(("detail".into(), JsonValue::String(d.clone())));
    }
    JsonValue::Object(entries)
}

fn annotation_info_to_json(ann: &AnnotationInfo) -> JsonValue {
    annotation_to_json(&ann.name, &ann.args)
}

fn type_struct_to_json(ts: &TypeStruct) -> JsonValue {
    match ts {
        TypeStruct::Unit => {
            JsonValue::Object(vec![("kind".into(), JsonValue::String("unit".into()))])
        }
        TypeStruct::Con { name, args } => JsonValue::Object(vec![
            ("kind".into(), JsonValue::String("con".into())),
            ("name".into(), JsonValue::String(name.clone())),
            (
                "args".into(),
                JsonValue::Array(args.iter().map(type_struct_to_json).collect()),
            ),
        ]),
        TypeStruct::QualCon { module, name, args } => JsonValue::Object(vec![
            ("kind".into(), JsonValue::String("qual_con".into())),
            (
                "module".into(),
                JsonValue::Array(
                    module
                        .iter()
                        .map(|m| JsonValue::String(m.clone()))
                        .collect(),
                ),
            ),
            ("name".into(), JsonValue::String(name.clone())),
            (
                "args".into(),
                JsonValue::Array(args.iter().map(type_struct_to_json).collect()),
            ),
        ]),
        TypeStruct::Var { name } => JsonValue::Object(vec![
            ("kind".into(), JsonValue::String("var".into())),
            ("name".into(), JsonValue::String(name.clone())),
        ]),
        TypeStruct::List { elem } => JsonValue::Object(vec![
            ("kind".into(), JsonValue::String("list".into())),
            ("elem".into(), type_struct_to_json(elem)),
        ]),
        TypeStruct::Tuple { elems } => JsonValue::Object(vec![
            ("kind".into(), JsonValue::String("tuple".into())),
            (
                "elems".into(),
                JsonValue::Array(elems.iter().map(type_struct_to_json).collect()),
            ),
        ]),
        TypeStruct::Arrow {
            param,
            ret,
            effects,
            open_row,
        } => JsonValue::Object(vec![
            ("kind".into(), JsonValue::String("arrow".into())),
            ("param".into(), type_struct_to_json(param)),
            ("ret".into(), type_struct_to_json(ret)),
            (
                "effects".into(),
                JsonValue::Array(
                    effects
                        .iter()
                        .map(|e| JsonValue::String(e.clone()))
                        .collect(),
                ),
            ),
            (
                "open_row".into(),
                open_row
                    .as_ref()
                    .map_or(JsonValue::Null, |r| JsonValue::String(r.clone())),
            ),
        ]),
        TypeStruct::App { head, args } => JsonValue::Object(vec![
            ("kind".into(), JsonValue::String("app".into())),
            ("head".into(), type_struct_to_json(head)),
            (
                "args".into(),
                JsonValue::Array(args.iter().map(type_struct_to_json).collect()),
            ),
        ]),
    }
}

fn export_info_to_json(exp: &ExportInfo) -> JsonValue {
    JsonValue::Object(vec![
        ("name".into(), JsonValue::String(exp.name.clone())),
        ("signature".into(), JsonValue::String(exp.signature.clone())),
        ("arity".into(), JsonValue::Number(exp.arity.to_string())),
        (
            "visibility".into(),
            JsonValue::String(exp.visibility.clone()),
        ),
        (
            "annotations".into(),
            JsonValue::Array(
                exp.annotations
                    .iter()
                    .map(annotation_info_to_json)
                    .collect(),
            ),
        ),
        (
            "params".into(),
            JsonValue::Array(exp.params.iter().map(type_struct_to_json).collect()),
        ),
        ("return_type".into(), type_struct_to_json(&exp.return_type)),
        (
            "effects".into(),
            JsonValue::Array(
                exp.effects
                    .iter()
                    .map(|e| JsonValue::String(e.clone()))
                    .collect(),
            ),
        ),
        (
            "open_row".into(),
            exp.open_row
                .as_ref()
                .map_or(JsonValue::Null, |r| JsonValue::String(r.clone())),
        ),
        (
            "declaration_line".into(),
            JsonValue::Number(exp.declaration_line.to_string()),
        ),
    ])
}

fn query_annotations_json(file: &str, src: &str) -> JsonValue {
    let mut bag = DiagnosticBag::new();
    let Some(module) = parse_module_recover(file, src, &mut bag) else {
        return JsonValue::Array(Vec::new());
    };
    let mut sig_info: BTreeMap<&str, (usize, String, &[Annotation])> = BTreeMap::new();
    let mut eq_anns: BTreeMap<&str, Vec<&Annotation>> = BTreeMap::new();
    for decl in &module.decls {
        match &decl.node {
            Decl::TypeSig {
                annotations,
                vis,
                name,
                ..
            } => {
                let line = Span::from_source(file, src, decl.span.start, decl.span.end).line;
                sig_info.entry(name.as_str()).or_insert((
                    line,
                    vis.to_string(),
                    annotations.as_slice(),
                ));
            }
            Decl::FunEq(eq) if !eq.annotations.is_empty() => {
                eq_anns
                    .entry(eq.name.as_str())
                    .or_default()
                    .extend(eq.annotations.iter());
            }
            _ => {}
        }
    }

    let mut out = Vec::new();
    let mut seen_fns: BTreeSet<&str> = BTreeSet::new();
    let push_entry = |out: &mut Vec<JsonValue>,
                      kind: &str,
                      name: &str,
                      visibility: &str,
                      line: usize,
                      anns: &[&Annotation]| {
        if anns.is_empty() {
            return;
        }
        out.push(JsonValue::Object(vec![
            (
                "declaration_kind".into(),
                JsonValue::String(kind.to_owned()),
            ),
            (
                "declaration_name".into(),
                JsonValue::String(name.to_owned()),
            ),
            (
                "visibility".into(),
                JsonValue::String(visibility.to_owned()),
            ),
            ("line".into(), JsonValue::Number(line.to_string())),
            (
                "annotations".into(),
                JsonValue::Array(
                    anns.iter()
                        .map(|a| annotation_to_json(&a.name, &a.args))
                        .collect(),
                ),
            ),
        ]));
    };

    for decl in &module.decls {
        let line = Span::from_source(file, src, decl.span.start, decl.span.end).line;
        match &decl.node {
            Decl::Import {
                annotations,
                vis,
                target,
                ..
            } => {
                let name = match target {
                    ImportTarget::ModulePath(segs) => segs.join("::"),
                    ImportTarget::RelativePath(p) => p.clone(),
                };
                let refs: Vec<&Annotation> = annotations.iter().collect();
                push_entry(&mut out, "import", &name, &vis.to_string(), line, &refs);
            }
            Decl::Data {
                annotations,
                vis,
                name,
                ..
            } => {
                let refs: Vec<&Annotation> = annotations.iter().collect();
                push_entry(&mut out, "data", name, &vis.to_string(), line, &refs);
            }
            Decl::TypeAlias {
                annotations,
                vis,
                name,
                ..
            } => {
                let refs: Vec<&Annotation> = annotations.iter().collect();
                push_entry(&mut out, "type", name, &vis.to_string(), line, &refs);
            }
            Decl::Class {
                annotations,
                vis,
                name,
                ..
            } => {
                let refs: Vec<&Annotation> = annotations.iter().collect();
                push_entry(&mut out, "class", name, &vis.to_string(), line, &refs);
            }
            Decl::Effect {
                annotations,
                vis,
                name,
                ..
            } => {
                let refs: Vec<&Annotation> = annotations.iter().collect();
                push_entry(&mut out, "effect", name, &vis.to_string(), line, &refs);
            }
            Decl::Instance {
                annotations,
                class_name,
                ..
            } => {
                let refs: Vec<&Annotation> = annotations.iter().collect();
                push_entry(&mut out, "instance", class_name, "private", line, &refs);
            }
            Decl::Default { annotations, .. } => {
                let refs: Vec<&Annotation> = annotations.iter().collect();
                push_entry(&mut out, "default", "default", "private", line, &refs);
            }
            Decl::TypeSig {
                annotations,
                vis,
                name,
                ..
            } => {
                if seen_fns.insert(name.as_str()) {
                    let mut refs: Vec<&Annotation> = annotations.iter().collect();
                    if let Some(extra) = eq_anns.get(name.as_str()) {
                        refs.extend(extra.iter().copied());
                    }
                    push_entry(&mut out, "function", name, &vis.to_string(), line, &refs);
                }
            }
            Decl::FunEq(eq) => {
                if seen_fns.insert(eq.name.as_str()) {
                    let (eff_line, vis_str, sig_refs) = sig_info
                        .get(eq.name.as_str())
                        .map_or((line, "private".to_owned(), &[][..]), |(l, v, s)| {
                            (*l, v.clone(), *s)
                        });
                    let mut refs: Vec<&Annotation> = sig_refs.iter().collect();
                    if let Some(extra) = eq_anns.get(eq.name.as_str()) {
                        refs.extend(extra.iter().copied());
                    }
                    push_entry(&mut out, "function", &eq.name, &vis_str, eff_line, &refs);
                }
            }
        }
    }
    let _ = annotation_value_to_json;
    JsonValue::Array(out)
}

fn query_imports_json(file: &str, src: &str) -> JsonValue {
    let mut bag = DiagnosticBag::new();
    let Some(module) = parse_module_recover(file, src, &mut bag) else {
        return JsonValue::Array(Vec::new());
    };
    let mut out = Vec::new();
    for decl in &module.decls {
        if let Decl::Import {
            vis,
            target,
            items,
            empty,
            ..
        } = &decl.node
        {
            let line = Span::from_source(file, src, decl.span.start, decl.span.end).line;
            let (target_kind, module_path, relative_path, raw_target) = match target {
                ImportTarget::ModulePath(segs) => (
                    "module",
                    JsonValue::Array(segs.iter().map(|s| JsonValue::String(s.clone())).collect()),
                    JsonValue::Null,
                    segs.join("::"),
                ),
                ImportTarget::RelativePath(p) => (
                    "relative",
                    JsonValue::Null,
                    JsonValue::String(p.clone()),
                    p.clone(),
                ),
            };
            let items_json = match items {
                ImportItems::All => JsonValue::String("all".into()),
                ImportItems::Module => JsonValue::String("module".into()),
                ImportItems::Empty => JsonValue::String("empty".into()),
                ImportItems::Named(names) => JsonValue::Object(vec![(
                    "named".into(),
                    JsonValue::Array(names.iter().map(|n| JsonValue::String(n.clone())).collect()),
                )]),
            };
            out.push(JsonValue::Object(vec![
                (
                    "target_kind".into(),
                    JsonValue::String(target_kind.to_owned()),
                ),
                ("module_path".into(), module_path),
                ("relative_path".into(), relative_path),
                ("raw_target".into(), JsonValue::String(raw_target)),
                ("items".into(), items_json),
                ("empty".into(), JsonValue::Bool(*empty)),
                ("visibility".into(), JsonValue::String(vis.to_string())),
                ("line".into(), JsonValue::Number(line.to_string())),
            ]));
        }
    }
    JsonValue::Array(out)
}

fn parse_compile_options(req: &JsonValue) -> Result<EmbedCompileOptions, String> {
    let mut opts = EmbedCompileOptions::default();
    if let Some(t) = req.get("target").and_then(JsonValue::as_str) {
        opts.target = TargetTriple::parse(t)?;
    }
    if let Some(e) = req.get("emit").and_then(JsonValue::as_str) {
        opts.emit = match e {
            "auto" | "wasm" => EmbedEmitKind::Auto,
            "exe" => EmbedEmitKind::Exe,
            "obj" => EmbedEmitKind::Obj,
            "staticlib" | "static-lib" | "static_lib" => EmbedEmitKind::StaticLib,
            "sharedlib" | "shared-lib" | "shared_lib" => EmbedEmitKind::SharedLib,
            other => return Err(format!("unsupported emit kind `{other}`")),
        };
    }
    if let Some(opt) = req.get("optimize").and_then(JsonValue::as_bool) {
        opts.optimize = opt;
    }
    if let Some(tc) = req.get("tail_call").and_then(JsonValue::as_bool) {
        opts.tail_call = tc;
    }
    if let Some(c) = req.get("concurrency").and_then(JsonValue::as_str) {
        opts.concurrency = match c {
            "single_thread" | "single-thread" | "SingleThread" => {
                mimoid::ConcurrencyMode::SingleThread
            }
            "multi_thread" | "multi-thread" | "MultiThread" => mimoid::ConcurrencyMode::MultiThread,
            other => return Err(format!("unsupported concurrency mode `{other}`")),
        };
    }
    if let Some(mod_name) = req.get("host_import_module").and_then(JsonValue::as_str) {
        opts.host_import_module = mod_name.to_owned();
    }
    if let Some(hd) = req.get("host_dispatch").and_then(JsonValue::as_str) {
        opts.host_dispatch = match hd {
            "context_table" | "ContextTable" => HostDispatchMode::ContextTable,
            "direct_extern" | "DirectExtern" => HostDispatchMode::DirectExtern,
            other => return Err(format!("unsupported host_dispatch `{other}`")),
        };
    }
    if let Some(sp) = req.get("symbol_prefix") {
        opts.symbol_prefix = match sp {
            JsonValue::Null => None,
            JsonValue::String(s) => Some(s.clone()),
            _ => return Err("symbol_prefix must be string or null".to_owned()),
        };
    }
    if let Some(m) = req.get("metering").and_then(JsonValue::as_str) {
        opts.limits.metering = match m {
            "disabled" => MeteringMode::Disabled,
            "aggregated" => MeteringMode::Aggregated,
            "exact" => MeteringMode::Exact,
            other => return Err(format!("unsupported metering mode `{other}`")),
        };
    }
    if let Some(sl) = req.get("step_limit") {
        if let Some(JsonValue::Number(raw)) = Some(sl) {
            opts.limits.default_step_limit = raw
                .parse::<i64>()
                .map_err(|_| format!("invalid step_limit `{raw}`"))?;
        } else {
            return Err("step_limit must be an integer".to_owned());
        }
    }
    if let Some(dl) = req.get("depth_limit").and_then(JsonValue::as_u64) {
        opts.limits.default_depth_limit =
            u32::try_from(dl).map_err(|_| format!("depth_limit {dl} overflows u32"))?;
    }
    if let Some(hl) = req.get("heap_limit_bytes") {
        opts.limits.heap_limit_bytes = match hl {
            JsonValue::Null => None,
            val => Some(
                val.as_u64()
                    .ok_or_else(|| "heap_limit_bytes must be integer or null".to_owned())?,
            ),
        };
    }
    if let Some(tm) = req.get("trap_mode").and_then(JsonValue::as_str) {
        opts.limits.trap_mode = match tm {
            "wasm_trap" | "WasmTrap" => TrapMode::WasmTrap,
            "structured_error" | "StructuredError" => TrapMode::StructuredError,
            other => return Err(format!("unsupported trap_mode `{other}`")),
        };
    }
    if let Some(exports) = req.get("entry_exports") {
        opts.entry_exports = match exports {
            JsonValue::Null => None,
            JsonValue::Array(items) => {
                let mut names = Vec::with_capacity(items.len());
                for item in items {
                    let s = item
                        .as_str()
                        .ok_or_else(|| "entry_exports elements must be strings".to_owned())?;
                    names.push(s.to_owned());
                }
                Some(names)
            }
            _ => return Err("entry_exports must be an array of strings or null".to_owned()),
        };
    }
    if let Some(constraints) = req.get("constraints") {
        opts.constraints = parse_compile_constraints(constraints)?;
    }
    Ok(opts)
}

fn parse_compile_constraints(val: &JsonValue) -> Result<CompileConstraints, String> {
    match val {
        JsonValue::Null => Ok(CompileConstraints::default()),
        JsonValue::Object(entries) => {
            let mut out = CompileConstraints::default();
            for (k, v) in entries {
                let flag = v
                    .as_bool()
                    .ok_or_else(|| format!("constraints.{k} must be a boolean"))?;
                match k.as_str() {
                    "forbid_effects" => out.forbid_effects = flag,
                    "forbid_host_imports" => out.forbid_host_imports = flag,
                    "forbid_recursion" => out.forbid_recursion = flag,
                    "forbid_lazy" => out.forbid_lazy = flag,
                    other => return Err(format!("unsupported constraint `{other}`")),
                }
            }
            Ok(out)
        }
        _ => Err("constraints must be an object or null".to_owned()),
    }
}

fn mimoid_val_type_str(vt: MimoidValType) -> &'static str {
    match vt {
        MimoidValType::Scalar => "scalar",
        MimoidValType::HeapPtr => "heap_ptr",
        MimoidValType::SmallInt => "small_int",
        MimoidValType::Unknown => "unknown",
        MimoidValType::HostOpaque => "host_opaque",
        MimoidValType::Float64 => "float64",
        MimoidValType::Bytes => "bytes",
        MimoidValType::Simd128 => "simd128",
        MimoidValType::Simd256 => "simd256",
        MimoidValType::TaggedImm63 => "tagged_imm63",
    }
}

fn purity_str(p: mimoid::Purity) -> &'static str {
    match p {
        mimoid::Purity::TotalPure => "total_pure",
        mimoid::Purity::PartialPure => "partial_pure",
        mimoid::Purity::ReadOnlyEffect => "read_only_effect",
        mimoid::Purity::MutOrHostEffect => "mut_or_host_effect",
    }
}

fn abi_manifest_to_json(abi: &AbiManifest) -> JsonValue {
    let exports = abi
        .exports
        .iter()
        .map(|f| {
            JsonValue::Object(vec![
                ("name".into(), JsonValue::String(f.name.clone())),
                (
                    "params".into(),
                    JsonValue::Array(
                        f.params
                            .iter()
                            .map(|vt| JsonValue::String(mimoid_val_type_str(*vt).to_owned()))
                            .collect(),
                    ),
                ),
                (
                    "ret".into(),
                    JsonValue::String(mimoid_val_type_str(f.ret).to_owned()),
                ),
            ])
        })
        .collect();
    let ctors = abi
        .ctors
        .iter()
        .map(|c| {
            JsonValue::Object(vec![
                ("name".into(), JsonValue::String(c.name.clone())),
                ("tag".into(), JsonValue::Number(c.tag.to_string())),
                ("arity".into(), JsonValue::Number(c.arity.to_string())),
                (
                    "field_types".into(),
                    JsonValue::Array(
                        c.field_types
                            .iter()
                            .map(|vt| JsonValue::String(mimoid_val_type_str(*vt).to_owned()))
                            .collect(),
                    ),
                ),
            ])
        })
        .collect();
    let host_effects = abi
        .host_effects
        .iter()
        .map(|he| {
            JsonValue::Object(vec![
                (
                    "eff".into(),
                    he.eff
                        .as_ref()
                        .map_or(JsonValue::Null, |s| JsonValue::String(s.clone())),
                ),
                ("op".into(), JsonValue::String(he.op.clone())),
                (
                    "params".into(),
                    JsonValue::Array(
                        he.params
                            .iter()
                            .map(|vt| JsonValue::String(mimoid_val_type_str(*vt).to_owned()))
                            .collect(),
                    ),
                ),
                (
                    "ret".into(),
                    JsonValue::String(mimoid_val_type_str(he.ret).to_owned()),
                ),
                (
                    "purity".into(),
                    JsonValue::String(purity_str(he.purity).to_owned()),
                ),
                (
                    "import_module".into(),
                    he.import_module
                        .as_ref()
                        .map_or(JsonValue::Null, |s| JsonValue::String(s.clone())),
                ),
                (
                    "import_name".into(),
                    he.import_name
                        .as_ref()
                        .map_or(JsonValue::Null, |s| JsonValue::String(s.clone())),
                ),
                ("metered".into(), JsonValue::Bool(he.metered)),
            ])
        })
        .collect();
    let host_opaque_types = abi
        .host_opaque_types
        .iter()
        .map(|s| JsonValue::String(s.clone()))
        .collect();
    JsonValue::Object(vec![
        ("exports".into(), JsonValue::Array(exports)),
        ("ctors".into(), JsonValue::Array(ctors)),
        ("host_effects".into(), JsonValue::Array(host_effects)),
        (
            "host_opaque_types".into(),
            JsonValue::Array(host_opaque_types),
        ),
    ])
}

fn panic_msg(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adr0146_i5_json_keeps_floating_point_numbers() {
        let doubles = [0.1, -0.0, 1e23, f64::INFINITY, f64::NAN];
        let floats = [0.1, -0.0, 1e-45, f32::NEG_INFINITY, f32::NAN];
        let values = doubles
            .map(|x| Value::from(Floating::from(x)))
            .into_iter()
            .chain(floats.map(|x| Value::from(Floating::from(x))));
        for value in values {
            assert_eq!(json_to_value(&value_to_json(&value)), Ok(value));
        }
        let json = value_to_json(&Value::from(Floating::from(0.1f64)));
        assert_eq!(json.get("$double").and_then(JsonValue::as_str), Some("0.1"));
        let invalid = JsonValue::Object(vec![(
            "$float".to_owned(),
            JsonValue::String("1.".to_owned()),
        )]);
        assert!(json_to_value(&invalid).is_err());
    }

    #[test]
    fn a_value_is_written_as_its_json_value_is_encoded() {
        let big = BigNat::from_u64(u64::MAX);
        let data = |field_names| Value::Data {
            type_name: "Point".to_owned(),
            ctor_name: "P".to_owned(),
            type_module: field_names,
            fields: vec![Value::Unit, Value::Bool(true), Value::Char('あ')],
            field_names: None,
        };
        let mut values = vec![
            Value::Nat(BigNat::from_u64(23)),
            Value::Nat(big.clone()),
            Value::Int(BigInt::from_nat(big)),
            Value::Symbol("ink".to_owned()),
            Value::Text("text".to_owned()),
            Value::ByteString(vec![0, 171]),
            Value::Function("f".to_owned()),
            Value::Tuple(vec![Value::String("a".repeat(300)), Value::List(vec![])]),
            data(None),
            data(Some("Main".to_owned())),
            Value::from(Floating::from(0.1f64)),
        ];
        values.extend([0, -1, i64::MIN, i64::MAX].map(|n| Value::Int(BigInt::from_i64(n))));
        values.push(Value::Data {
            type_name: "Named".to_owned(),
            ctor_name: "N".to_owned(),
            type_module: None,
            fields: values.clone(),
            field_names: Some(vec!["one".to_owned(), "two".to_owned()]),
        });
        // The depth at which the encoder of JSON values stops is the same.
        for depth in [250, 255, 256, 257] {
            values.push((0..depth).fold(Value::Unit, |inner, _| Value::List(vec![inner])));
        }
        for value in values {
            let mut to = CborWriter::default();
            let written = write_value(&value, &mut to).map(|()| to.into_bytes());
            assert_eq!(written.ok(), encode_cbor(&value_to_json(&value)).ok());
        }
    }

    #[test]
    fn mimoid_val_type_str_maps_float64() {
        assert_eq!(mimoid_val_type_str(MimoidValType::Float64), "float64");
        let abi = AbiManifest {
            exports: vec![mimoid::AbiFuncSig {
                name: "f64_id".to_owned(),
                params: vec![MimoidValType::Float64],
                ret: MimoidValType::Float64,
            }],
            ctors: Vec::new(),
            host_effects: Vec::new(),
            host_opaque_types: Vec::new(),
        };
        let json = abi_manifest_to_json(&abi);
        let exports = json.get("exports").and_then(JsonValue::as_array).unwrap();
        assert_eq!(
            exports[0].get("ret").and_then(JsonValue::as_str),
            Some("float64")
        );
    }

    #[test]
    fn adr0090_i1_mimoid_val_type_str_maps_bytes() {
        assert_eq!(mimoid_val_type_str(MimoidValType::Bytes), "bytes");
        let abi = AbiManifest {
            exports: vec![mimoid::AbiFuncSig {
                name: "echo_bytes".to_owned(),
                params: vec![MimoidValType::Bytes],
                ret: MimoidValType::Bytes,
            }],
            ctors: vec![mimoid::AbiCtorSig {
                name: "BoxBytes".to_owned(),
                tag: 0,
                arity: 1,
                field_types: vec![MimoidValType::Bytes],
            }],
            host_effects: vec![mimoid::FrontendHostEffect {
                eff: Some("BytesEff".to_owned()),
                op: "HostBytes".to_owned(),
                params: vec![MimoidValType::Bytes],
                ret: MimoidValType::Bytes,
                purity: mimoid::Purity::MutOrHostEffect,
                import_module: None,
                import_name: None,
                metered: false,
            }],
            host_opaque_types: Vec::new(),
        };
        let json = abi_manifest_to_json(&abi);
        let exports = json.get("exports").and_then(JsonValue::as_array).unwrap();
        assert_eq!(
            exports[0]
                .get("params")
                .and_then(JsonValue::as_array)
                .and_then(|arr| arr.first())
                .and_then(JsonValue::as_str),
            Some("bytes")
        );
        assert_eq!(
            exports[0].get("ret").and_then(JsonValue::as_str),
            Some("bytes")
        );
        let ctors = json.get("ctors").and_then(JsonValue::as_array).unwrap();
        assert_eq!(
            ctors[0]
                .get("field_types")
                .and_then(JsonValue::as_array)
                .and_then(|arr| arr.first())
                .and_then(JsonValue::as_str),
            Some("bytes")
        );
        let host_effects = json
            .get("host_effects")
            .and_then(JsonValue::as_array)
            .unwrap();
        assert_eq!(
            host_effects[0]
                .get("params")
                .and_then(JsonValue::as_array)
                .and_then(|arr| arr.first())
                .and_then(JsonValue::as_str),
            Some("bytes")
        );
        assert_eq!(
            host_effects[0].get("ret").and_then(JsonValue::as_str),
            Some("bytes")
        );
    }

    #[test]
    fn adr0098_i3_mimoid_val_type_str_maps_simd() {
        assert_eq!(mimoid_val_type_str(MimoidValType::Simd128), "simd128");
        assert_eq!(mimoid_val_type_str(MimoidValType::Simd256), "simd256");
        let abi = AbiManifest {
            exports: vec![
                mimoid::AbiFuncSig {
                    name: "echo_simd128".to_owned(),
                    params: vec![MimoidValType::Simd128],
                    ret: MimoidValType::Simd128,
                },
                mimoid::AbiFuncSig {
                    name: "echo_simd256".to_owned(),
                    params: vec![MimoidValType::Simd256],
                    ret: MimoidValType::Simd256,
                },
            ],
            ctors: vec![mimoid::AbiCtorSig {
                name: "SimdPair".to_owned(),
                tag: 0,
                arity: 2,
                field_types: vec![MimoidValType::Simd128, MimoidValType::Simd256],
            }],
            host_effects: vec![mimoid::FrontendHostEffect {
                eff: Some("SimdEff".to_owned()),
                op: "HostSimd".to_owned(),
                params: vec![MimoidValType::Simd128],
                ret: MimoidValType::Simd256,
                purity: mimoid::Purity::MutOrHostEffect,
                import_module: None,
                import_name: None,
                metered: false,
            }],
            host_opaque_types: Vec::new(),
        };
        let json = abi_manifest_to_json(&abi);
        let exports = json.get("exports").and_then(JsonValue::as_array).unwrap();
        assert_eq!(
            exports[0].get("ret").and_then(JsonValue::as_str),
            Some("simd128")
        );
        assert_eq!(
            exports[1].get("ret").and_then(JsonValue::as_str),
            Some("simd256")
        );
        let ctors = json.get("ctors").and_then(JsonValue::as_array).unwrap();
        let field_types = ctors[0]
            .get("field_types")
            .and_then(JsonValue::as_array)
            .unwrap();
        assert_eq!(field_types[0].as_str(), Some("simd128"));
        assert_eq!(field_types[1].as_str(), Some("simd256"));
        let host_effects = json
            .get("host_effects")
            .and_then(JsonValue::as_array)
            .unwrap();
        assert_eq!(
            host_effects[0]
                .get("params")
                .and_then(JsonValue::as_array)
                .and_then(|arr| arr.first())
                .and_then(JsonValue::as_str),
            Some("simd128")
        );
        assert_eq!(
            host_effects[0].get("ret").and_then(JsonValue::as_str),
            Some("simd256")
        );
    }

    #[test]
    fn parse_files_and_config_preserves_base_allowed_effects() {
        let mut allowed = BTreeSet::new();
        allowed.insert("GolemEnv".to_owned());
        let base = EvalConfig {
            allowed_effects: Some(allowed.clone()),
            ..EvalConfig::default()
        };
        let payload = JsonValue::Object(vec![
            (
                "files".into(),
                JsonValue::Object(vec![("src/main.emet".into(), JsonValue::String("".into()))]),
            ),
            (
                "config".into(),
                JsonValue::Object(vec![("closure_only".into(), JsonValue::Bool(true))]),
            ),
        ]);
        let (_files, cfg_opt) = parse_files_and_config(&payload, &base).expect("parse ok");
        let cfg = cfg_opt.expect("config present");
        assert!(cfg.closure_only);
        assert_eq!(cfg.allowed_effects, Some(allowed));
    }
}
