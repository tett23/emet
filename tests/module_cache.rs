//! The entry points of the library share the modules that the parser callback gave (PoC).

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::cst::GRAMMAR_SOURCE;
use emet::embed::EmbedEngine;
use emet::parser_backend::{HostParser, set_parser_callback};
use emet::peg_json::parse_grammar_cbor_bytes;

static MAIN_PARSES: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" fn parse(
    _user: *mut c_void,
    source: *const u8,
    source_len: usize,
    out_cbor: *mut *mut u8,
    out_len: *mut usize,
) -> i32 {
    let source = unsafe { std::slice::from_raw_parts(source, source_len) };
    let source = std::str::from_utf8(source).expect("UTF-8 source");
    if source.contains("marker_of_main") {
        MAIN_PARSES.fetch_add(1, Ordering::Relaxed);
    }
    let cbor = parse_grammar_cbor_bytes(GRAMMAR_SOURCE, source).expect("peg-hs is available");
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

fn project(main: &str) -> BTreeMap<String, String> {
    BTreeMap::from([
        (
            "emet.toml".to_owned(),
            "[package]\nname = \"p\"\nversion = \"0.1.0\"\nentry = \"src/main.emet\"\n".to_owned(),
        ),
        ("src/main.emet".to_owned(), main.to_owned()),
    ])
}

/// One test, because the callback belongs to the process.
#[test]
fn one_source_is_parsed_once_for_each_registration() {
    register();
    let parses = || MAIN_PARSES.swap(0, Ordering::Relaxed);
    let good = project("pub marker_of_main :: Nat -> Nat\nmarker_of_main n = n + 1\n");
    let engine = EmbedEngine::new();
    let first = engine.load_memory_project(&good).expect("loads");
    assert_eq!(parses(), 1);

    let second = EmbedEngine::new()
        .load_memory_project(&good)
        .expect("loads");
    let (queried, bag) = engine.query_exports(&good, "src/main.emet");
    assert!(!bag.has_errors(true));
    assert_eq!(
        parses(),
        0,
        "another engine and another query share the module"
    );
    assert_eq!(first.exports(), second.exports());
    assert_eq!(first.exports(), queried);

    let wrong_type = project("pub marker_of_main :: Nat -> String\nmarker_of_main n = n + 1\n");
    let errors = |files| {
        EmbedEngine::new()
            .load_memory_project(files)
            .expect_err("is rejected")
            .resolve()
    };
    let before = errors(&wrong_type);
    parses();
    assert_eq!(errors(&wrong_type), before, "type errors of a kept module");
    assert_eq!(parses(), 0);

    let broken = project("marker_of_main :: Nat\nmarker_of_main = = 1\n");
    let before = errors(&broken);
    assert!(parses() > 0);
    assert_eq!(errors(&broken), before);
    assert!(parses() > 0, "a source with a syntax error is not kept");

    register();
    engine.load_memory_project(&good).expect("loads");
    assert_eq!(parses(), 1, "a new registration starts without modules");
}
