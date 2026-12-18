use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use emet::diagnostic::{DiagnosticBag, DiagnosticCode};
use emet::eval::{EvalConfig, Value, eval_function};
use emet::explain::{DiagnosticRegistry, run_explain};
use emet::peg_json::{
    LibPegHs, PegHsConfig, PegPayloadFormat, parse_peg_hs_flag, run_peg_hs_parse_cbor,
};

static NEXT_TMP_ID: AtomicU64 = AtomicU64::new(0);
static ENV_LOCK: Mutex<()> = Mutex::new(());

fn unique_temp_dir(prefix: &str) -> PathBuf {
    let id = NEXT_TMP_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "emet_adr0026_{prefix}_{}_{}",
        std::process::id(),
        id
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

struct EnvGuard {
    saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
}

impl EnvGuard {
    fn capture(keys: &[&'static str]) -> Self {
        let saved = keys.iter().map(|&k| (k, std::env::var_os(k))).collect();
        Self { saved }
    }

    fn set(&self, key: &str, val: Option<&std::ffi::OsStr>) {
        // Guarded by ENV_LOCK across all env-mutating tests in this binary.
        unsafe {
            match val {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
        }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (k, v) in &self.saved {
            unsafe {
                match v {
                    Some(val) => std::env::set_var(k, val),
                    None => std::env::remove_var(k),
                }
            }
        }
    }
}

#[cfg(all(unix, not(target_env = "musl")))]
fn shared_lib_filename() -> &'static str {
    if cfg!(target_os = "macos") {
        "libpeghs.dylib"
    } else {
        "libpeghs.so"
    }
}

#[cfg(all(unix, not(target_env = "musl")))]
fn compile_shared_c(dir: &Path, name: &str, c_src: &str) -> PathBuf {
    let src_path = dir.join(format!("{name}.c"));
    let ext = if cfg!(target_os = "macos") {
        "dylib"
    } else {
        "so"
    };
    let out_path = dir.join(format!("{name}.{ext}"));
    fs::write(&src_path, c_src).expect("write mock C source");
    let status = std::process::Command::new("cc")
        .args(["-shared", "-fPIC", "-O2"])
        .arg(&src_path)
        .arg("-o")
        .arg(&out_path)
        .status()
        .expect("run cc");
    assert!(status.success(), "cc failed for {name}");
    out_path
}

#[cfg(all(unix, not(target_env = "musl")))]
fn write_executable_script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, body).expect("write script");
    let mut perms = fs::metadata(path).expect("metadata").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).expect("chmod");
}

#[cfg(all(unix, not(target_env = "musl")))]
fn mock_peghs_c_source(stats_path: &Path) -> String {
    // Minimal deterministic mock libpeghs implementing all 5 C ABI symbols,
    // all exit codes (0, 1, 2, -1, -2, plus edge cases via request/input markers),
    // and appending alloc/free event lines to `stats_path`.
    let stats_escaped = stats_path
        .display()
        .to_string()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    format!(
        r##"#include <stdint.h>
#include <stddef.h>
#include <stdlib.h>
#include <string.h>
#include <stdio.h>

typedef struct peghs_grammar {{
    int mode;
    uint32_t magic;
}} peghs_grammar;

static void record_stat(const char *tag) {{
    FILE *f = fopen("{stats_escaped}", "a");
    if (f) {{
        fputs(tag, f);
        fputc('\n', f);
        fclose(f);
    }}
}}

static uint8_t *alloc_copy(const void *data, size_t len) {{
    uint8_t *buf = (uint8_t *)malloc(len == 0 ? 1 : len);
    if (!buf) return NULL;
    if (len > 0) memcpy(buf, data, len);
    record_stat("bytes_alloc");
    return buf;
}}

static int contains_n(const uint8_t *hay, size_t hay_len, const char *needle) {{
    size_t nlen = strlen(needle);
    if (nlen == 0 || hay_len < nlen) return 0;
    for (size_t i = 0; i + nlen <= hay_len; i++) {{
        if (memcmp(hay + i, needle, nlen) == 0) return 1;
    }}
    return 0;
}}

/* Valid CBOR for {{ "cst": {{ "type": "rule", "kind": "Module", "label": null,
   "range": {{"start":{{"offset":0,"line":1,"column":1}},"end":{{"offset":4,"line":1,"column":5}}}},
   "children": [] }},
   "ast": {{ "type": "Module", "constructor": "Module", "fields": [[
     {{ "type": "Decl", "constructor": "TypeSigDecl", "fields": ["main", {{ "type": "Type", "constructor": "TyCon", "fields": ["Int"] }}] }},
     {{ "type": "Decl", "constructor": "FunEqDecl", "fields": ["main", [], {{ "type": "Expr", "constructor": "ExprBinOp", "fields": ["+", {{ "type": "Expr", "constructor": "ExprNat", "fields": ["40"] }}, {{ "type": "Expr", "constructor": "ExprNat", "fields": ["2"] }}] }}, []] }}
   ]] }},
   "errors": [] }} */
static const char VALID_JSON[] =
  "{{\"cst\":{{\"type\":\"rule\",\"kind\":\"Module\",\"label\":null,\"range\":{{\"start\":{{\"offset\":0,\"line\":1,\"column\":1}},\"end\":{{\"offset\":4,\"line\":1,\"column\":5}}}},\"children\":[]}},\"ast\":{{\"type\":\"Module\",\"constructor\":\"Module\",\"fields\":[[{{\"type\":\"Decl\",\"constructor\":\"TypeSigDecl\",\"fields\":[\"main\",{{\"type\":\"Type\",\"constructor\":\"TyCon\",\"fields\":[\"Int\"]}}]}},{{\"type\":\"Decl\",\"constructor\":\"FunEqDecl\",\"fields\":[\"main\",[],{{\"type\":\"Expr\",\"constructor\":\"ExprBinOp\",\"fields\":[\"+\",{{\"type\":\"Expr\",\"constructor\":\"ExprNat\",\"fields\":[\"40\"]}},{{\"type\":\"Expr\",\"constructor\":\"ExprNat\",\"fields\":[\"2\"]}}]}},[]]}}]]}},\"errors\":[]}}";

/* Minimal CBOR encoder helpers for tests */
static size_t cbor_head(uint8_t *dst, uint8_t major, uint64_t n) {{
    uint8_t m = (uint8_t)(major << 5);
    if (n < 24) {{ dst[0] = (uint8_t)(m | n); return 1; }}
    dst[0] = (uint8_t)(m | 24);
    dst[1] = (uint8_t)n;
    return 2;
}}

static size_t cbor_str(uint8_t *dst, const char *s) {{
    size_t len = strlen(s);
    size_t p = cbor_head(dst, 3, len);
    memcpy(dst + p, s, len);
    return p + len;
}}

static size_t cbor_pos(uint8_t *dst, int off, int line, int col) {{
    size_t p = 0;
    dst[p++] = 0xa3;
    p += cbor_str(dst + p, "offset"); p += cbor_head(dst + p, 0, (uint64_t)off);
    p += cbor_str(dst + p, "line"); p += cbor_head(dst + p, 0, (uint64_t)line);
    p += cbor_str(dst + p, "column"); p += cbor_head(dst + p, 0, (uint64_t)col);
    return p;
}}

static size_t build_valid_cbor(uint8_t *dst) {{
    size_t p = 0;
    dst[p++] = 0xa3; /* {{cst, ast, errors}} */
    p += cbor_str(dst + p, "cst");
      dst[p++] = 0xa5;
      p += cbor_str(dst + p, "type"); p += cbor_str(dst + p, "rule");
      p += cbor_str(dst + p, "kind"); p += cbor_str(dst + p, "Module");
      p += cbor_str(dst + p, "label"); dst[p++] = 0xf6;
      p += cbor_str(dst + p, "range");
        dst[p++] = 0xa2;
        p += cbor_str(dst + p, "start"); p += cbor_pos(dst + p, 0, 1, 1);
        p += cbor_str(dst + p, "end"); p += cbor_pos(dst + p, 4, 1, 5);
      p += cbor_str(dst + p, "children"); dst[p++] = 0x80;
    p += cbor_str(dst + p, "ast");
      dst[p++] = 0xa3;
      p += cbor_str(dst + p, "type"); p += cbor_str(dst + p, "Module");
      p += cbor_str(dst + p, "constructor"); p += cbor_str(dst + p, "Module");
      p += cbor_str(dst + p, "fields");
        dst[p++] = 0x81;
        dst[p++] = 0x82;
          /* TypeSigDecl */
          dst[p++] = 0xa3;
          p += cbor_str(dst + p, "type"); p += cbor_str(dst + p, "Decl");
          p += cbor_str(dst + p, "constructor"); p += cbor_str(dst + p, "TypeSigDecl");
          p += cbor_str(dst + p, "fields");
            dst[p++] = 0x82;
            p += cbor_str(dst + p, "main");
            dst[p++] = 0xa3;
            p += cbor_str(dst + p, "type"); p += cbor_str(dst + p, "Type");
            p += cbor_str(dst + p, "constructor"); p += cbor_str(dst + p, "TyCon");
            p += cbor_str(dst + p, "fields"); dst[p++] = 0x81; p += cbor_str(dst + p, "Int");
          /* FunEqDecl */
          dst[p++] = 0xa3;
          p += cbor_str(dst + p, "type"); p += cbor_str(dst + p, "Decl");
          p += cbor_str(dst + p, "constructor"); p += cbor_str(dst + p, "FunEqDecl");
          p += cbor_str(dst + p, "fields");
            dst[p++] = 0x84;
            p += cbor_str(dst + p, "main");
            dst[p++] = 0x80;
            dst[p++] = 0xa3;
            p += cbor_str(dst + p, "type"); p += cbor_str(dst + p, "Expr");
            p += cbor_str(dst + p, "constructor"); p += cbor_str(dst + p, "ExprBinOp");
            p += cbor_str(dst + p, "fields");
              dst[p++] = 0x83;
              p += cbor_str(dst + p, "+");
              dst[p++] = 0xa3;
              p += cbor_str(dst + p, "type"); p += cbor_str(dst + p, "Expr");
              p += cbor_str(dst + p, "constructor"); p += cbor_str(dst + p, "ExprNat");
              p += cbor_str(dst + p, "fields"); dst[p++] = 0x81; p += cbor_str(dst + p, "40");
              dst[p++] = 0xa3;
              p += cbor_str(dst + p, "type"); p += cbor_str(dst + p, "Expr");
              p += cbor_str(dst + p, "constructor"); p += cbor_str(dst + p, "ExprNat");
              p += cbor_str(dst + p, "fields"); dst[p++] = 0x81; p += cbor_str(dst + p, "2");
            dst[p++] = 0x80;
    p += cbor_str(dst + p, "errors"); dst[p++] = 0x80;
    return p;
}}

static size_t build_recover_cbor(uint8_t *dst) {{
    size_t p = 0;
    dst[p++] = 0xa3;
    p += cbor_str(dst + p, "cst");
      dst[p++] = 0xa5;
      p += cbor_str(dst + p, "type"); p += cbor_str(dst + p, "error");
      p += cbor_str(dst + p, "kind"); p += cbor_str(dst + p, "ERROR");
      p += cbor_str(dst + p, "label"); dst[p++] = 0xf6;
      p += cbor_str(dst + p, "range");
        dst[p++] = 0xa2;
        p += cbor_str(dst + p, "start"); p += cbor_pos(dst + p, 0, 1, 1);
        p += cbor_str(dst + p, "end"); p += cbor_pos(dst + p, 2, 1, 3);
      p += cbor_str(dst + p, "children"); dst[p++] = 0x80;
    p += cbor_str(dst + p, "ast"); dst[p++] = 0xf6;
    p += cbor_str(dst + p, "errors");
      dst[p++] = 0x81;
      dst[p++] = 0xa5;
      p += cbor_str(dst + p, "range");
        dst[p++] = 0xa2;
        p += cbor_str(dst + p, "start"); p += cbor_pos(dst + p, 0, 1, 1);
        p += cbor_str(dst + p, "end"); p += cbor_pos(dst + p, 2, 1, 3);
      p += cbor_str(dst + p, "label"); dst[p++] = 0xf6;
      p += cbor_str(dst + p, "message"); p += cbor_str(dst + p, "mock syntax error");
      p += cbor_str(dst + p, "expected"); dst[p++] = 0x80;
      p += cbor_str(dst + p, "rendered"); p += cbor_str(dst + p, "1:1: mock syntax error");
    return p;
}}

static size_t build_bad_utf8_cbor(uint8_t *dst) {{
    size_t p = 0;
    dst[p++] = 0xa4;
    p += cbor_str(dst + p, "error"); p += cbor_str(dst + p, "invalid UTF-8");
    p += cbor_str(dst + p, "offset"); p += cbor_head(dst + p, 0, 3);
    p += cbor_str(dst + p, "line"); p += cbor_head(dst + p, 0, 2);
    p += cbor_str(dst + p, "column"); p += cbor_head(dst + p, 0, 4);
    return p;
}}

int peghs_grammar_load(const uint8_t *request, size_t len, peghs_grammar **grammar,
                       uint8_t **diagnostics, size_t *diagnostics_len) {{
    if (!request || !grammar || !diagnostics || !diagnostics_len) return -1;
    *grammar = NULL;
    *diagnostics = NULL;
    *diagnostics_len = 0;

    if (contains_n(request, len, "LOAD_RC_1_EMPTY")) {{
        const char *j = "[]";
        *diagnostics = alloc_copy(j, strlen(j));
        *diagnostics_len = strlen(j);
        return 1;
    }}
    if (contains_n(request, len, "LOAD_RC_1_MULTI")) {{
        const char *j = "[{{\"severity\":\"error\",\"file\":\"A.hpeg\",\"line\":2,\"column\":5,\"message\":\"err one\"}},{{\"severity\":\"error\",\"line\":4,\"column\":2,\"message\":\"err two\"}}]";
        *diagnostics = alloc_copy(j, strlen(j));
        *diagnostics_len = strlen(j);
        return 1;
    }}
    if (contains_n(request, len, "LOAD_RC_1_GARBAGE")) {{
        const char *j = "not-json";
        *diagnostics = alloc_copy(j, strlen(j));
        *diagnostics_len = strlen(j);
        return 1;
    }}
    if (contains_n(request, len, "LOAD_RC_2")) {{
        const char *j = "{{\"error\":\"invalid request payload\"}}";
        *diagnostics = alloc_copy(j, strlen(j));
        *diagnostics_len = strlen(j);
        return 2;
    }}
    if (contains_n(request, len, "LOAD_RC_NEG1")) return -1;
    if (contains_n(request, len, "LOAD_RC_NEG2")) return -2;
    if (contains_n(request, len, "LOAD_RC_UNKNOWN")) return 77;
    if (contains_n(request, len, "LOAD_RC_0_NULL")) {{
        const char *j = "[]";
        *diagnostics = alloc_copy(j, strlen(j));
        *diagnostics_len = strlen(j);
        *grammar = NULL;
        return 0;
    }}

    if (contains_n(request, len, "REQUIRE_IMPORT_AND_ENTRY")) {{
        if (!contains_n(request, len, "\"entry\":\"StartRule\"") ||
            !contains_n(request, len, "\"sub/Tokens.hpeg\"")) {{
            const char *j = "[{{\"severity\":\"error\",\"line\":1,\"column\":1,\"message\":\"missing expected entry or import\"}}]";
            *diagnostics = alloc_copy(j, strlen(j));
            *diagnostics_len = strlen(j);
            return 1;
        }}
    }}

    peghs_grammar *g = (peghs_grammar *)malloc(sizeof(peghs_grammar));
    g->mode = 0;
    g->magic = 0x50454748u;
    record_stat("grammar_alloc");
    *grammar = g;

    if (contains_n(request, len, "LOAD_WARN")) {{
        const char *j = "[{{\"severity\":\"warning\",\"line\":3,\"column\":7,\"message\":\"predicate ignored\"}}]";
        *diagnostics = alloc_copy(j, strlen(j));
        *diagnostics_len = strlen(j);
    }} else {{
        const char *j = "[]";
        *diagnostics = alloc_copy(j, strlen(j));
        *diagnostics_len = strlen(j);
    }}
    return 0;
}}

void peghs_grammar_free(peghs_grammar *grammar) {{
    if (grammar) {{
        record_stat("grammar_free");
        grammar->magic = 0;
        free(grammar);
    }}
}}

int peghs_parse(const peghs_grammar *grammar, const uint8_t *input, size_t len,
                int format, uint8_t **out, size_t *out_len) {{
    if (!grammar || grammar->magic != 0x50454748u || !out || !out_len) return -1;
    *out = NULL;
    *out_len = 0;

    if (contains_n(input, len, "PARSE_NEG1")) return -1;
    if (contains_n(input, len, "PARSE_NEG2")) return -2;
    if (contains_n(input, len, "PARSE_UNKNOWN")) return 42;
    if (contains_n(input, len, "PARSE_EMPTY_BUF")) {{
        *out = alloc_copy("", 0);
        *out_len = 0;
        return 0;
    }}
    if (contains_n(input, len, "PARSE_NULL_OUT")) {{
        *out = NULL;
        *out_len = 16;
        return 0;
    }}
    if (contains_n(input, len, "PARSE_BAD_UTF8") || (len > 0 && input[0] == 0xff)) {{
        if (format == 0) {{
            const char *j = "{{\"error\":\"invalid UTF-8\",\"offset\":3,\"line\":2,\"column\":4}}";
            *out = alloc_copy(j, strlen(j));
            *out_len = strlen(j);
        }} else {{
            uint8_t buf[256];
            size_t n = build_bad_utf8_cbor(buf);
            *out = alloc_copy(buf, n);
            *out_len = n;
        }}
        return 2;
    }}
    if (contains_n(input, len, "PARSE_RECOVER")) {{
        if (format == 0) {{
            const char *j = "{{\"cst\":{{\"type\":\"error\",\"kind\":\"ERROR\",\"label\":null,\"range\":{{\"start\":{{\"offset\":0,\"line\":1,\"column\":1}},\"end\":{{\"offset\":2,\"line\":1,\"column\":3}}}},\"children\":[]}},\"ast\":null,\"errors\":[{{\"range\":{{\"start\":{{\"offset\":0,\"line\":1,\"column\":1}},\"end\":{{\"offset\":2,\"line\":1,\"column\":3}}}},\"label\":null,\"message\":\"mock syntax error\",\"expected\":[],\"rendered\":\"1:1: mock syntax error\"}}]}}";
            *out = alloc_copy(j, strlen(j));
            *out_len = strlen(j);
        }} else {{
            uint8_t buf[512];
            size_t n = build_recover_cbor(buf);
            *out = alloc_copy(buf, n);
            *out_len = n;
        }}
        return 1;
    }}

    if (format == 0) {{
        *out = alloc_copy(VALID_JSON, strlen(VALID_JSON));
        *out_len = strlen(VALID_JSON);
    }} else {{
        uint8_t buf[2048];
        size_t n = build_valid_cbor(buf);
        *out = alloc_copy(buf, n);
        *out_len = n;
    }}
    return 0;
}}

void peghs_free(uint8_t *bytes) {{
    if (bytes) {{
        record_stat("bytes_free");
        free(bytes);
    }}
}}

const char *peghs_version(void) {{
    return "mock-peghs 0.1.0-test";
}}
"##
    )
}

#[cfg(all(unix, not(target_env = "musl")))]
fn count_stats(stats_path: &Path) -> (usize, usize, usize, usize) {
    let text = fs::read_to_string(stats_path).unwrap_or_default();
    let mut g_alloc = 0;
    let mut g_free = 0;
    let mut b_alloc = 0;
    let mut b_free = 0;
    for line in text.lines() {
        match line.trim() {
            "grammar_alloc" => g_alloc += 1,
            "grammar_free" => g_free += 1,
            "bytes_alloc" => b_alloc += 1,
            "bytes_free" => b_free += 1,
            _ => {}
        }
    }
    (g_alloc, g_free, b_alloc, b_free)
}

#[test]
fn adr0026_i1_cargo_deps_only_mimoid_and_musl_static_build_independent_of_libpeghs() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let cargo_toml = fs::read_to_string(root.join("Cargo.toml")).expect("read Cargo.toml");
    let deps_section = cargo_toml
        .split("[dependencies]")
        .nth(1)
        .and_then(|rest| rest.split('[').next())
        .expect("[dependencies] section");
    let mut seen_mimoid = false;
    for line in deps_section.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let key = trimmed.split('=').next().unwrap_or("").trim();
        assert!(
            matches!(key, "mimoid" | "mimoid-hs"),
            "unexpected dependency `{trimmed}`"
        );
        assert!(
            trimmed.contains("default-features = false"),
            "{key} must set default-features = false"
        );
        if key == "mimoid" {
            seen_mimoid = true;
        }
    }
    assert!(seen_mimoid, "Cargo.toml must depend on mimoid");
    assert!(cargo_toml.contains("[features]"));
    assert!(cargo_toml.contains("default = [\"haskell-import\"]"));
    assert!(cargo_toml.contains("peghs = []"));

    let cargo_lock = fs::read_to_string(root.join("Cargo.lock")).expect("read Cargo.lock");
    for line in cargo_lock.lines() {
        if let Some(pkg) = line.strip_prefix("name = \"") {
            let name = pkg.trim_end_matches('"');
            assert!(
                matches!(
                    name,
                    "emet"
                        | "mimoid"
                        | "mimoid-hs"
                        | "mimoid-ir"
                        | "mimoid-lang-common"
                        | "mimoid-native"
                        | "mimoid-wasm"
                ),
                "Cargo.lock must contain only emet and mimoid workspace crates, found `{name}`"
            );
        }
    }

    let build_rs = fs::read_to_string(root.join("build.rs")).expect("read build.rs");
    assert!(build_rs.contains("CARGO_FEATURE_PEGHS"));
    assert!(build_rs.contains("PEGHS_LIB_DIR"));
    assert!(build_rs.contains("PEGHS_STATIC"));
    assert!(build_rs.contains("musl"));
    assert!(build_rs.contains("wasm32"));

    #[cfg(target_env = "musl")]
    {
        let err = LibPegHs::open(None).expect_err("musl must reject in-process libpeghs");
        assert_eq!(
            err.resolve()[0].code(),
            DiagnosticCode::from_static("E01014")
        );
    }
}

#[test]
fn adr0026_i2_libpeghs_exit_codes_non_utf8_and_c_memory_free_match_e01014() {
    #[cfg(all(unix, not(target_env = "musl")))]
    {
        let dir = unique_temp_dir("i2_mock");
        let stats_path = dir.join("stats.log");
        let lib_path = compile_shared_c(&dir, "libmockpeghs", &mock_peghs_c_source(&stats_path));

        let lib = LibPegHs::open(Some(&lib_path)).expect("open mock libpeghs");
        assert_eq!(lib.version(), "mock-peghs 0.1.0-test");

        // Load grammar exit code 0 with warnings.
        let loaded_warn = lib
            .load_grammar("LOAD_WARN", None, &BTreeMap::new())
            .expect("load grammar with warning");
        assert_eq!(loaded_warn.warnings().len(), 1);
        assert!(loaded_warn.warnings()[0].contains("predicate ignored"));
        drop(loaded_warn);

        // Load grammar exit code 1 (multi diagnostics, empty array fallback, garbage JSON fallback).
        for (marker, min_diags, expected_substr) in [
            ("LOAD_RC_1_MULTI", 2usize, "err two"),
            ("LOAD_RC_1_EMPTY", 1, ""),
            ("LOAD_RC_1_GARBAGE", 1, ""),
        ] {
            let err = lib
                .load_grammar(marker, None, &BTreeMap::new())
                .expect_err("rc=1 must error");
            let diags = err.resolve();
            assert!(diags.len() >= min_diags, "marker={marker}: {diags:?}");
            assert!(
                diags
                    .iter()
                    .all(|d| d.code() == DiagnosticCode::from_static("E01014")),
                "all load_grammar rc=1 diagnostics must be E01014"
            );
            if !expected_substr.is_empty() {
                assert!(diags.iter().any(|d| d.message().contains(expected_substr)));
            }
        }

        // Load grammar exit code 2, -1, -2, unknown, and 0 with null grammar handle.
        for (marker, substr) in [
            ("LOAD_RC_2", "invalid request payload"),
            ("LOAD_RC_NEG1", "-1"),
            ("LOAD_RC_NEG2", "-2"),
            ("LOAD_RC_UNKNOWN", "77"),
            ("LOAD_RC_0_NULL", "null"),
        ] {
            let err = lib
                .load_grammar(marker, None, &BTreeMap::new())
                .expect_err("error status must return Err");
            let diags = err.resolve();
            assert_eq!(diags[0].code(), DiagnosticCode::from_static("E01014"));
            assert!(
                diags[0].message().contains(substr),
                "marker={marker} msg={}",
                diags[0].message()
            );
        }

        // Parse exit codes 0, 1 (recovery), 2 (non-UTF8), -1, -2, empty, null, unknown.
        let grammar = lib
            .load_grammar("OK", None, &BTreeMap::new())
            .expect("load OK grammar");

        let cbor_ok = grammar
            .parse_cbor_bytes(b"main = 42")
            .expect("parse CBOR ok");
        let json_ok = grammar
            .parse_bytes(b"main = 42", PegPayloadFormat::Json)
            .expect("parse JSON ok");
        assert_eq!(cbor_ok, json_ok);

        let rec_cbor = grammar
            .parse_cbor_bytes(b"PARSE_RECOVER")
            .expect("parse CBOR recover rc=1");
        let rec_json = grammar
            .parse_bytes(b"PARSE_RECOVER", PegPayloadFormat::Json)
            .expect("parse JSON recover rc=1");
        assert_eq!(rec_cbor, rec_json);
        assert!(rec_cbor.ast.is_none());
        assert_eq!(rec_cbor.errors.len(), 1);

        for fmt in [PegPayloadFormat::Cbor, PegPayloadFormat::Json] {
            let err = grammar
                .parse_bytes(b"PARSE_BAD_UTF8", fmt)
                .expect_err("rc=2 non-UTF8 must return E01014");
            let diags = err.resolve();
            assert_eq!(diags[0].code(), DiagnosticCode::from_static("E01014"));
            assert_eq!(diags[0].span().line, 2);
            assert_eq!(diags[0].span().column, 4);
            assert_eq!(diags[0].span().range.start, 3);
            assert!(diags[0].message().contains("invalid UTF-8"));
        }

        for marker in [
            &b"PARSE_NEG1"[..],
            &b"PARSE_NEG2"[..],
            &b"PARSE_EMPTY_BUF"[..],
            &b"PARSE_NULL_OUT"[..],
            &b"PARSE_UNKNOWN"[..],
        ] {
            let err = grammar
                .parse_cbor_bytes(marker)
                .expect_err("abnormal parse status must return E01014");
            assert_eq!(
                err.resolve()[0].code(),
                DiagnosticCode::from_static("E01014")
            );
        }

        // Drop LibPegHs BEFORE LoadedPegGrammar to verify Arc<LibPegHs> prevents premature dlclose.
        drop(lib);
        let after_lib_drop = grammar
            .parse_cbor_bytes(b"after lib drop")
            .expect("Arc<LibPegHs> keeps library loaded while grammar is alive");
        assert_eq!(after_lib_drop, cbor_ok);
        drop(grammar);

        let (g_alloc, g_free, b_alloc, b_free) = count_stats(&stats_path);
        assert_eq!(g_alloc, 2);
        assert_eq!(g_free, 2, "every loaded grammar must be freed");
        assert!(b_alloc > 0);
        assert_eq!(
            b_alloc, b_free,
            "every C buffer must be freed via peghs_free"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}

#[test]
fn adr0026_i3_libpeghs_inprocess_cbor_import_bounds_and_explicit_errors_match() {
    #[cfg(all(unix, not(target_env = "musl")))]
    {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let env_guard = EnvGuard::capture(&["LIBPEGHS", "PEGHS_LIB_DIR", "PEG_HS"]);
        env_guard.set("LIBPEGHS", None);
        env_guard.set("PEGHS_LIB_DIR", None);
        env_guard.set("PEG_HS", None);

        let dir = unique_temp_dir("i3_imports");
        let stats_path = dir.join("stats.log");
        let lib_dir = dir.join("lib");
        fs::create_dir_all(lib_dir.join("shared")).expect("create shared dir");
        let lib_path = compile_shared_c(&dir, "libmockpeghs", &mock_peghs_c_source(&stats_path));
        let staged_lib = lib_dir.join("shared").join(shared_lib_filename());
        fs::copy(&lib_path, &staged_lib).expect("copy shared lib");

        // Prepare grammar with valid %import sub/Tokens.hpeg and %entry.
        let gram_dir = dir.join("grammars");
        fs::create_dir_all(gram_dir.join("sub")).expect("create sub dir");
        let grammar_path = gram_dir.join("Main.hpeg");
        let import_path = gram_dir.join("sub/Tokens.hpeg");
        let input_path = dir.join("input.emet");
        fs::write(
            &grammar_path,
            "%module Main\n%import sub/Tokens.hpeg\n-- REQUIRE_IMPORT_AND_ENTRY\nStartRule <- 'ok'\n",
        )
        .expect("write grammar");
        fs::write(&import_path, "%library Tokens\nTok <- 'a'\n").expect("write import");
        fs::write(&input_path, "main = 40 + 2\n").expect("write input");

        // Explicit --libpeghs path works with entry & %import.
        let cfg_ok = PegHsConfig {
            libpeghs_path: Some(staged_lib.clone()),
            entry: Some("StartRule".to_owned()),
            ..PegHsConfig::default()
        };
        let out = run_peg_hs_parse_cbor(&grammar_path, &input_path, &cfg_ok)
            .expect("in-process libpeghs with import and entry");
        assert!(out.errors.is_empty());

        // Missing symbol library must fail with E01014.
        let incomplete_lib = compile_shared_c(
            &dir,
            "libincomplete",
            "const char *peghs_version(void) { return \"x\"; }\n",
        );
        let err_missing_sym = LibPegHs::open(Some(&incomplete_lib))
            .expect_err("missing symbols must fail with E01014");
        assert_eq!(
            err_missing_sym.resolve()[0].code(),
            DiagnosticCode::from_static("E01014")
        );

        // Fallback mock CLI script that would succeed if fallback mistakenly happened.
        let mock_cli = dir.join("mock-peg-hs.sh");
        write_executable_script(
            &mock_cli,
            "#!/bin/sh\necho unexpected fallback >&2\nexit 9\n",
        );

        // Explicit --libpeghs failure must NOT fall back to peg-hs CLI.
        let cfg_bad_explicit = PegHsConfig {
            libpeghs_path: Some(dir.join("does-not-exist.dylib")),
            peg_hs_path: Some(mock_cli.clone()),
            ..PegHsConfig::default()
        };
        let err_explicit = run_peg_hs_parse_cbor(&grammar_path, &input_path, &cfg_bad_explicit)
            .expect_err("explicit missing --libpeghs must not fall back");
        assert_eq!(
            err_explicit.resolve()[0].code(),
            DiagnosticCode::from_static("E01014")
        );

        // Explicit LIBPEGHS/PEGHS_LIB_DIR env resolution applies to default builds (without `peghs` feature).
        #[cfg(not(feature = "peghs"))]
        {
            env_guard.set("PEG_HS", Some(mock_cli.as_os_str()));
            env_guard.set("LIBPEGHS", Some(dir.join("missing-env-lib").as_os_str()));
            let err_env_file =
                run_peg_hs_parse_cbor(&grammar_path, &input_path, &PegHsConfig::default())
                    .expect_err("missing explicit LIBPEGHS must fail without fallback");
            assert_eq!(
                err_env_file.resolve()[0].code(),
                DiagnosticCode::from_static("E01014")
            );

            // Explicit PEGHS_LIB_DIR missing must fail with E01014 without falling back to PEG_HS.
            env_guard.set("LIBPEGHS", None);
            let empty_dir = dir.join("empty-peghs-dir");
            fs::create_dir_all(&empty_dir).expect("mkdir");
            env_guard.set("PEGHS_LIB_DIR", Some(empty_dir.as_os_str()));
            let err_env_dir =
                run_peg_hs_parse_cbor(&grammar_path, &input_path, &PegHsConfig::default())
                    .expect_err("missing explicit PEGHS_LIB_DIR must fail without fallback");
            assert_eq!(
                err_env_dir.resolve()[0].code(),
                DiagnosticCode::from_static("E01014")
            );

            // Valid PEGHS_LIB_DIR with shared/ subdir resolves libpeghs automatically.
            env_guard.set("PEGHS_LIB_DIR", Some(lib_dir.as_os_str()));
            let out_via_dir =
                run_peg_hs_parse_cbor(&grammar_path, &input_path, &cfg_ok_no_explicit())
                    .expect("PEGHS_LIB_DIR/shared/libpeghs should resolve");
            assert_eq!(out_via_dir, out);
        }

        // With `--features peghs`, LibPegHs::open(None) uses the linked backend while
        // LibPegHs::open(Some(...)) still dlopens the explicit shared library.
        #[cfg(feature = "peghs")]
        {
            let linked = LibPegHs::open(None).expect("linked peghs backend");
            assert!(linked.version().starts_with("peghs "));
            let explicit_mock =
                LibPegHs::open(Some(&staged_lib)).expect("explicit dlopen under peghs feature");
            assert_eq!(explicit_mock.version(), "mock-peghs 0.1.0-test");
        }

        // Invalid %import paths must all be rejected with E01014.
        let bad_imports = [
            "/abs/Tokens.hpeg",
            "../outside.hpeg",
            "sub/../Tokens.hpeg",
            "./Tokens.hpeg",
            "sub/Tokens.txt",
            "sub/bad space.hpeg",
            "sub\\Tokens.hpeg",
        ];
        for bad in bad_imports {
            let bad_gram = gram_dir.join("Bad.hpeg");
            fs::write(&bad_gram, format!("%module Bad\n%import {bad}\nS <- 'a'\n"))
                .expect("write bad grammar");
            let err = run_peg_hs_parse_cbor(&bad_gram, &input_path, &cfg_ok)
                .expect_err(&format!("bad %import `{bad}` must fail"));
            assert_eq!(
                err.resolve()[0].code(),
                DiagnosticCode::from_static("E01014")
            );
        }

        // Symlink %import must be rejected with E01014.
        let outside_file = dir.join("secret.hpeg");
        fs::write(&outside_file, "%library Secret\nS <- 'x'\n").expect("write outside");
        let symlink_import = gram_dir.join("sym.hpeg");
        std::os::unix::fs::symlink(&outside_file, &symlink_import).expect("create symlink");
        let sym_gram = gram_dir.join("Sym.hpeg");
        fs::write(&sym_gram, "%module Sym\n%import sym.hpeg\nS <- 'x'\n").expect("write sym gram");
        let err_sym = run_peg_hs_parse_cbor(&sym_gram, &input_path, &cfg_ok)
            .expect_err("symlink %import must fail");
        assert_eq!(
            err_sym.resolve()[0].code(),
            DiagnosticCode::from_static("E01014")
        );

        let _ = fs::remove_dir_all(&dir);
    }
}

#[cfg(all(unix, not(target_env = "musl"), not(feature = "peghs")))]
fn cfg_ok_no_explicit() -> PegHsConfig {
    PegHsConfig {
        entry: Some("StartRule".to_owned()),
        ..PegHsConfig::default()
    }
}

#[test]
fn adr0026_a1_libpeghs_flag_parsing_and_multithreaded_parse_complete_safely() {
    let args = vec![
        "--libpeghs".to_owned(),
        "/tmp/libpeghs.dylib".to_owned(),
        "--peg-hs=/usr/bin/peg-hs".to_owned(),
        "Main.emet".to_owned(),
    ];
    let (cfg, rest) = parse_peg_hs_flag(&args).expect("parse --libpeghs and --peg-hs");
    assert_eq!(
        cfg.libpeghs_path.as_deref(),
        Some(Path::new("/tmp/libpeghs.dylib"))
    );
    assert_eq!(
        cfg.peg_hs_path.as_deref(),
        Some(Path::new("/usr/bin/peg-hs"))
    );
    assert_eq!(rest, vec!["Main.emet".to_owned()]);

    let (cfg_eq, rest_eq) = parse_peg_hs_flag(&["--libpeghs=/opt/lib/libpeghs.so".to_owned()])
        .expect("parse --libpeghs=");
    assert_eq!(
        cfg_eq.libpeghs_path.as_deref(),
        Some(Path::new("/opt/lib/libpeghs.so"))
    );
    assert!(rest_eq.is_empty());

    for bad in [
        vec!["--libpeghs".to_owned()],
        vec!["--libpeghs".to_owned(), "   ".to_owned()],
        vec!["--libpeghs=".to_owned()],
    ] {
        let err = parse_peg_hs_flag(&bad).expect_err("empty --libpeghs must fail");
        assert_eq!(
            err.resolve()[0].code(),
            DiagnosticCode::from_static("E01014")
        );
    }

    #[cfg(all(unix, not(target_env = "musl")))]
    {
        let dir = unique_temp_dir("a1_threads");
        let stats_path = dir.join("stats.log");
        let lib_path = compile_shared_c(&dir, "libmockpeghs", &mock_peghs_c_source(&stats_path));
        let lib = LibPegHs::open(Some(&lib_path)).expect("open mock lib");
        let grammar = lib
            .load_grammar("OK", None, &BTreeMap::new())
            .expect("load grammar");

        // Concurrent peghs_parse on a shared LoadedPegGrammar (Send + Sync).
        let outputs: Vec<_> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..8)
                .map(|_| {
                    let g = &grammar;
                    s.spawn(move || {
                        let mut outs = Vec::with_capacity(20);
                        for _ in 0..20 {
                            outs.push(
                                g.parse_cbor_bytes(b"main = 40 + 2")
                                    .expect("concurrent parse"),
                            );
                        }
                        outs
                    })
                })
                .collect();
            handles
                .into_iter()
                .flat_map(|h| h.join().expect("join"))
                .collect()
        });
        assert_eq!(outputs.len(), 160);
        for item in &outputs[1..] {
            assert_eq!(item, &outputs[0]);
        }

        // End-to-end parse_str_to_module + eval.
        let mut bag = DiagnosticBag::new();
        let module = grammar
            .parse_str_to_module("Main.emet", "main = 40 + 2", &mut bag)
            .expect("parse_str_to_module");
        assert!(!bag.has_errors(false));
        let eval = eval_function(&module, "main", vec![], &EvalConfig::default()).expect("eval");
        assert_eq!(eval.value, Value::Int(emet::numeric::BigInt::from_i64(42)));

        let mut err_bag = DiagnosticBag::new();
        assert!(
            grammar
                .parse_str_to_module("Main.emet", "PARSE_RECOVER", &mut err_bag)
                .is_none()
        );
        assert!(err_bag.has_errors(false));

        drop(grammar);
        drop(lib);
        let (g_alloc, g_free, b_alloc, b_free) = count_stats(&stats_path);
        assert_eq!(g_alloc, g_free);
        assert_eq!(b_alloc, b_free);
        let _ = fs::remove_dir_all(&dir);
    }
}

#[test]
fn adr0026_a2_real_libpeghs_rc10_ast_to_module_and_recovery_cst_consistent() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let has_real = cfg!(feature = "peghs")
        || std::env::var_os("LIBPEGHS").is_some_and(|v| !v.is_empty())
        || std::env::var_os("PEGHS_LIB_DIR").is_some_and(|v| !v.is_empty());

    if !has_real {
        return;
    }

    let lib = LibPegHs::open(None).expect("open real libpeghs rc10");
    assert!(
        lib.version().starts_with("peghs "),
        "unexpected version: {}",
        lib.version()
    );

    let mut imports = BTreeMap::new();
    imports.insert(
        "lex/Num.hpeg".to_owned(),
        "%library\nNum <- [0-9]+\n".to_owned(),
    );
    let grammar_src =
        "%module Expr\n%entry Expr\n%import lex/Num.hpeg\nExpr <- Num (('+' / '-') Num)*\n";
    let loaded = lib
        .load_grammar(grammar_src, Some("Expr"), &imports)
        .expect("load real .hpeg grammar with %import");

    // 1. Valid input: CBOR vs JSON equivalence.
    let cbor_out = loaded
        .parse_cbor_bytes(b"10+20-3")
        .expect("real libpeghs CBOR parse");
    let json_out = loaded
        .parse_bytes(b"10+20-3", PegPayloadFormat::Json)
        .expect("real libpeghs JSON parse");
    assert_eq!(cbor_out, json_out);
    assert!(cbor_out.errors.is_empty());
    assert_eq!(cbor_out.cst.kind, "Expr");

    // 2. Recovering syntax error CST.
    let rec_cbor = loaded
        .parse_cbor_bytes(b"10+")
        .expect("real libpeghs recovering parse CBOR");
    let rec_json = loaded
        .parse_bytes(b"10+", PegPayloadFormat::Json)
        .expect("real libpeghs recovering parse JSON");
    assert_eq!(rec_cbor, rec_json);
    assert!(!rec_cbor.errors.is_empty());

    // 3. Non-UTF8 input -> rc=2 -> E01014 with position.
    let non_utf8_err = loaded
        .parse_cbor_bytes(&[0xff, 0xfe])
        .expect_err("real libpeghs non-UTF8 must fail with E01014");
    let diags = non_utf8_err.resolve();
    assert_eq!(diags[0].code(), DiagnosticCode::from_static("E01014"));
    assert_eq!(diags[0].span().line, 1);
    assert_eq!(diags[0].span().column, 1);

    // 4. Grammar syntax error -> rc=1 -> E01014.
    let gram_err = lib
        .load_grammar("%module Broken\nS <-\n", None, &BTreeMap::new())
        .expect_err("broken grammar must fail with E01014");
    assert_eq!(
        gram_err.resolve()[0].code(),
        DiagnosticCode::from_static("E01014")
    );

    // 5. Via run_peg_hs_parse_cbor from files with %import.
    let dir = unique_temp_dir("a2_real_files");
    fs::create_dir_all(dir.join("lex")).expect("mkdir lex");
    let g_path = dir.join("Expr.hpeg");
    let i_path = dir.join("expr.txt");
    fs::write(&g_path, grammar_src).expect("write grammar");
    fs::write(dir.join("lex/Num.hpeg"), "%library\nNum <- [0-9]+\n").expect("write import");
    fs::write(&i_path, "1+2").expect("write input");
    let file_out = run_peg_hs_parse_cbor(&g_path, &i_path, &PegHsConfig::default())
        .expect("run_peg_hs_parse_cbor with real libpeghs");
    assert!(file_out.errors.is_empty());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0026_a3_specs_readme_and_e01014_explain_consistent() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let adr0026 =
        fs::read_to_string(root.join("docs/adr/0026-peg-hs-rc10-libpeghs-integration.md"))
            .expect("read ADR 0026");
    assert!(adr0026.contains("Status: accepted\n"));

    let adr0018 =
        fs::read_to_string(root.join("docs/adr/0018-peg-hs-rc8-cbor-cst-ast-decoding.md"))
            .expect("read ADR 0018");
    assert!(adr0018.contains("Status: superseded "));
    assert!(adr0018.contains("0026-peg-hs-rc10-libpeghs-integration.md"));

    let specs =
        fs::read_to_string(root.join("docs/specifications.md")).expect("read specifications.md");
    assert!(specs.contains("0026-peg-hs-rc10-libpeghs-integration.md"));
    assert!(!specs.contains("0026-peg-hs-rc10-libpeghs-integration.md)（`accepted-pending`）"));
    assert!(specs.contains("libpeghs"));
    assert!(specs.contains("LibPegHs"));
    assert!(specs.contains("LoadedPegGrammar"));
    assert!(specs.contains("--libpeghs"));

    let roadmap = fs::read_to_string(root.join("docs/roadmap.md")).expect("read roadmap.md");
    assert!(!roadmap.contains("ADR 0026"));

    let readme = fs::read_to_string(root.join("README.md")).expect("read README.md");
    let readme_ja = fs::read_to_string(root.join("README.ja.md")).expect("read README.ja.md");
    assert!(readme.contains("libpeghs"));
    assert!(readme_ja.contains("libpeghs"));

    let registry = DiagnosticRegistry::builtin();
    let e14 = registry
        .get(DiagnosticCode::from_static("E01014"))
        .expect("E01014 registered");
    assert!(e14.cause.contains("libpeghs") || e14.explanation.contains("libpeghs"));
    let outcome = run_explain(registry, &["E01014".to_owned()]);
    assert_eq!(outcome.exit_code, 0);
    assert!(outcome.stdout.contains("libpeghs"));
    assert!(outcome.stdout.contains("--libpeghs"));
    assert!(outcome.stdout.contains("LIBPEGHS"));
}
