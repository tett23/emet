//! ADR 0064: effect row elements with literal arguments.

use std::collections::BTreeMap;

use emet::cbor::{encode_cbor, parse_cbor};
use emet::check::check_module;
use emet::diagnostic::{Diagnostic, DiagnosticBag, DiagnosticCode};
use emet::embed::{EmbedEngine, semantic_tokens};
use emet::explain::DiagnosticRegistry;
use emet::ffi::{EmetBytes, EmetEngine, emet_buffer_free, emet_engine_free, emet_engine_new};
use emet::fmt::format_source;
use emet::json::JsonValue;
use emet::numeric::BigInt;
use emet::syntax::{Decl, EffectRowExpr, TypeExpr, TypeLit, parse_module};

fn has_code(diags: &[Diagnostic], code: &'static str) -> bool {
    let target = DiagnosticCode::from_static(code);
    diags.iter().any(|d| d.code() == target)
}

fn assert_all_codes_registered(diags: &[Diagnostic]) {
    let registry = DiagnosticRegistry::builtin();
    for d in diags {
        assert!(
            registry.get(d.code()).is_some(),
            "diagnostic code {} must be registered",
            d.code()
        );
    }
}

fn parse_only(src: &str) -> (Option<emet::syntax::Module>, Vec<Diagnostic>) {
    let mut bag = DiagnosticBag::new();
    let module = parse_module("t.emet", src, &mut bag);
    let diags = bag.resolve();
    assert_all_codes_registered(&diags);
    (module, diags)
}

fn check_source(src: &str) -> Vec<Diagnostic> {
    let mut bag = DiagnosticBag::new();
    if let Some(module) = parse_module("t.emet", src, &mut bag) {
        check_module("t.emet", src, &module, &mut bag);
    }
    let diags = bag.resolve();
    assert_all_codes_registered(&diags);
    diags
}

fn errors(diags: &[Diagnostic]) -> Vec<&Diagnostic> {
    diags
        .iter()
        .filter(|d| d.severity() == emet::diagnostic::Severity::Error)
        .collect()
}

fn assert_ok(label: &str, src: &str) {
    let diags = check_source(src);
    assert!(
        errors(&diags).is_empty(),
        "{label}: expected no errors, got {diags:?}"
    );
}

fn assert_code(label: &str, src: &str, code: &'static str) {
    let diags = check_source(src);
    assert!(
        has_code(&diags, code),
        "{label}: expected {code}, got {diags:?}"
    );
}

fn first_sig_row(src: &str) -> EffectRowExpr {
    let (module, diags) = parse_only(src);
    assert!(errors(&diags).is_empty(), "unexpected errors: {diags:?}");
    let module = module.expect("module");
    let Decl::TypeSig { ty, .. } = &module.decls[0].node else {
        panic!("expected type signature");
    };
    fn find(ty: &TypeExpr) -> Option<EffectRowExpr> {
        match ty {
            TypeExpr::EffectAnnotated { effect, .. } => Some(effect.clone()),
            TypeExpr::Fun { effect, ret, .. } | TypeExpr::DepFun { effect, ret, .. } => {
                effect.clone().or_else(|| find(&ret.node))
            }
            _ => None,
        }
    }
    find(&ty.node).expect("effect row")
}

fn elem(name: &str, arg: TypeExpr) -> TypeExpr {
    TypeExpr::App(
        Box::new(dummy(TypeExpr::Con(name.to_owned()))),
        Box::new(dummy(arg)),
    )
}

fn dummy(t: TypeExpr) -> emet::syntax::Spanned<TypeExpr> {
    emet::syntax::Spanned::new(t, emet::diagnostic::ByteRange::new(0, 0))
}

fn strip(t: &TypeExpr) -> TypeExpr {
    match t {
        TypeExpr::App(f, a) => TypeExpr::App(
            Box::new(dummy(strip(&f.node))),
            Box::new(dummy(strip(&a.node))),
        ),
        TypeExpr::Tuple(xs) => TypeExpr::Tuple(xs.iter().map(|x| dummy(strip(&x.node))).collect()),
        other => other.clone(),
    }
}

fn row_elems(row: &EffectRowExpr) -> Vec<TypeExpr> {
    row.effects.iter().map(|e| strip(&e.node)).collect()
}

fn s(v: &str) -> TypeExpr {
    TypeExpr::Lit(TypeLit::Str(v.to_owned()))
}

#[test]
fn adr0064_i1_parse_literal_argument_rows() {
    let row = first_sig_row("f :: <File \"\"> String\n");
    assert_eq!(row_elems(&row), vec![elem("File", s(""))]);
    assert!(row.tail.is_none());

    let row = first_sig_row("f :: Unit -> <File \"a\", File \"b\" | e> String\n");
    assert_eq!(
        row_elems(&row),
        vec![elem("File", s("a")), elem("File", s("b"))]
    );
    assert_eq!(row.tail.as_ref().map(|t| t.node.as_str()), Some("e"));

    let row = first_sig_row("f :: <Tag 'a', Tag :a, Tag \"a\"> String\n");
    assert_eq!(
        row_elems(&row),
        vec![
            elem("Tag", TypeExpr::Lit(TypeLit::Char('a'))),
            elem("Tag", TypeExpr::Lit(TypeLit::Symbol("a".to_owned()))),
            elem("Tag", s("a")),
        ]
    );

    let row = first_sig_row("f :: <Http (\"GET\", \"example.com\", 443)> String\n");
    assert_eq!(
        row_elems(&row),
        vec![elem(
            "Http",
            TypeExpr::Tuple(vec![
                dummy(s("GET")),
                dummy(s("example.com")),
                dummy(TypeExpr::IntLit(BigInt::from_i64(443))),
            ])
        )]
    );

    let row = first_sig_row("f :: <Port 1.5, Port -2> String\n");
    let elems = row_elems(&row);
    assert_eq!(elems.len(), 2);
    assert!(matches!(
        &elems[0],
        TypeExpr::App(_, a) if matches!(&a.node, TypeExpr::Lit(TypeLit::Rat(_)))
    ));
    assert_eq!(
        elems[1],
        elem("Port", TypeExpr::IntLit(BigInt::from_i64(-2)))
    );

    let row = first_sig_row("f :: (path :: String) -> <File path> String\n");
    assert_eq!(
        row_elems(&row),
        vec![elem("File", TypeExpr::Var("path".to_owned()))]
    );

    // The formatter accepts the new elements and is idempotent.
    let src = "f :: Unit -> <Tag 'a', Http (\"GET\", \"a\", 443), Port 1.5 | e> String\n";
    let once = format_source("t.emet", src).expect("format");
    let twice = format_source("t.emet", &once).expect("format again");
    assert_eq!(once, twice);
    assert!(once.contains("Http (\"GET\", \"a\", 443)"), "{once}");
    assert!(once.contains("Tag 'a'"), "{once}");
    assert!(once.contains("Port 1.5"), "{once}");

    // LSP semantic tokens: literal arguments are strings/numbers, and the dependent
    // argument is the parameter, not a type parameter.
    let src = "pub effect Port {\n  open :: Unit -> Unit\n}\n\npub f :: (path :: String) -> <File path, File \"a\", Port 443> String\nf path = File.read path\n";
    let mut files = BTreeMap::new();
    files.insert(
        "emet.toml".to_owned(),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n".to_owned(),
    );
    files.insert("src/main.emet".to_owned(), src.to_owned());
    let data = semantic_tokens(&files, "src/main.emet");
    let (mut line, mut col) = (0u32, 0u32);
    let toks: Vec<(u32, u32, u32, u32)> = data
        .chunks(5)
        .map(|c| {
            if c[0] > 0 {
                line += c[0];
                col = c[1];
            } else {
                col += c[1];
            }
            (line, col, c[2], c[3])
        })
        .collect();
    let sig_line = 4u32;
    let at = |needle: &str| {
        let line_src = src.lines().nth(sig_line as usize).expect("sig line");
        let start = line_src.find(needle).expect("needle") as u32;
        toks.iter()
            .find(|t| t.0 == sig_line && t.1 == start)
            .map(|t| t.3)
    };
    assert_eq!(at("\"a\""), Some(10), "string literal token: {toks:?}");
    assert_eq!(at("443"), Some(11), "number literal token: {toks:?}");
    assert_eq!(at("path,"), Some(3), "dependent argument token: {toks:?}");
}

#[test]
fn adr0064_i2_i3_row_subsumption() {
    assert_ok(
        "same literal",
        "f :: String -> <File \"a\"> String\nf _ = File.read \"a\"\n",
    );
    assert_ok(
        "bare caller",
        "f :: String -> <File> String\nf _ = File.read \"a\"\n",
    );
    assert_ok(
        "second label",
        "f :: String -> <File \"a\", File \"b\"> String\nf _ = File.read \"b\"\n",
    );
    assert_ok(
        "open tail receives the rest",
        "g :: String -> <File \"b\" | e> String\ng _ = File.read \"b\"\n\nf :: String -> <File \"a\", File \"b\"> String\nf s = g s\n",
    );
    assert_code(
        "different literal",
        "f :: String -> <File \"a\"> String\nf _ = File.read \"b\"\n",
        "E04001",
    );
    assert_code(
        "non-dependent argument",
        "f :: String -> <File \"a\"> String\nf p = File.read p\n",
        "E04001",
    );
    assert_code(
        "bare requirement",
        "g :: String -> <File> String\ng p = File.read p\n\nf :: String -> <File \"a\"> String\nf p = g p\n",
        "E04001",
    );
}

#[test]
fn adr0064_i4_dependent_file_requirement() {
    assert_ok(
        "dependent argument",
        "f :: (p :: String) -> <File p> String\nf p = File.read p\n",
    );
    assert_ok(
        "dependent argument under a different pattern name",
        "f :: (p :: String) -> <File p> String\nf q = File.read q\n",
    );
    assert_ok(
        "write takes the label from its first argument",
        "f :: (p :: String) -> String -> <File p> Unit\nf p s = File.write p s\n",
    );
    assert_ok(
        "function value under a bare row",
        "f :: List String -> <File> List String\nf xs = map File.read xs\n",
    );
    assert_code(
        "function value requires bare File",
        "f :: List String -> <File \"a\"> List String\nf xs = map File.read xs\n",
        "E04001",
    );
    assert_code(
        "function value under a dependent row",
        "f :: (path :: String) -> List String -> <File path> List String\nf path xs = map File.read xs\n",
        "E04001",
    );
    assert_code(
        "shadowed dependent name is not the dependent argument",
        "f :: (p :: String) -> <File p> String\nf p = case \"z\" of {\n  p -> File.read p\n}\n",
        "E04001",
    );
    assert_code(
        "dependent argument does not satisfy a literal label",
        "f :: (p :: String) -> <File \"a\"> String\nf p = File.read p\n",
        "E04001",
    );
}

fn ide_query_cbor(engine: *const EmetEngine, req: &JsonValue) -> (i32, JsonValue) {
    let req_bytes = encode_cbor(req).expect("encode");
    let mut resp_buf = EmetBytes::empty();
    let rc = unsafe {
        emet::ffi::emet_ide_query_cbor(engine, req_bytes.as_ptr(), req_bytes.len(), &mut resp_buf)
    };
    let resp = unsafe {
        let slice = std::slice::from_raw_parts(resp_buf.ptr, resp_buf.len);
        let parsed = parse_cbor(slice).expect("decode");
        emet_buffer_free(resp_buf);
        parsed
    };
    (rc, resp)
}

#[test]
fn adr0064_i5_export_effect_arguments() {
    let main = "\
pub effect Http {
  get :: String -> String
}

pub reading :: String -> <File \"b\", File \"a\"> String
reading _ = File.read \"a\"

pub fetch :: String -> <Http (\"GET\", \"example.com\", 443), File> String
fetch _ = File.read \"x\"
";
    let mut files = BTreeMap::new();
    files.insert(
        "emet.toml".to_owned(),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n".to_owned(),
    );
    files.insert("src/main.emet".to_owned(), main.to_owned());

    let embed = EmbedEngine::new();
    let prog = embed.load_memory_project(&files).expect("load project");
    let by_name: BTreeMap<&str, &Vec<String>> = prog
        .exports()
        .iter()
        .map(|e| (e.name.as_str(), &e.effects))
        .collect();
    assert_eq!(
        by_name.get("reading").map(|v| v.as_slice()),
        Some(&["File \"b\"".to_owned(), "File \"a\"".to_owned()][..])
    );
    assert_eq!(
        by_name.get("fetch").map(|v| v.as_slice()),
        Some(
            &[
                "Http (\"GET\", \"example.com\", 443)".to_owned(),
                "File".to_owned()
            ][..]
        )
    );

    let files_json = JsonValue::Object(
        files
            .iter()
            .map(|(k, v)| (k.clone(), JsonValue::String(v.clone())))
            .collect(),
    );
    let req = JsonValue::Object(vec![
        ("kind".into(), JsonValue::String("exports".into())),
        ("files".into(), files_json),
        ("file".into(), JsonValue::String("src/main.emet".into())),
    ]);
    let engine = emet_engine_new();
    let (rc, resp) = ide_query_cbor(engine, &req);
    unsafe { emet_engine_free(engine) };
    assert_eq!(rc, 0);
    let exports = resp
        .get("result")
        .and_then(|r| r.get("exports"))
        .and_then(JsonValue::as_array)
        .expect("exports");
    let reading = exports
        .iter()
        .find(|e| e.get("name").and_then(JsonValue::as_str) == Some("reading"))
        .expect("reading export");
    let effs: Vec<&str> = reading
        .get("effects")
        .and_then(JsonValue::as_array)
        .expect("effects")
        .iter()
        .filter_map(JsonValue::as_str)
        .collect();
    assert_eq!(effs, vec!["File \"b\"", "File \"a\""]);
}

#[test]
fn adr0064_i6_literal_outside_rows() {
    for src in [
        "f :: Maybe \"x\"\n",
        "f :: <File \"a\" \"b\"> String\n",
        "f :: <File (\"a\", Int)> String\n",
        "f :: <State (Maybe \"a\")> String\n",
        "f :: String -> \"x\"\n",
    ] {
        let (_, diags) = parse_only(src);
        assert!(
            has_code(&diags, "E01009"),
            "{src:?}: expected E01009, got {diags:?}"
        );
    }
    // Integer literals stay valid in type positions.
    let (_, diags) = parse_only("data V (n :: Int) = V\nf :: V 3 -> Int\n");
    assert!(!has_code(&diags, "E01009"), "{diags:?}");
}

#[test]
fn adr0064_i7_lowercase_effect_rejected() {
    for src in [
        "f :: <file \"a\"> String\n",
        "f :: Unit -> <file \"a\", http | e> String\n",
    ] {
        let (_, diags) = parse_only(src);
        assert!(
            has_code(&diags, "E01009"),
            "{src:?}: expected E01009, got {diags:?}"
        );
    }
}

#[test]
fn adr0064_i8_perform_matches_dependent_label() {
    assert_ok(
        "perform with the dependent argument",
        "f :: (p :: String) -> <File p> String\nf p = perform File.read p\n",
    );
    assert_code(
        "perform with a literal argument",
        "f :: (p :: String) -> <File p> String\nf p = perform File.read \"q\"\n",
        "E04001",
    );
    assert_code(
        "perform with a literal under a literal label",
        "f :: String -> <File \"q\"> String\nf _ = perform File.read \"q\"\n",
        "E04001",
    );
    assert_ok(
        "perform under a bare row",
        "f :: String -> <File> String\nf _ = perform File.read \"q\"\n",
    );
}

#[test]
fn adr0064_i9_duplicate_labels() {
    assert_code(
        "same string twice",
        "f :: String -> <File \"a\", File \"a\"> String\nf _ = File.read \"a\"\n",
        "E04003",
    );
    assert_ok(
        "different strings",
        "f :: String -> <File \"a\", File \"b\"> String\nf _ = File.read \"a\"\n",
    );
    assert_ok(
        "bare and labelled",
        "f :: String -> <File, File \"a\"> String\nf _ = File.read \"a\"\n",
    );
}

#[test]
fn adr0064_i10_literal_argument_labels() {
    let effs = "effect Port {\n  open :: Unit -> Unit\n}\n\neffect Tag {\n  tag :: Unit -> Unit\n}\n\neffect Http {\n  get :: Unit -> Unit\n}\n\n";
    let cases: [(&str, bool); 8] = [
        ("<Http (\"GET\", \"a\"), Http (\"GET\", \"b\")>", false),
        ("<Http (\"GET\", \"a\"), Http (\"GET\", \"a\")>", true),
        ("<Port 1, Port 1.0>", true),
        ("<Port 1.5, Port 1.50>", true),
        ("<Port -1, Port 1>", false),
        ("<Tag 'a', Tag :a, Tag \"a\">", false),
        ("<Http (1, \"a\"), Http (1.0, \"a\")>", true),
        ("<Http (\"GET\", \"a\"), Http (\"a\", \"GET\")>", false),
    ];
    for (row, dup) in cases {
        let src = format!("{effs}f :: Unit -> {row} Unit\nf _ = ()\n");
        let diags = check_source(&src);
        assert_eq!(
            has_code(&diags, "E04003"),
            dup,
            "{row}: E04003 expected={dup}, got {diags:?}"
        );
        if !dup {
            assert!(errors(&diags).is_empty(), "{row}: {diags:?}");
        }
    }
}

fn decoded_semantic_tokens(src: &str) -> Vec<(u32, u32, u32, u32)> {
    let mut files = BTreeMap::new();
    files.insert(
        "emet.toml".to_owned(),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n".to_owned(),
    );
    files.insert("src/main.emet".to_owned(), src.to_owned());
    let data = semantic_tokens(&files, "src/main.emet");
    let (mut line, mut col) = (0u32, 0u32);
    data.chunks(5)
        .map(|c| {
            if c[0] > 0 {
                line += c[0];
                col = c[1];
            } else {
                col += c[1];
            }
            (line, col, c[2], c[3])
        })
        .collect()
}

fn token_kind_at(src: &str, toks: &[(u32, u32, u32, u32)], line: u32, needle: &str) -> Option<u32> {
    let line_src = src.lines().nth(line as usize).expect("line");
    let start = u32::try_from(line_src.find(needle).expect("needle")).expect("col");
    toks.iter()
        .find(|t| t.0 == line && t.1 == start)
        .map(|t| t.3)
}

#[test]
fn adr0064_i1_semantic_tokens_dep_arg_is_parameter_refinement_var_stays_variable() {
    let src = "pub f :: (path :: String) -> <File path> String\nf path = File.read path\n\npub h :: {x :: Int | x > 0} -> Int\nh y = y\n";
    let toks = decoded_semantic_tokens(src);
    // TOK_PARAMETER = 3, TOK_VARIABLE = 4.
    assert_eq!(token_kind_at(src, &toks, 0, "path>"), Some(3), "{toks:?}");
    assert_eq!(token_kind_at(src, &toks, 3, "x >"), Some(4), "{toks:?}");
}

#[test]
fn adr0064_i5_effects_without_arguments_print_as_before() {
    let main = "\
pub effect State s {
  get :: Unit -> s
}

pub counter :: Int -> <State Int> Int
counter n = n

pub reading :: (path :: String) -> <File path> String
reading path = File.read path
";
    let mut files = BTreeMap::new();
    files.insert(
        "emet.toml".to_owned(),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n".to_owned(),
    );
    files.insert("src/main.emet".to_owned(), main.to_owned());
    let embed = EmbedEngine::new();
    let prog = embed.load_memory_project(&files).expect("load project");
    let by_name: BTreeMap<&str, &Vec<String>> = prog
        .exports()
        .iter()
        .map(|e| (e.name.as_str(), &e.effects))
        .collect();
    assert_eq!(
        by_name.get("counter").map(|v| v.as_slice()),
        Some(&["(State Int)".to_owned()][..])
    );
    assert_eq!(
        by_name.get("reading").map(|v| v.as_slice()),
        Some(&["File path".to_owned()][..])
    );
}
