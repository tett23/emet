use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use emet::cbor::parse_cbor;
use emet::check::check_module;
use emet::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode};
use emet::embed::EmbedEngine;
use emet::explain::{DiagnosticRegistry, run_explain};
use emet::ffi::{EmetBytes, emet_buffer_free, emet_explain_cbor};
use emet::fmt::format_source;
use emet::json::JsonValue;
use emet::run_cli;
use emet::syntax::parse_module;

static NEXT_TMP_ID: AtomicU64 = AtomicU64::new(0);

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn unique_temp_dir(label: &str) -> PathBuf {
    let id = NEXT_TMP_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "emet_adr0050_{label}_{}_{}",
        std::process::id(),
        id
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn parse_diags(file: &str, src: &str) -> (Option<emet::syntax::Module>, Vec<Diagnostic>) {
    let mut bag = DiagnosticBag::new();
    let module = parse_module(file, src, &mut bag);
    (module, bag.resolve())
}

fn has_code(diags: &[Diagnostic], code: &'static str) -> bool {
    let target = DiagnosticCode::from_static(code);
    diags.iter().any(|d| d.code() == target)
}

fn count_code(diags: &[Diagnostic], code: &'static str) -> usize {
    let target = DiagnosticCode::from_static(code);
    diags.iter().filter(|d| d.code() == target).count()
}

fn run_cli_captured(args: &[&str]) -> (i32, String, String) {
    let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = run_cli(&owned, &mut stdout, &mut stderr);
    (
        code,
        String::from_utf8_lossy(&stdout).into_owned(),
        String::from_utf8_lossy(&stderr).into_owned(),
    )
}

unsafe fn bytes_to_cbor(buf: EmetBytes) -> JsonValue {
    assert!(!buf.ptr.is_null(), "expected non-null CBOR buffer");
    let slice = unsafe { std::slice::from_raw_parts(buf.ptr, buf.len) };
    let val = parse_cbor(slice).expect("parse CBOR response");
    unsafe { emet_buffer_free(buf) };
    val
}

#[test]
fn adr0050_i1_pragma_forms_emit_single_e01015_without_cascade() {
    // 1. Single-line Haskell pragma followed by valid declaration.
    let single_src = "{-# LANGUAGE GADTs #-}\nf :: Int -> Int\nf x = x\n";
    let (parsed, diags) = parse_diags("single.emet", single_src);
    assert!(parsed.is_none());
    assert_eq!(diags.len(), 1, "expected exactly 1 E01015, got: {diags:?}");
    assert_eq!(diags[0].code(), DiagnosticCode::from_static("E01015"));
    assert!(!has_code(&diags, "E01009"));
    assert_eq!(diags[0].span().line, 1);
    assert_eq!(diags[0].span().column, 1);
    assert_eq!(
        diags[0].span().range,
        ByteRange::new(0, "{-# LANGUAGE GADTs #-}".len())
    );

    // 2. Multi-line closed Haskell pragma.
    let multi_src = "{-# OPTIONS_GHC\n  -Wall\n#-}\nf :: Int -> Int\nf x = x\n";
    let (parsed, diags) = parse_diags("multi.emet", multi_src);
    assert!(parsed.is_none());
    assert_eq!(diags.len(), 1, "expected exactly 1 E01015, got: {diags:?}");
    assert_eq!(diags[0].code(), DiagnosticCode::from_static("E01015"));
    assert!(!has_code(&diags, "E01009"));
    assert_eq!(diags[0].span().line, 1);
    assert_eq!(diags[0].span().column, 1);
    assert_eq!(
        diags[0].span().range,
        ByteRange::new(0, "{-# OPTIONS_GHC\n  -Wall\n#-}".len())
    );

    // 3. Unclosed Haskell pragma stops at end of line without swallowing next decl.
    let unclosed_src = "{-# BAR\nf :: Int -> Int\nf x = x\n";
    let (parsed, diags) = parse_diags("unclosed.emet", unclosed_src);
    assert!(parsed.is_none());
    assert_eq!(diags.len(), 1, "expected exactly 1 E01015, got: {diags:?}");
    assert_eq!(diags[0].code(), DiagnosticCode::from_static("E01015"));
    assert!(!has_code(&diags, "E01009"));
    assert_eq!(diags[0].span().range, ByteRange::new(0, "{-# BAR".len()));

    // 4. Overlapping `{-#-}` is unclosed and emits single E01015 without cascade.
    let overlap_src = "{-#-}\nf :: Int -> Int\nf x = x\n";
    let (_, overlap_diags) = parse_diags("overlap.emet", overlap_src);
    assert_eq!(
        overlap_diags.len(),
        1,
        "expected exactly 1 E01015 for overlapping `{{-#-}}`, got: {overlap_diags:?}"
    );
    assert_eq!(
        overlap_diags[0].code(),
        DiagnosticCode::from_static("E01015")
    );

    // 5. `#pragma` directive forms (`#pragma once`, `#pragma`, `#pragma(...)`, `#pragma{...}`, EOF).
    let pragma_cases = [
        "#pragma once\nf :: Int -> Int\nf x = x\n",
        "#pragma\nf :: Int -> Int\nf x = x\n",
        "#pragma\tonce\nf :: Int -> Int\nf x = x\n",
        "#pragma(inline)\nf :: Int -> Int\nf x = x\n",
        "#pragma{inline}\nf :: Int -> Int\nf x = x\n",
        "f :: Int -> Int\nf x = x\n#pragma",
    ];
    for case in pragma_cases {
        let (parsed, diags) = parse_diags("pragma.emet", case);
        assert!(parsed.is_none());
        assert_eq!(
            diags.len(),
            1,
            "expected exactly 1 E01015 for `{case}`, got: {diags:?}"
        );
        assert_eq!(diags[0].code(), DiagnosticCode::from_static("E01015"));
        assert!(!has_code(&diags, "E01009"));
    }

    // 6. Multiple pragmas report once per pragma without cascade, and prev_was_ws_or_open is restored.
    let combined = "\
{-# LANGUAGE Foo #-}
{-# INLINE f #-}
#pragma once
symVal :: Symbol
symVal = {-# INLINE #-}:ok
";
    let (_, combined_diags) = parse_diags("combined.emet", combined);
    assert_eq!(
        combined_diags.len(),
        4,
        "expected 4 E01015 diagnostics without cascade, got: {combined_diags:?}"
    );
    assert_eq!(count_code(&combined_diags, "E01015"), 4);
    assert!(!has_code(&combined_diags, "E01009"));
}

#[test]
fn adr0050_i2_comments_strings_pragma_ident_annotations_and_bare_hash() {
    // 1. Comments, strings, symbols, normal identifier `pragma`, and `@pragma` annotations are valid.
    let valid_src = "\
-- {-# LANGUAGE GADTs #-}
-- #pragma once
@pragma
@pragma(\"a\", count = 1)
pub pragma :: Int -> Int
pragma x = x

msg1 :: String
msg1 = \"{-# LANGUAGE GADTs #-}\"

msg2 :: String
msg2 = \"#pragma once\"

sym1 :: Symbol
sym1 = :\"#pragma\"

sym2 :: Symbol
sym2 = :pragma

ch :: Char
ch = '#'

main :: Int
main = pragma 42
";
    let mut bag = DiagnosticBag::new();
    let module = parse_module("valid.emet", valid_src, &mut bag)
        .unwrap_or_else(|| panic!("expected valid module, got: {:?}", bag.resolve()));
    check_module("valid.emet", valid_src, &module, &mut bag);
    let diags = bag.resolve();
    assert!(
        !bag.has_errors(false),
        "expected zero errors for valid uses, got: {diags:?}"
    );
    assert!(!has_code(&diags, "E01015"));

    // 2. Bare `#` and `#pragma<ident_cont>` remain E01009 (never E01015).
    let non_pragma_hash_cases = [
        "bad :: Int\nbad = #\n",
        "bad :: Int\nbad = #foo\n",
        "bad :: Int\nbad = #pragma_foo\n",
        "bad :: Int\nbad = #pragmas\n",
        "bad :: Int\nbad = #pragma1\n",
        "bad :: Int\nbad = #pragma'\n",
    ];
    for src in non_pragma_hash_cases {
        let (_, diags) = parse_diags("hash.emet", src);
        assert!(
            !has_code(&diags, "E01015"),
            "did not expect E01015 for `{src}`, got: {diags:?}"
        );
        assert!(
            has_code(&diags, "E01009"),
            "expected E01009 for `{src}`, got: {diags:?}"
        );
    }
}

#[test]
fn adr0050_i3_following_decls_fmt_reject_and_explain_e01015() {
    // 1. Subsequent declarations after multiline, unclosed, and `#pragma` remain independently parsed.
    let recovered_src = "\
{-# OPTIONS_GHC
  -Wall
#-}
{-# OPEN
#pragma inline
pub ok :: Int -> Int
ok x = x + 1
";
    let engine = EmbedEngine::new();
    let (exports, export_diags) = engine.query_exports_source("recover.emet", recovered_src);
    let export_resolved = export_diags.resolve();
    assert_eq!(
        count_code(&export_resolved, "E01015"),
        3,
        "expected 3 E01015 diagnostics, got: {export_resolved:?}"
    );
    assert!(
        !has_code(&export_resolved, "E01009"),
        "unexpected cascade E01009: {export_resolved:?}"
    );
    assert!(
        exports.iter().any(|e| e.name == "ok"),
        "expected `ok` export after pragmas, got: {exports:?}"
    );

    // 2. Independent errors on lines following pragmas are collected alongside E01015.
    let mixed_err_src = "\
{-# INLINE bad #-}
#pragma once
bad :: Int -> Int
bad x = let y = x in y
";
    let (_, mixed_diags) = parse_diags("mixed.emet", mixed_err_src);
    assert_eq!(count_code(&mixed_diags, "E01015"), 2);
    assert!(
        has_code(&mixed_diags, "E01004"),
        "expected independent E01004 from following decl, got: {mixed_diags:?}"
    );

    // 3. `format_source` and `emet fmt` reject pragma-containing files without modifying them.
    let pragma_file_src = "{-# LANGUAGE GADTs #-}\npub f :: Int -> Int\nf x = x\n";
    let fmt_err = format_source("pragma.emet", pragma_file_src)
        .expect_err("format_source must reject compiler pragma");
    let fmt_diags = fmt_err.resolve();
    assert_eq!(count_code(&fmt_diags, "E01015"), 1);
    assert!(!has_code(&fmt_diags, "E01009"));

    let dir = unique_temp_dir("fmt_reject");
    let path = dir.join("Pragma.emet");
    fs::write(&path, pragma_file_src).expect("write temp file");
    let (code, out, err) = run_cli_captured(&["fmt", path.to_str().expect("utf8 path")]);
    assert_eq!(code, 1, "emet fmt must exit 1 on pragma file");
    assert!(out.is_empty());
    assert!(
        err.contains("E01015"),
        "emet fmt stderr must contain E01015, got: {err}"
    );
    assert_eq!(
        fs::read_to_string(&path).expect("read temp file"),
        pragma_file_src,
        "emet fmt must not modify rejected file"
    );
    let _ = fs::remove_dir_all(&dir);

    // 4. `emet explain E01015` and `DiagnosticRegistry` provide cause, pragma prohibition, and @ident guidance.
    let registry = DiagnosticRegistry::builtin();
    let entry = registry
        .get(DiagnosticCode::from_static("E01015"))
        .expect("E01015 must be registered in DiagnosticRegistry");
    assert_eq!(entry.title, "Disallowed compiler pragma directive");
    assert!(!entry.cause.trim().is_empty());
    assert!(entry.explanation.contains("pragma"));
    assert!(entry.explanation.contains("@ident"));

    let explain_out = run_explain(registry, &["E01015".to_owned()]);
    assert_eq!(explain_out.exit_code, 0);
    assert!(explain_out.stderr.is_empty());
    assert!(explain_out.stdout.contains("E01015"));
    assert!(
        explain_out
            .stdout
            .contains("Disallowed compiler pragma directive")
    );

    let (cli_code, cli_out, cli_err) = run_cli_captured(&["explain", "E01015"]);
    assert_eq!(cli_code, 0);
    assert!(cli_err.is_empty());
    assert!(cli_out.contains("E01015"));

    // 5. C ABI `emet_explain_cbor` handles `E01015` and lowercase `e01015`.
    unsafe {
        for raw in [b"E01015".as_slice(), b"e01015".as_slice()] {
            let mut resp = EmetBytes::empty();
            let rc = emet_explain_cbor(raw.as_ptr(), raw.len(), &mut resp);
            assert_eq!(rc, 0, "emet_explain_cbor must succeed for E01015");
            let json = bytes_to_cbor(resp);
            assert_eq!(json.get("ok"), Some(&JsonValue::Bool(true)));
            assert_eq!(json.get("code"), Some(&JsonValue::String("E01015".into())));
            assert_eq!(
                json.get("title"),
                Some(&JsonValue::String(
                    "Disallowed compiler pragma directive".into()
                ))
            );
            assert!(
                !json
                    .get("cause")
                    .and_then(JsonValue::as_str)
                    .unwrap_or_default()
                    .is_empty()
            );
            assert!(
                !json
                    .get("explanation")
                    .and_then(JsonValue::as_str)
                    .unwrap_or_default()
                    .is_empty()
            );
        }
    }
}

#[test]
fn adr0050_a3_docs_specs_readme_and_adr0050_synced() {
    let root = repo_root();
    let adr0050 = fs::read_to_string(root.join("docs/adr/0050-disallow-compiler-pragmas.md"))
        .expect("read ADR 0050");
    assert!(
        adr0050.contains("Status: accepted\n"),
        "ADR 0050 status must be `accepted`"
    );

    let specs = fs::read_to_string(root.join("docs/specifications.md")).expect("read specs");
    assert!(specs.contains("E01015"), "specs must mention E01015");
    assert!(
        specs.contains("0050-disallow-compiler-pragmas.md"),
        "specs must link ADR 0050"
    );
    assert!(
        specs.contains("{-#") && specs.contains("#pragma"),
        "specs must document disallowed pragma forms"
    );

    let readme = fs::read_to_string(root.join("README.md")).expect("read README.md");
    let readme_ja = fs::read_to_string(root.join("README.ja.md")).expect("read README.ja.md");
    assert!(
        readme.contains("E01015") && readme.contains("pragma"),
        "README.md must document pragma prohibition and E01015"
    );
    assert!(
        readme_ja.contains("E01015") && readme_ja.contains("プラグマ"),
        "README.ja.md must document pragma prohibition and E01015"
    );
}
