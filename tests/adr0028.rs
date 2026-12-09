use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::check::check_project_dir;
use emet::diagnostic::{DiagnosticBag, DiagnosticCode};
use emet::embed::{
    EmbedCompileOptions, EmbedEngine, HostCallContext, HostFunctionSpec, HostModuleSpec,
    MemorySourceProvider, code_actions_at, completions_at, document_symbols, hover_at, rename_at,
};
use emet::eval::Value;
use emet::explain::{DiagnosticRegistry, run_explain};
use emet::fmt::format_source;
use emet::lint::{lint_project_dir, lint_source};
use emet::module::{resolve_project_from_dir, resolve_project_with_provider};
use emet::numeric::BigInt;
use emet::peg_json::{decode_peg_json, peg_ast_to_module};
use emet::repl::{ReplLineOutcome, ReplSession, complete_repl_input};
use emet::syntax::parse_module;

struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("emet-adr0028-{label}-{}-{id}", std::process::id()));
        if root.exists() {
            let _ = fs::remove_dir_all(&root);
        }
        fs::create_dir_all(&root).expect("create temp workspace");
        Self { root }
    }

    fn path(&self) -> &Path {
        &self.root
    }

    fn write(&self, rel: &str, content: &str) {
        let full = self.root.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(full, content).expect("write temp file");
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn codes_of(bag: &DiagnosticBag) -> Vec<String> {
    bag.resolve()
        .into_iter()
        .map(|d| d.code().to_string())
        .collect()
}

fn count_code(bag: &DiagnosticBag, code: &str) -> usize {
    bag.resolve()
        .into_iter()
        .filter(|d| d.code().as_str() == code)
        .count()
}

#[test]
fn adr0028_i1_empty_import_syntax_comments_and_non_empty_reject() {
    let valid_cases = [
        "import M ()\n",
        "import \"a.emet\" ()\n",
        "import pkg::helper ( )\n",
        "import pkg::helper (\n  -- comment inside empty import\n)\n",
        "import \"a.emet\" (\n  -- comment line 1\n  -- comment line 2\n)\n",
    ];
    for src in valid_cases {
        let mut bag = DiagnosticBag::new();
        let parsed = parse_module("test.emet", src, &mut bag).unwrap_or_else(|| {
            panic!(
                "expected parse success for:\n{src}\nerrors: {:?}",
                bag.resolve()
            )
        });
        assert!(!bag.has_errors(false), "unexpected errors for {src}");
        assert_eq!(parsed.decls.len(), 1);
        let dbg = format!("{:?}", parsed.decls[0].node);
        assert!(
            dbg.contains("empty: true"),
            "expected empty: true in Decl::Import for `{src}`, got: {dbg}"
        );
        // Span must extend through closing `)`.
        let slice = &src[parsed.decls[0].span.start..parsed.decls[0].span.end];
        assert!(
            slice.ends_with(')'),
            "expected import span to end with `)`, got `{slice}`"
        );
    }

    // Non-empty parens, missing closing paren, and `::{...} ()` / `::* ()` must fail with E01009.
    let invalid_cases = [
        "import pkg::helper (x)\n",
        "import pkg::helper (Inline)\n",
        "import \"a.emet\" (x)\n",
        "import \"a.emet\" (\n",
        "import pkg::helper (\n",
        "import pkg::helper (\n  a\n)\n",
        "import pkg::helper::{x} ()\n",
        "import pkg::helper::* ()\n",
    ];
    for src in invalid_cases {
        let mut bag = DiagnosticBag::new();
        let parsed = parse_module("bad.emet", src, &mut bag);
        assert!(
            parsed.is_none() && bag.has_errors(false),
            "expected parse error for `{src}`"
        );
        assert!(
            codes_of(&bag).iter().any(|c| c == "E01009"),
            "expected E01009 for `{src}`, got: {:?}",
            bag.resolve()
        );
    }

    // External peg-hs JSON/CBOR AST conversion for ImportDecl 3rd element.
    let make_peg = |third_field: Option<&str>| {
        let fields_json = match third_field {
            Some(extra) => format!("[\"a.emet\", null, {extra}]"),
            None => "[\"a.emet\", null]".to_owned(),
        };
        format!(
            r#"{{
              "cst": {{
                "type": "rule",
                "kind": "Module",
                "range": {{"start": {{"offset":0,"line":1,"column":1}}, "end": {{"offset":1,"line":1,"column":2}}}},
                "children": []
              }},
              "ast": {{
                "type": "Module",
                "constructor": "Module",
                "fields": [[{{"type": "Decl", "constructor": "ImportDecl", "fields": {fields_json}}}]]
              }},
              "errors": []
            }}"#
        )
    };

    for (extra, expected_empty) in [
        (None, false),
        (Some("\"empty\""), true),
        (
            Some(r#"{"type":"Bool","constructor":"Empty","fields":[]}"#),
            true,
        ),
        (
            Some(r#"{"type":"Bool","constructor":"True","fields":[]}"#),
            true,
        ),
        (
            Some(r#"{"type":"Bool","constructor":"False","fields":[]}"#),
            false,
        ),
    ] {
        let peg = decode_peg_json(&make_peg(extra)).expect("decode peg json");
        let mut bag = DiagnosticBag::new();
        let module = peg_ast_to_module("peg.emet", &peg, &mut bag).expect("peg_ast_to_module");
        assert!(!bag.has_errors(false));
        let dbg = format!("{:?}", module.decls[0].node);
        assert!(
            dbg.contains(&format!("empty: {expected_empty}")),
            "expected empty: {expected_empty} for {extra:?}, got: {dbg}"
        );
    }
}

#[test]
fn adr0028_i2_empty_import_validates_target_and_cycles() {
    // 1. Missing module, missing relative file, and unknown std module fail with E03006.
    let missing_ws = TempWorkspace::new("i2-missing");
    missing_ws.write(
        "emet.toml",
        "[package]\nname = \"i2_missing\"\nversion = \"0.1.0\"\n",
    );
    missing_ws.write(
        "src/main.emet",
        "\
import package::nope ()
import \"missing.emet\" ()
import std::NoSuchModule ()

pub main :: Int
main = 0
",
    );
    let check_bag = check_project_dir(missing_ws.path());
    assert_eq!(
        count_code(&check_bag, "E03006"),
        3,
        "{:?}",
        check_bag.resolve()
    );

    // 2. ADR 0009 sandbox path containment: parent escape, absolute path, and escaping symlink -> E03006.
    let escape_ws = TempWorkspace::new("i2-escape");
    escape_ws.write("outside.emet", "pub x :: Int\nx = 1\n");
    escape_ws.write(
        "pkg/emet.toml",
        "[package]\nname = \"i2_escape\"\nversion = \"0.1.0\"\n",
    );
    escape_ws.write(
        "pkg/src/main.emet",
        "\
import \"../../outside.emet\" ()
import \"/etc/passwd\" ()

pub main :: Int
main = 0
",
    );
    let esc_res = resolve_project_from_dir(&escape_ws.path().join("pkg"));
    assert_eq!(
        count_code(&esc_res.diagnostics, "E03006"),
        2,
        "{:?}",
        esc_res.diagnostics.resolve()
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let link_ws = TempWorkspace::new("i2-symlink");
        link_ws.write("secret.emet", "pub x :: Int\nx = 1\n");
        link_ws.write(
            "pkg/emet.toml",
            "[package]\nname = \"i2_sym\"\nversion = \"0.1.0\"\n",
        );
        link_ws.write(
            "pkg/src/main.emet",
            "import \"leak.emet\" ()\npub main :: Int\nmain = 0\n",
        );
        symlink(
            link_ws.path().join("secret.emet"),
            link_ws.path().join("pkg/src/leak.emet"),
        )
        .expect("create symlink");
        let sym_res = resolve_project_from_dir(&link_ws.path().join("pkg"));
        assert!(
            count_code(&sym_res.diagnostics, "E03006") >= 1,
            "escaping symlink must fail with E03006: {:?}",
            sym_res.diagnostics.resolve()
        );
    }

    // 3. Cycle detection across relative empty imports -> E03001.
    let cycle_ws = TempWorkspace::new("i2-cycle");
    cycle_ws.write(
        "emet.toml",
        "[package]\nname = \"i2_cycle\"\nversion = \"0.1.0\"\n",
    );
    cycle_ws.write(
        "src/main.emet",
        "import \"a.emet\" ()\npub main :: Int\nmain = 0\n",
    );
    cycle_ws.write("src/a.emet", "import \"b.emet\" ()\npub a :: Int\na = 1\n");
    cycle_ws.write("src/b.emet", "import \"a.emet\" ()\npub b :: Int\nb = 2\n");
    let cycle_res = resolve_project_from_dir(cycle_ws.path());
    assert!(
        count_code(&cycle_res.diagnostics, "E03001") >= 1,
        "expected cycle error E03001: {:?}",
        cycle_res.diagnostics.resolve()
    );

    // 4. Target file diagnostics (type error inside empty-imported file) must still be reported.
    let diag_ws = TempWorkspace::new("i2-target-type-err");
    diag_ws.write(
        "emet.toml",
        "[package]\nname = \"i2_diag\"\nversion = \"0.1.0\"\n",
    );
    diag_ws.write(
        "src/main.emet",
        "import \"broken.emet\" ()\nimport package::broken_mod ()\n\npub main :: Int\nmain = 1\n",
    );
    diag_ws.write("src/broken.emet", "pub x :: Int\nx = \"not an int\"\n");
    diag_ws.write("src/broken_mod.emet", "pub y :: Bool\ny = 123\n");
    let diag_bag = check_project_dir(diag_ws.path());
    assert!(
        count_code(&diag_bag, "E02101") >= 2,
        "expected type errors from both empty-imported targets: {:?}",
        diag_bag.resolve()
    );
}

#[test]
fn adr0028_i3_empty_import_blocks_symbols_aliases_std_host_and_transitivity() {
    // 1. Unqualified symbol, qualified alias, and std:: exports blocked.
    let ws = TempWorkspace::new("i3-blocks");
    ws.write(
        "emet.toml",
        "[package]\nname = \"i3_blocks\"\nversion = \"0.1.0\"\n",
    );
    ws.write(
        "src/helper.emet",
        "pub secretVal :: Int\nsecretVal = 42\n\npub data Box = Box Int\n",
    );
    ws.write("src/rel.emet", "pub relVal :: Int\nrelVal = 99\n");
    ws.write(
        "src/mid.emet",
        "import package::helper ()\npub midFn :: Int\nmidFn = 7\n",
    );
    ws.write(
        "src/main.emet",
        "\
import package::helper ()
import \"rel.emet\" ()
import std::Map ()
import package::mid

bad1 :: Int
bad1 = secretVal

bad2 :: Int
bad2 = helper.secretVal

bad3 :: Int
bad3 = Helper.secretVal

bad4 :: Int
bad4 = relVal

bad5 :: Int
bad5 = size (empty)

pub main :: Int
main = midFn
",
    );
    let bag = check_project_dir(ws.path());
    assert!(
        count_code(&bag, "E02102") >= 5,
        "expected unbound errors for all symbols/aliases from empty imports, got: {:?}",
        bag.resolve()
    );

    // 2. Non-transitivity check with clean main: `main` imports `mid` (regular), `mid` imports `helper ()` (empty).
    let trans_files = BTreeMap::from([
        (
            "emet.toml".to_owned(),
            "[package]\nname = \"i3_trans\"\nversion = \"0.1.0\"\n".to_owned(),
        ),
        (
            "src/helper.emet".to_owned(),
            "pub secretVal :: Int\nsecretVal = 42\n".to_owned(),
        ),
        (
            "src/mid.emet".to_owned(),
            "import package::helper ()\npub midFn :: Int\nmidFn = 7\n".to_owned(),
        ),
        (
            "src/main.emet".to_owned(),
            "import package::mid\n\npub main :: Int\nmain = secretVal\n".to_owned(),
        ),
    ]);
    let mem = MemorySourceProvider::from_files(trans_files).expect("mem");
    let trans_bag = emet::typesys::check_project_with_provider(Path::new(""), &mem);
    assert!(
        count_code(&trans_bag, "E02102") >= 1,
        "empty import in mid must not transitively expose symbols to main: {:?}",
        trans_bag.resolve()
    );

    // 3. Host module blocked by `import hostmod ()`.
    let host_mod = HostModuleSpec {
        module_name: "CustomHost".to_owned(),
        opaque_types: Vec::new(),
        effects: Vec::new(),
        functions: vec![HostFunctionSpec {
            name: "hostPing".to_owned(),
            signature: "Int -> Int".to_owned(),
            arity: 1,
            required_effect: None,
            callback: Arc::new(|_ctx: &mut HostCallContext<'_>, args: &[Value]| {
                Ok(args
                    .first()
                    .cloned()
                    .unwrap_or(Value::Int(BigInt::from_i64(0))))
            }),
        }],
    };
    let engine = EmbedEngine::new().with_host_module(host_mod);
    let host_files = BTreeMap::from([
        (
            "emet.toml".to_owned(),
            "[package]\nname = \"i3_host\"\nversion = \"0.1.0\"\n".to_owned(),
        ),
        (
            "src/main.emet".to_owned(),
            "\
import CustomHost ()

pub main :: Int
main = CustomHost.hostPing 1 + hostPing 2
"
            .to_owned(),
        ),
    ]);
    let host_err = engine
        .load_memory_project(&host_files)
        .expect_err("empty import of host module must not expose host functions or aliases");
    assert!(
        count_code(&host_err, "E02102") >= 2,
        "expected E02102 for host symbols under empty import: {:?}",
        host_err.resolve()
    );
}

#[test]
fn adr0028_i4_empty_import_independence_and_order_invariance() {
    let base_helper = "pub addOne :: Int -> Int\naddOne x = x + 1\n";
    let extra_a = "pub unusedA :: Int\nunusedA = 10\n";
    let extra_b = "pub unusedB :: Int\nunusedB = 20\n";

    // Adding/removing empty imports preserves visible symbols and runtime result.
    let without_empty = BTreeMap::from([
        (
            "emet.toml".to_owned(),
            "[package]\nname = \"i4_indep\"\nversion = \"0.1.0\"\n".to_owned(),
        ),
        ("src/helper.emet".to_owned(), base_helper.to_owned()),
        ("src/a.emet".to_owned(), extra_a.to_owned()),
        ("src/b.emet".to_owned(), extra_b.to_owned()),
        (
            "src/main.emet".to_owned(),
            "import package::helper::{addOne}\n\npub main :: Int\nmain = addOne 41\n".to_owned(),
        ),
    ]);
    let mut with_empty = without_empty.clone();
    with_empty.insert(
        "src/main.emet".to_owned(),
        "\
import package::a ()
import package::helper::{addOne}
import \"b.emet\" ()

pub main :: Int
main = addOne 41
"
        .to_owned(),
    );

    let engine = EmbedEngine::new();
    let res1 = engine
        .load_memory_project(&without_empty)
        .expect("without empty")
        .call_function("main", vec![])
        .expect("call without empty");
    let res2 = engine
        .load_memory_project(&with_empty)
        .expect("with empty")
        .call_function("main", vec![])
        .expect("call with empty");
    assert_eq!(res1.result.value, res2.result.value);

    // Order invariance of diagnostics multiset and effective import set on conflict + duplicate.
    let order1 = BTreeMap::from([
        (
            "emet.toml".to_owned(),
            "[package]\nname = \"i4_ord\"\nversion = \"0.1.0\"\n".to_owned(),
        ),
        ("src/helper.emet".to_owned(), base_helper.to_owned()),
        ("src/a.emet".to_owned(), extra_a.to_owned()),
        (
            "src/main.emet".to_owned(),
            "\
import package::helper
import package::helper
import package::helper ()
import package::a ()

pub main :: Int
main = addOne 10
"
            .to_owned(),
        ),
    ]);
    let order2 = BTreeMap::from([
        (
            "emet.toml".to_owned(),
            "[package]\nname = \"i4_ord\"\nversion = \"0.1.0\"\n".to_owned(),
        ),
        ("src/helper.emet".to_owned(), base_helper.to_owned()),
        ("src/a.emet".to_owned(), extra_a.to_owned()),
        (
            "src/main.emet".to_owned(),
            "\
import package::a ()
import package::helper ()
import package::helper
import package::helper

pub main :: Int
main = addOne 10
"
            .to_owned(),
        ),
    ]);

    let mem1 = MemorySourceProvider::from_files(order1).expect("mem1");
    let mem2 = MemorySourceProvider::from_files(order2).expect("mem2");
    let r1 = resolve_project_with_provider(Path::new(""), &mem1);
    let r2 = resolve_project_with_provider(Path::new(""), &mem2);

    let mut codes1 = codes_of(&r1.diagnostics);
    let mut codes2 = codes_of(&r2.diagnostics);
    codes1.sort();
    codes2.sort();
    assert_eq!(
        codes1, codes2,
        "diagnostic code multiset must be order-invariant"
    );
    assert_eq!(count_code(&r1.diagnostics, "E03009"), 1);
    assert_eq!(count_code(&r1.diagnostics, "E03010"), 1);

    // Check that E03010 sits on the first line of the later-appearing form in each permutation.
    let e03010_1 = r1
        .diagnostics
        .resolve()
        .into_iter()
        .find(|d| d.code().as_str() == "E03010")
        .expect("e03010 in order1");
    assert_eq!(e03010_1.span().line, 3);
    let e03010_2 = r2
        .diagnostics
        .resolve()
        .into_iter()
        .find(|d| d.code().as_str() == "E03010")
        .expect("e03010 in order2");
    assert_eq!(e03010_2.span().line, 3);
}

#[test]
fn adr0028_i5_duplicate_e03009_and_conflict_e03010() {
    // 1. k=3 duplicate regular imports -> 2 E03009 on lines 2 & 3.
    // 2. k=3 duplicate empty imports -> 2 E03009 on lines 5 & 6.
    // 3. Relative duplicate `import "rel.emet" ()` twice -> 1 E03009.
    // 4. Cross-form same ModuleId (`import package::x` + `import "x.emet" ()`) -> E03010 on line 2.
    let ws = TempWorkspace::new("i5-diag");
    ws.write(
        "emet.toml",
        "[package]\nname = \"i5_diag\"\nversion = \"0.1.0\"\n",
    );
    ws.write("src/a.emet", "pub fa :: Int\nfa = 1\n");
    ws.write("src/b.emet", "pub fb :: Int\nfb = 2\n");
    ws.write("src/c.emet", "pub fc :: Int\nfc = 3\n");
    ws.write("src/d.emet", "pub fd :: Int\nfd = 4\n");
    ws.write("src/e.emet", "pub fe :: Int\nfe = 5\n");
    ws.write("src/rel.emet", "pub fr :: Int\nfr = 6\n");
    ws.write(
        "src/main.emet",
        "\
import package::a
import package::a
import package::a
import package::b ()
import package::b ()
import package::b ()
import \"rel.emet\" ()
import \"rel.emet\" ()
import package::c
import \"c.emet\" ()
import package::d ()
import package::d::{fd}
import package::e::*
import package::e ()

pub main :: Int
main = fa + fd + fe
",
    );
    let res = resolve_project_from_dir(ws.path());
    let diags = res.diagnostics.resolve();

    let dup_lines: Vec<usize> = diags
        .iter()
        .filter(|d| d.code().as_str() == "E03009")
        .map(|d| d.span().line)
        .collect();
    assert_eq!(
        dup_lines,
        vec![2, 3, 5, 6, 8],
        "unexpected E03009 lines: {diags:?}"
    );

    let conflict_lines: Vec<usize> = diags
        .iter()
        .filter(|d| d.code().as_str() == "E03010")
        .map(|d| d.span().line)
        .collect();
    assert_eq!(
        conflict_lines,
        vec![10, 12, 14],
        "unexpected E03010 lines: {diags:?}"
    );
}

#[test]
fn adr0028_i6_lint_e07101_exclusion_and_fmt_idempotence() {
    // 1. Standalone lint_source excludes `import M ()` and `import "a.emet" ()` from E07101.
    let src = "\
import std::List ()
import std::Map
import \"extra.emet\" ()

pub main :: Int
main = 1
";
    let bag = lint_source("main.emet", src);
    let unused_diags: Vec<_> = bag
        .resolve()
        .into_iter()
        .filter(|d| d.code() == DiagnosticCode::from_static("E07101"))
        .collect();
    assert_eq!(
        unused_diags.len(),
        1,
        "only `std::Map` should trigger E07101, got: {unused_diags:?}"
    );
    assert!(unused_diags[0].message().contains("Map"));

    // 2. Project lint_project_dir excludes empty imports from E07101.
    let ws = TempWorkspace::new("i6-lint");
    ws.write(
        "emet.toml",
        "[package]\nname = \"i6_lint\"\nversion = \"0.1.0\"\n",
    );
    ws.write("src/helper.emet", "pub h :: Int\nh = 1\n");
    ws.write("src/rel.emet", "pub r :: Int\nr = 2\n");
    ws.write(
        "src/main.emet",
        "\
import package::helper ()
import \"rel.emet\" ()
import std::List ()

pub main :: Int
main = 0
",
    );
    let proj_bag = lint_project_dir(ws.path());
    assert_eq!(
        count_code(&proj_bag, "E07101"),
        0,
        "empty imports must never emit E07101: {:?}",
        proj_bag.resolve()
    );

    // 3. Formatter normalizes whitespace and is idempotent.
    let messy = "\
import   M  (  )
import   \"a.emet\"   (   )
import   pkg::sub   (
  -- preserve comment
)

main :: Int
main = 1
";
    let formatted1 = format_source("fmt.emet", messy).expect("format 1");
    assert!(
        formatted1.contains("import M ()\n"),
        "expected `import M ()`, got:\n{formatted1}"
    );
    assert!(
        formatted1.contains("import \"a.emet\" ()\n"),
        "expected `import \"a.emet\" ()`, got:\n{formatted1}"
    );
    assert!(
        formatted1.contains("-- preserve comment"),
        "expected comment preserved, got:\n{formatted1}"
    );
    let formatted2 = format_source("fmt.emet", &formatted1).expect("format 2");
    assert_eq!(formatted1, formatted2, "format_source must be idempotent");
}

#[test]
fn adr0028_a1_relative_path_host_module_and_repl_integration() {
    // 1. Relative path regular import works in EmbedEngine eval AND mimoid AOT compile.
    let files = BTreeMap::from([
        (
            "emet.toml".to_owned(),
            "[package]\nname = \"a1_rel\"\nversion = \"0.1.0\"\n".to_owned(),
        ),
        (
            "src/math_rel.emet".to_owned(),
            "pub square :: Int -> Int\nsquare n = n * n\n".to_owned(),
        ),
        (
            "src/side_only.emet".to_owned(),
            "pub sideVal :: Int\nsideVal = 999\n".to_owned(),
        ),
        (
            "src/main.emet".to_owned(),
            "\
import \"math_rel.emet\"
import \"side_only.emet\" ()

pub main :: Int
main = square 6
"
            .to_owned(),
        ),
    ]);
    let engine = EmbedEngine::new();
    let loaded = engine
        .load_memory_project(&files)
        .expect("load project with relative regular + empty imports");
    let eval_out = loaded.call_function("main", vec![]).expect("eval main");
    assert_eq!(eval_out.result.value, Value::Int(BigInt::from_i64(36)));

    let compiled = loaded
        .compile(&EmbedCompileOptions::default())
        .expect("compile project with relative import");
    assert!(!compiled.mcore_ir.is_empty());

    // 2. REPL integration with --import-root: regular relative import works, empty import hides symbols
    //    and preserves declaration source, and type errors in empty target are reported.
    let repl_ws = TempWorkspace::new("a1-repl");
    repl_ws.write(
        "emet.toml",
        "[package]\nname = \"a1_repl\"\nversion = \"0.1.0\"\n",
    );
    repl_ws.write("src/helper.emet", "pub inc :: Int -> Int\ninc x = x + 1\n");
    repl_ws.write(
        "src/rel.emet",
        "pub triple :: Int -> Int\ntriple x = x * 3\n",
    );
    repl_ws.write("src/bad.emet", "pub broken :: Int\nbroken = \"bad\"\n");

    let mut session = ReplSession::new(Some(repl_ws.path().to_path_buf()));
    assert!(matches!(
        session.eval_input("import package::helper ()"),
        ReplLineOutcome::Defined
    ));
    assert!(matches!(
        session.eval_input("import \"src/rel.emet\""),
        ReplLineOutcome::Defined
    ));
    assert!(
        session.decls_source.contains("import package::helper ()"),
        "REPL must retain empty import notation: {}",
        session.decls_source
    );

    // Completions must NOT include `inc` or `Helper` from empty import.
    let comps = complete_repl_input(&session, "inc");
    assert!(
        !comps.iter().any(|c| c == "inc"),
        "empty import must not enter REPL completions: {comps:?}"
    );

    // `inc 1` and `helper.inc 1` fail, while `triple 4` from regular relative import succeeds!
    assert!(matches!(
        session.eval_input("inc 1"),
        ReplLineOutcome::Error(_)
    ));
    assert!(matches!(
        session.eval_input("helper.inc 1"),
        ReplLineOutcome::Error(_)
    ));
    match session.eval_input("triple 4") {
        ReplLineOutcome::Value(v) => assert_eq!(v, "12"),
        other => panic!("expected Value(\"12\"), got {other:?}"),
    }

    // Importing a broken file via empty import in REPL reports its type error.
    match session.eval_input("import \"src/bad.emet\" ()") {
        ReplLineOutcome::Error(bag) => {
            assert!(
                count_code(&bag, "E02101") >= 1,
                "expected E02101 from broken empty import target, got: {:?}",
                bag.resolve()
            );
        }
        other => panic!("expected Error for broken empty import, got {other:?}"),
    }
}

#[test]
fn adr0028_a2_lsp_scope_and_quickfix_exclusion() {
    let files = BTreeMap::from([
        (
            "emet.toml".to_owned(),
            "[package]\nname = \"a2_lsp\"\nversion = \"0.1.0\"\n".to_owned(),
        ),
        (
            "src/helper.emet".to_owned(),
            "pub helper :: Int -> Int\nhelper x = x + 1\n\npub hiddenFn :: Int\nhiddenFn = 10\n"
                .to_owned(),
        ),
        (
            "src/rel.emet".to_owned(),
            "pub relFn :: Int\nrelFn = 20\n".to_owned(),
        ),
        (
            "src/main.emet".to_owned(),
            "\
import package::helper ()
import \"rel.emet\" ()
import std::List

main :: Int
main = 1

probe :: Int
probe = hiddenFn
"
            .to_owned(),
        ),
    ]);

    // 1. E07101 quickfix must NOT be generated on lines 0 (`package::helper ()`) or 1 (`"rel.emet" ()`),
    //    while line 2 (`std::List`) MUST still offer E07101 quickfix.
    let actions_empty_mod = code_actions_at(&files, "src/main.emet", 0, 0, 0, 25);
    assert!(
        !actions_empty_mod.iter().any(|a| a.title.contains("E07101")),
        "empty import must not produce E07101 quickfix: {actions_empty_mod:?}"
    );
    let actions_empty_rel = code_actions_at(&files, "src/main.emet", 1, 0, 1, 20);
    assert!(
        !actions_empty_rel.iter().any(|a| a.title.contains("E07101")),
        "empty relative import must not produce E07101 quickfix: {actions_empty_rel:?}"
    );
    let actions_unused_std = code_actions_at(&files, "src/main.emet", 2, 0, 2, 16);
    assert!(
        actions_unused_std
            .iter()
            .any(|a| a.title.contains("E07101")),
        "regular unused import must still offer E07101 quickfix: {actions_unused_std:?}"
    );

    // 2. Completions must exclude `hiddenFn`, `relFn`, and `helper::` completions from empty imports.
    let comp_unqual = completions_at(&files, "src/main.emet", 8, 9);
    assert!(
        !comp_unqual
            .iter()
            .any(|c| c.label == "hiddenFn" || c.label == "relFn" || c.label == "helper"),
        "empty imports must not supply completion items: {comp_unqual:?}"
    );

    let mut qual_files = files.clone();
    qual_files.insert(
        "src/main.emet".to_owned(),
        "import package::helper ()\n\nmain :: Int\nmain = helper::\n".to_owned(),
    );
    let comp_qual = completions_at(&qual_files, "src/main.emet", 3, 15);
    assert!(
        !comp_qual.iter().any(|c| c.label == "hiddenFn"),
        "empty import must not supply qualified completions: {comp_qual:?}"
    );

    // 3. Hover on `hiddenFn` (unbound because import is empty) must NOT resolve to `helper.emet`.
    let hov = hover_at(&files, "src/main.emet", 8, 10);
    assert!(
        hov.is_none(),
        "hover on symbol from empty import must be None, got: {hov:?}"
    );

    // 4. document_symbols preserves empty import outline (`detail: Some("()")`).
    let syms = document_symbols(&files, "src/main.emet");
    let imp_mod = syms
        .iter()
        .find(|s| s.name == "package::helper")
        .expect("import package::helper in outline");
    assert_eq!(imp_mod.detail.as_deref(), Some("()"));
    let imp_rel = syms
        .iter()
        .find(|s| s.name == "rel.emet")
        .expect("import rel.emet in outline");
    assert_eq!(imp_rel.detail.as_deref(), Some("()"));

    // 5. Rename `helper` function in `src/helper.emet` must NOT touch `import package::helper ()`.
    let edits = rename_at(&files, "src/helper.emet", 0, 4, "assist").expect("rename helper fn");
    assert!(edits.contains_key("src/helper.emet"));
    assert!(
        !edits.contains_key("src/main.emet"),
        "rename must not alter `import package::helper ()`: {edits:?}"
    );
}

#[test]
fn adr0028_a3_docs_specs_readme_and_explain_sync() {
    // 1. DiagnosticRegistry & `emet explain` for E03009 and E03010.
    let registry = DiagnosticRegistry::builtin();
    let e03009 = registry
        .get(DiagnosticCode::from_static("E03009"))
        .expect("E03009 must be registered");
    assert_eq!(e03009.title, "Duplicate module import");
    let e03010 = registry
        .get(DiagnosticCode::from_static("E03010"))
        .expect("E03010 must be registered");
    assert_eq!(e03010.title, "Conflicting regular and empty import");

    let explain = run_explain(registry, &["E03009".to_owned(), "E03010".to_owned()]);
    assert_eq!(explain.exit_code, 0);
    assert!(explain.stdout.contains("E03009"));
    assert!(explain.stdout.contains("E03010"));

    // 2. Docs sync checks: ADR 0028 accepted, specifications.md updated, roadmap.md removed, READMEs synced.
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let adr_doc =
        fs::read_to_string(root.join("docs/adr/0028-empty-import-syntax-and-semantics.md"))
            .expect("read ADR 0028");
    assert!(
        adr_doc.contains("Status: accepted\n"),
        "ADR 0028 must have Status: accepted"
    );

    let specs = fs::read_to_string(root.join("docs/specifications.md")).expect("specifications.md");
    assert!(specs.contains("E03009"));
    assert!(specs.contains("E03010"));
    assert!(specs.contains("0028-empty-import-syntax-and-semantics.md)（`accepted`）"));
    assert!(!specs.contains("0028-empty-import-syntax-and-semantics.md)（`accepted-pending`）"));

    let roadmap = fs::read_to_string(root.join("docs/roadmap.md")).expect("roadmap.md");
    assert!(
        !roadmap.contains("ADR 0028"),
        "completed ADR 0028 item must be removed from docs/roadmap.md"
    );

    let readme = fs::read_to_string(root.join("README.md")).expect("README.md");
    assert!(readme.contains("import") && readme.contains("()"));
    let readme_ja = fs::read_to_string(root.join("README.ja.md")).expect("README.ja.md");
    assert!(readme_ja.contains("import") && readme_ja.contains("()"));
}
