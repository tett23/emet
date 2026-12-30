//! Emet ADR 0180: the entry points share the modules that the parser callback of the host
//! gave, and a loaded program lists its exports without parsing or checking again.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::{Mutex, MutexGuard, PoisonError};

use emet::cbor::{encode_cbor, parse_cbor};
use emet::cst::GRAMMAR_SOURCE;
use emet::diagnostic::{Diagnostic, DiagnosticBag};
use emet::embed::EmbedEngine;
use emet::ffi::{
    EmetBytes, EmetEngine, EmetProgram, emet_buffer_free, emet_engine_free, emet_engine_new,
    emet_ide_query_cbor, emet_load_memory_project, emet_program_exports_cbor, emet_program_free,
};
use emet::json::JsonValue;
use emet::parser_backend::{HostParser, set_parser_callback};
use emet::peg_json::parse_grammar_cbor_bytes;
use emet::syntax::parse_module;

/// The callback belongs to the process, so the tests take turns.
static TURN: Mutex<()> = Mutex::new(());
/// The sources that the callback got since the last [`parses_of`] or [`parses`].
static PARSED: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

unsafe extern "C" fn parse(
    _user: *mut c_void,
    source: *const u8,
    source_len: usize,
    out_cbor: *mut *mut u8,
    out_len: *mut usize,
) -> i32 {
    let source = if source_len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(source, source_len) }
    };
    let source = std::str::from_utf8(source).expect("UTF-8 source");
    locked(&PARSED).push(source.to_owned());
    let Ok(cbor) = parse_grammar_cbor_bytes(GRAMMAR_SOURCE, source) else {
        return 2;
    };
    let cbor = cbor.into_boxed_slice();
    unsafe {
        *out_len = cbor.len();
        *out_cbor = Box::into_raw(cbor).cast();
    }
    0
}

unsafe extern "C" fn free(_user: *mut c_void, ptr: *mut u8, len: usize) {
    drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr, len)) });
}

fn register() {
    set_parser_callback(HostParser::new(parse, free, std::ptr::null_mut()));
}

/// How often the callback got `source` since the last call.
fn parses_of(source: &str) -> usize {
    std::mem::take(&mut *locked(&PARSED))
        .iter()
        .filter(|parsed| *parsed == source)
        .count()
}

fn project_at(entry: &str, source: &str) -> BTreeMap<String, String> {
    BTreeMap::from([
        (
            "emet.toml".to_owned(),
            format!("[package]\nname = \"p\"\nversion = \"0.1.0\"\nentry = \"{entry}\"\n"),
        ),
        (entry.to_owned(), source.to_owned()),
    ])
}

fn errors_at(entry: &str, source: &str) -> Vec<Diagnostic> {
    EmbedEngine::new()
        .load_memory_project(&project_at(entry, source))
        .expect_err("is rejected")
        .resolve()
}

const MAIN: &str = "src/main.emet";

#[test]
fn adr0180_i1_i2_i3_i4_modules_are_shared_within_a_registration() {
    let _turn = locked(&TURN);
    register();

    // The same project in other engines and another query.
    let good = "pub plus :: Nat -> Nat\nplus n = n + 1\n";
    let files = project_at(MAIN, good);
    let first = EmbedEngine::new()
        .load_memory_project(&files)
        .expect("loads");
    assert_eq!(parses_of(good), 1);
    let second = EmbedEngine::new()
        .load_memory_project(&files)
        .expect("loads");
    let (queried, bag) = EmbedEngine::new().query_exports(&files, MAIN);
    assert_eq!(parses_of(good), 0, "I1: the module is shared");
    assert!(!first.exports().is_empty());
    assert_eq!(first.exports(), second.exports());
    assert_eq!(first.exports(), queried);
    assert_eq!(
        first.diagnostics().resolve(),
        second.diagnostics().resolve()
    );
    assert_eq!(first.diagnostics().resolve(), bag.resolve());

    // A type error of a kept module.
    let wrong_type = "pub plus :: Nat -> String\nplus n = n + 1\n";
    let before = errors_at(MAIN, wrong_type);
    assert_eq!(parses_of(wrong_type), 1);
    assert_eq!(errors_at(MAIN, wrong_type), before, "I2");
    assert_eq!(parses_of(wrong_type), 0);

    // The same source under another name.
    let elsewhere = errors_at("src/other.emet", wrong_type);
    assert_eq!(parses_of(wrong_type), 0);
    let places = |errors: &[Diagnostic]| -> Vec<(String, usize, usize)> {
        errors
            .iter()
            .map(|e| {
                let span = e.span();
                (span.file.clone(), span.line, span.column)
            })
            .collect()
    };
    let renamed: Vec<_> = places(&before)
        .into_iter()
        .map(|(file, line, column)| {
            assert!(file.ends_with("main.emet"), "{file}");
            (file.replace("main.emet", "other.emet"), line, column)
        })
        .collect();
    assert_eq!(places(&elsewhere), renamed, "I2: each name is reported");

    // A source with a syntax error is parsed again.
    let broken = "plus :: Nat\nplus = = 1\n";
    let before = errors_at(MAIN, broken);
    assert!(parses_of(broken) > 0);
    assert_eq!(errors_at(MAIN, broken), before, "I2");
    assert!(parses_of(broken) > 0, "I3: the source is not kept");

    // The empty source is shared like the others.
    let empty = || {
        let mut bag = DiagnosticBag::new();
        let module = parse_module(MAIN, "", &mut bag);
        assert!(!bag.has_errors(true));
        module
    };
    let module = empty();
    assert_eq!(module.as_ref().map(|m| m.decls.len()), Some(0));
    assert_eq!(parses_of(""), 1);
    assert_eq!(empty(), module);
    assert_eq!(parses_of(""), 0);

    register();
    EmbedEngine::new()
        .load_memory_project(&files)
        .expect("loads");
    assert_eq!(parses_of(good), 1, "I4: a registration starts empty");
}

fn text(s: &str) -> JsonValue {
    JsonValue::String(s.to_owned())
}

fn files_json(source: &str) -> JsonValue {
    JsonValue::Object(
        project_at(MAIN, source)
            .into_iter()
            .map(|(name, content)| (name, JsonValue::String(content)))
            .collect(),
    )
}

/// The value of a response, whose buffer is released.
fn taken(buf: EmetBytes) -> JsonValue {
    assert!(!buf.ptr.is_null());
    let value = parse_cbor(unsafe { std::slice::from_raw_parts(buf.ptr, buf.len) });
    unsafe { emet_buffer_free(buf) };
    value.expect("a CBOR response")
}

fn load(engine: *mut EmetEngine, source: &str) -> *mut EmetProgram {
    let req = encode_cbor(&JsonValue::Object(vec![(
        "files".into(),
        files_json(source),
    )]))
    .expect("encodes");
    let mut program = std::ptr::null_mut();
    let mut out = EmetBytes::empty();
    let rc = unsafe {
        emet_load_memory_project(
            engine,
            req.as_ptr(),
            req.len(),
            &raw mut program,
            &raw mut out,
        )
    };
    unsafe { emet_buffer_free(out) };
    assert_eq!(rc, 0);
    program
}

fn query_exports(engine: *mut EmetEngine, source: &str) -> JsonValue {
    let req = encode_cbor(&JsonValue::Object(vec![
        ("kind".into(), text("exports")),
        ("file".into(), text(MAIN)),
        ("files".into(), files_json(source)),
    ]))
    .expect("encodes");
    let mut out = EmetBytes::empty();
    let rc = unsafe { emet_ide_query_cbor(engine, req.as_ptr(), req.len(), &raw mut out) };
    assert_eq!(rc, 0);
    taken(out)
}

fn exports_len(resp: &JsonValue) -> Option<usize> {
    resp.get("result")?
        .get("exports")?
        .as_array()
        .map(<[JsonValue]>::len)
}

#[test]
fn adr0180_i7_i8_i9_exports_of_a_program_match_the_query() {
    let _turn = locked(&TURN);
    register();
    let engine = emet_engine_new();
    let with_notice = "@inline\npub twice :: Nat -> Nat\ntwice n = n + n\n  where {\n    unused = 1\n  }\n\nhidden :: Nat\nhidden = 1\n";
    let without_exports = "hidden :: Nat\nhidden = 1\n";
    for (source, exports) in [(with_notice, 1), (without_exports, 0)] {
        let program = load(engine, source);
        locked(&PARSED).clear();
        let mut out = EmetBytes::empty();
        assert_eq!(
            unsafe { emet_program_exports_cbor(program, &raw mut out) },
            0
        );
        assert!(locked(&PARSED).is_empty(), "I8: nothing is parsed");
        let from_program = taken(out);
        assert_eq!(exports_len(&from_program), Some(exports));
        assert_eq!(from_program, query_exports(engine, source), "I7");
        unsafe { emet_program_free(program) };
    }

    let mut out = EmetBytes::empty();
    assert_eq!(
        unsafe { emet_program_exports_cbor(std::ptr::null(), &raw mut out) },
        2,
        "I9"
    );
    assert_eq!(taken(out).get("ok"), Some(&JsonValue::Bool(false)));
    assert_eq!(
        unsafe { emet_program_exports_cbor(std::ptr::null(), std::ptr::null_mut()) },
        2,
        "I9: without a place for the response"
    );
    unsafe { emet_engine_free(engine) };
}
