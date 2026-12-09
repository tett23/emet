use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use emet::diagnostic::DiagnosticBag;
use emet::fmt::{format_source, format_source_with_cst, run_fmt_cli_with_stdin};
use emet::peg_json::{CstElementType, CstNode, PegPos, PegRange};
use emet::run_cli;
use emet::syntax::parse_module;

static NEXT_TMP_ID: AtomicU64 = AtomicU64::new(0);

fn unique_temp_dir(label: &str) -> PathBuf {
    let id = NEXT_TMP_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "emet_adr0019_{label}_{}_{}",
        std::process::id(),
        id
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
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

#[test]
fn adr0019_i1_qualified_colon_colon_non_ascii_tokens_comments_and_ast_preserved() {
    let src = "\
-- 日本語モジュールコメント αβγ
import std::List

pub(in package::parent) renderItem :: std::List String -> Foo::Bar
renderItem xs = Foo::bar :sym :\"日本語シンボル\" \"文字列αβ\" 'あ'  -- 行末コメント λ
";

    let formatted = format_source("I1.emet", src).expect("format_source must succeed");
    assert!(
        formatted.contains("-- 日本語モジュールコメント αβγ"),
        "leading non-ASCII comment lost: {formatted}"
    );
    assert!(
        formatted.contains("-- 行末コメント λ"),
        "trailing non-ASCII comment lost: {formatted}"
    );
    assert!(
        formatted.contains("import std::List"),
        "import path broken: {formatted}"
    );
    assert!(
        formatted.contains("pub(in package::parent) renderItem :: std::List String -> Foo::Bar"),
        "qualified :: in visibility or type corrupted: {formatted}"
    );
    assert!(
        formatted.contains("Foo::bar :sym :\"日本語シンボル\" \"文字列αβ\" 'あ'"),
        "qualified :: or non-ASCII literals corrupted: {formatted}"
    );

    let mut bag_orig = DiagnosticBag::new();
    let ast_orig = parse_module("orig.emet", src, &mut bag_orig).expect("orig parses");
    let mut bag_fmt = DiagnosticBag::new();
    let ast_fmt = parse_module("fmt.emet", &formatted, &mut bag_fmt).expect("fmt parses");
    assert_eq!(ast_orig, ast_fmt, "AST must remain invariant after fmt");
}

#[test]
fn adr0019_i2_structural_newlines_type_alias_effect_sort_and_squeeze_idempotent() {
    let messy = "\u{FEFF}\
type Eff = <File, Console>  \r\n\
\r\n\
\r\n\
type OpenEff e = <Net, File, Console | e>\r\n\
\r\n\
data Book = Book { title :: String, year :: Nat }\r\n\
\r\n\
data Expr = Lit Int | Add Expr Expr\r\n\
\r\n\
abs :: Int -> Int\r\n\
abs x | x < 0 = -x | otherwise = x\r\n\
\r\n\
useWhere :: Int -> Int\r\n\
useWhere x = a + 1 where { a = x }\r\n\
\r\n\
emptyWhere :: Int -> Int\r\n\
emptyWhere x = x where {}\r\n\
\r\n\
mkBook :: String -> Book\r\n\
mkBook s = Book { title = s, year = 2026 }\r\n";

    let fmt1 = format_source("I2.emet", messy).expect("first format succeeds");
    let fmt2 = format_source("I2.emet", &fmt1).expect("second format succeeds");
    assert_eq!(fmt1, fmt2, "format_source must be strictly idempotent");

    assert!(!fmt1.starts_with('\u{FEFF}'));
    assert!(!fmt1.contains('\r'));
    assert!(!fmt1.contains("\n\n\n"));
    for line in fmt1.lines() {
        assert!(!line.ends_with(' ') && !line.ends_with('\t'));
    }

    assert!(
        fmt1.contains("type Eff = <Console, File>\n"),
        "type alias effect row must be sorted: {fmt1}"
    );
    assert!(
        fmt1.contains("type OpenEff e = <Console, File, Net | e>\n"),
        "open effect row after `=` must be sorted: {fmt1}"
    );
    assert!(
        fmt1.contains("data Book = Book { title :: String, year :: Nat }\n"),
        "record data ctor must stay inline: {fmt1}"
    );
    assert!(
        fmt1.contains("data Expr = Lit Int | Add Expr Expr\n"),
        "ADT `|` must stay inline: {fmt1}"
    );
    assert!(
        fmt1.contains("abs x\n  | x < 0 = -x\n  | otherwise = x\n"),
        "guard `|` lines must get structural newlines and 2-space ContLine indent: {fmt1}"
    );
    assert!(
        fmt1.contains("useWhere x = a + 1 where {\n  a = x\n}\n"),
        "block `where {{ ... }}` must expand with 2-space indent: {fmt1}"
    );
    assert!(
        fmt1.contains("emptyWhere x = x where {}\n"),
        "empty `{{}}` block must stay inline: {fmt1}"
    );
    assert!(
        fmt1.contains("mkBook s = Book { title = s, year = 2026 }\n"),
        "record literal must stay inline: {fmt1}"
    );
}

#[test]
fn adr0019_i3_syntax_error_and_check_mode_preserve_files_and_exit_1() {
    let dir = unique_temp_dir("i3");
    let broken_path = dir.join("Broken.emet");
    let broken_src = "f :: Int -> Int\nf x = (\n";
    fs::write(&broken_path, broken_src).expect("write broken");
    assert!(format_source("Broken.emet", broken_src).is_err());

    let (code, out, err) = run_cli_captured(&["fmt", broken_path.to_str().expect("utf8")]);
    assert_eq!(code, 1);
    assert!(out.is_empty());
    assert!(!err.is_empty());
    assert_eq!(
        fs::read_to_string(&broken_path).expect("read broken"),
        broken_src
    );

    let messy_path = dir.join("Messy.emet");
    let messy_src = "f :: Int -> Int\nf x = x where { a = 1 }\n";
    fs::write(&messy_path, messy_src).expect("write messy");

    let (chk_code, chk_out, chk_err) =
        run_cli_captured(&["fmt", "--check", messy_path.to_str().expect("utf8")]);
    assert_eq!(chk_code, 1);
    assert!(chk_out.is_empty());
    assert!(!chk_err.is_empty());
    assert_eq!(
        fs::read_to_string(&messy_path).expect("read messy"),
        messy_src
    );

    let (fmt_code, fmt_out, fmt_err) =
        run_cli_captured(&["fmt", messy_path.to_str().expect("utf8")]);
    assert_eq!(fmt_code, 0, "fmt stderr: {fmt_err}");
    assert!(fmt_out.is_empty());

    let (ok_code, ok_out, ok_err) =
        run_cli_captured(&["fmt", "--check", messy_path.to_str().expect("utf8")]);
    assert_eq!(ok_code, 0, "check stderr: {ok_err}");
    assert!(ok_out.is_empty());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0019_i4_lean4_fmt_model_proves_squeeze_layout_and_sort_termination_and_idempotence() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let lean_path = manifest_dir.join("formal/Fmt.lean");
    let lean_src = fs::read_to_string(&lean_path).expect("formal/Fmt.lean must exist");

    assert!(!lean_src.contains("sorry"), "forbidden sorry in Lean model");
    assert!(!lean_src.contains("admit"), "forbidden admit in Lean model");
    for expected in ["squeeze", "sortEff", "fmt", "theorem", "idempotent"] {
        assert!(
            lean_src.contains(expected),
            "formal/Fmt.lean missing `{expected}`"
        );
    }

    if let Ok(output) = Command::new("lean").arg(&lean_path).output() {
        assert!(
            output.status.success(),
            "lean formal/Fmt.lean failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    } else if std::env::var("EMET_REQUIRE_LEAN").ok().as_deref() == Some("1") {
        panic!("EMET_REQUIRE_LEAN=1 set but `lean` binary was not found");
    }
}

#[test]
fn adr0019_a1_regressions_no_dropped_tokens_tight_colon_colon_and_case_indent_reset() {
    // Regression 1: `case ... of { ... }` followed by function WITHOUT `::` must reset indent to 0.
    let case_src = "\
f x = case x of {
  0 -> 1
  _ -> 2
}

g y = y + 1
";
    let case_fmt = format_source("CaseReset.emet", case_src).expect("case formats");
    assert!(
        case_fmt.contains("\ng y = y + 1\n"),
        "case_indent_stack leaked into function without `::`: {case_fmt}"
    );
    assert_eq!(
        format_source("CaseReset.emet", &case_fmt).expect("idempotent"),
        case_fmt
    );

    let single_line_case = "\
f x = case x of { 0 -> 1; _ -> 2 }
g y = y + 1
";
    let single_case_fmt = format_source("CaseSingle.emet", single_line_case).expect("single case");
    assert!(
        single_case_fmt.contains("\ng y = y + 1\n"),
        "single-line case leaked indent into function without `::`: {single_case_fmt}"
    );

    // Regression 2: `::` in expressions and type annotations stays tight, while signature `::` keeps spaces.
    let qual_src = "\
useQual :: std::Maybe Int -> Foo::Result
useQual x = Foo::map std::id x
";
    let qual_fmt = format_source("Qual.emet", qual_src).expect("qual formats");
    assert_eq!(qual_fmt, qual_src);

    // Regression 3: `type` alias effect row sorting after `=`, while multiline/commented row is untouched.
    let eff_src = "\
type Pair = <File, Console>
type Keep = <File,
  -- keep comment order
  Console>
";
    let eff_fmt = format_source("Eff.emet", eff_src).expect("eff formats");
    assert!(eff_fmt.contains("type Pair = <Console, File>\n"));
    assert!(eff_fmt.contains("-- keep comment order"));

    // Regression 4: stdin `-` path formatting works and preserves symbols after function name (`f :sym`).
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_fmt_cli_with_stdin(
        &["-".to_owned()],
        Cursor::new(b"tag :: Symbol\ntag = f :sym\n" as &[u8]),
        &mut out,
        &mut err,
    );
    assert_eq!(code, 0, "stderr: {}", String::from_utf8_lossy(&err));
    assert_eq!(
        String::from_utf8_lossy(&out),
        "tag :: Symbol\ntag = f :sym\n"
    );
}

#[test]
fn adr0019_a2_post_format_self_verification_guard_and_golem_layout_and_cst_integration() {
    let golem_src = "\
class Eq a where { eq :: a -> a -> Bool }
instance Eq Int where { eq a b = a == b }
effect State { get :: Int }
eval x = case x of { 0 -> 0; n | n > 0 -> 1 | otherwise -> -1 }
";
    let formatted = format_source("Golem.emet", golem_src).expect("golem layout formats");
    assert!(formatted.contains("class Eq a where {\n  eq :: a -> a -> Bool\n}\n"));
    assert!(formatted.contains("instance Eq Int where {\n  eq a b = a == b\n}\n"));
    assert!(formatted.contains("effect State {\n  get :: Int\n}\n"));
    assert!(formatted.contains("case x of {\n"));
    assert!(formatted.contains("\n    | n > 0 -> 1\n    | otherwise -> -1\n"));
    assert_eq!(
        format_source("Golem.emet", &formatted).expect("idempotent"),
        formatted
    );

    // CST integration: valid CstNode formats cleanly and preserves CST comments.
    let cst_src = "-- CST header\nf :: Int -> <File, Console> Int\nf x = x where { a = 1 }\n";
    let valid_cst = CstNode {
        node_type: CstElementType::Rule,
        kind: "Module".to_owned(),
        label: None,
        range: PegRange {
            start: PegPos {
                offset: 0,
                line: 1,
                column: 1,
            },
            end: PegPos {
                offset: cst_src.len(),
                line: 4,
                column: 1,
            },
        },
        children: vec![CstNode {
            node_type: CstElementType::Token,
            kind: "Comment".to_owned(),
            label: None,
            range: PegRange {
                start: PegPos {
                    offset: 0,
                    line: 1,
                    column: 1,
                },
                end: PegPos {
                    offset: 13,
                    line: 1,
                    column: 14,
                },
            },
            children: Vec::new(),
            text: Some("-- CST header".to_owned()),
        }],
        text: None,
    };
    let cst_fmt =
        format_source_with_cst("Cst.emet", cst_src, &valid_cst).expect("valid CST formats");
    assert_eq!(
        cst_fmt,
        "-- CST header\nf :: Int -> <Console, File> Int\nf x = x where {\n  a = 1\n}\n"
    );

    // Full token-leaf CST integration with non-ASCII comment and tight `::`.
    let token_src = "main :: std::Int -> Foo::Bar\nmain x = Foo::id x -- αβγ\n";
    let token_cst = CstNode {
        node_type: CstElementType::Rule,
        kind: "Module".to_owned(),
        label: None,
        range: PegRange {
            start: PegPos {
                offset: 0,
                line: 1,
                column: 1,
            },
            end: PegPos {
                offset: token_src.len(),
                line: 3,
                column: 1,
            },
        },
        children: vec![
            CstNode {
                node_type: CstElementType::Token,
                kind: "Ident".to_owned(),
                label: None,
                range: PegRange {
                    start: PegPos {
                        offset: 0,
                        line: 1,
                        column: 1,
                    },
                    end: PegPos {
                        offset: 4,
                        line: 1,
                        column: 5,
                    },
                },
                children: Vec::new(),
                text: Some("main".to_owned()),
            },
            CstNode {
                node_type: CstElementType::Token,
                kind: "Op".to_owned(),
                label: None,
                range: PegRange {
                    start: PegPos {
                        offset: 5,
                        line: 1,
                        column: 6,
                    },
                    end: PegPos {
                        offset: 7,
                        line: 1,
                        column: 8,
                    },
                },
                children: Vec::new(),
                text: Some("::".to_owned()),
            },
            CstNode {
                node_type: CstElementType::Token,
                kind: "Ident".to_owned(),
                label: None,
                range: PegRange {
                    start: PegPos {
                        offset: 8,
                        line: 1,
                        column: 9,
                    },
                    end: PegPos {
                        offset: 28,
                        line: 1,
                        column: 29,
                    },
                },
                children: Vec::new(),
                text: Some("std::Int -> Foo::Bar".to_owned()),
            },
            CstNode {
                node_type: CstElementType::Token,
                kind: "Code".to_owned(),
                label: None,
                range: PegRange {
                    start: PegPos {
                        offset: 29,
                        line: 2,
                        column: 1,
                    },
                    end: PegPos {
                        offset: 47,
                        line: 2,
                        column: 19,
                    },
                },
                children: Vec::new(),
                text: Some("main x = Foo::id x".to_owned()),
            },
            CstNode {
                node_type: CstElementType::Token,
                kind: "Comment".to_owned(),
                label: None,
                range: PegRange {
                    start: PegPos {
                        offset: 48,
                        line: 2,
                        column: 20,
                    },
                    end: PegPos {
                        offset: 57,
                        line: 2,
                        column: 27,
                    },
                },
                children: Vec::new(),
                text: Some("-- αβγ".to_owned()),
            },
        ],
        text: None,
    };
    let token_cst_fmt =
        format_source_with_cst("TokenCst.emet", token_src, &token_cst).expect("token CST formats");
    assert_eq!(token_cst_fmt, token_src);

    // CST containing CstElementType::Error must fail safely without formatting.
    let err_cst = CstNode {
        node_type: CstElementType::Error,
        kind: "ERROR".to_owned(),
        label: None,
        range: PegRange {
            start: PegPos {
                offset: 0,
                line: 1,
                column: 1,
            },
            end: PegPos {
                offset: 1,
                line: 1,
                column: 2,
            },
        },
        children: Vec::new(),
        text: None,
    };
    assert!(format_source_with_cst("ErrCst.emet", cst_src, &err_cst).is_err());
}

#[test]
fn adr0019_a3_formal_verification_models_and_formal_fmt_ci_traceability() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let adr_doc = fs::read_to_string(
        manifest_dir.join("docs/adr/0019-lossless-cst-formatter-and-layout-completion.md"),
    )
    .expect("ADR 0019 doc");
    assert!(
        adr_doc.contains("Status: accepted\n") || adr_doc.contains("Status: superseded "),
        "ADR 0019 must be accepted or superseded"
    );

    let specs_doc =
        fs::read_to_string(manifest_dir.join("docs/specifications.md")).expect("specifications.md");
    assert!(specs_doc.contains("ADR 0019"));
    assert!(
        !specs_doc.contains(
            "0019-lossless-cst-formatter-and-layout-completion.md)（`accepted-pending`）"
        )
    );

    let roadmap_doc = fs::read_to_string(manifest_dir.join("docs/roadmap.md")).expect("roadmap.md");
    assert!(
        !roadmap_doc.contains("ADR 0019"),
        "completed ADR 0019 item must be removed from docs/roadmap.md"
    );

    let formal_doc =
        fs::read_to_string(manifest_dir.join("docs/research/formal-verification-models.md"))
            .expect("formal-verification-models.md");
    assert!(formal_doc.contains("formal/Fmt.lean"));
    assert!(formal_doc.contains("src/fmt.rs"));
}
