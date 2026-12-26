//! Emet ADR 0125 and 0176: the pinned peg-hs.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use emet::cst::{GRAMMAR_SOURCE, cst_to_module, cst_to_recovered_module};
use emet::diagnostic::DiagnosticBag;
use emet::peg_json::{LibPegHs, PegHsConfig, PegParseOutput, run_peg_hs_parse_cbor};

const EXPECTED_PEG_HS_REV: &str = "b4d51798e4fbe344ccf54e8e5231fa6a3d793d49";
const EXPECTED_PEG_HS_SHORT: &str = "b4d5179";
const OLD_PEG_HS_REV: &str = "758ba17ac10421e1ed44ac19466b00e566a635e8";
const OLD_PEG_HS_SHORT: &str = "758ba17";

fn repo_root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn non_empty_env(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn find_revision_file(path: &Path) -> Option<PathBuf> {
    let mut cur = path.parent();
    for _ in 0..4 {
        let dir = cur?;
        let candidate = dir.join("REVISION");
        if candidate.is_file() {
            return Some(candidate);
        }
        cur = dir.parent();
    }
    None
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "emet-adr0125-{label}-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn adr0176_i1_pinned_peg_hs_rev_matches_setup_docs_and_revision_file() {
    let setup_script =
        fs::read_to_string(repo_root().join("scripts/setup-peg-hs.sh")).expect("read setup script");
    assert!(
        setup_script.contains(&format!("peg_hs_rev={EXPECTED_PEG_HS_REV}")),
        "scripts/setup-peg-hs.sh must pin peg_hs_rev={EXPECTED_PEG_HS_REV}"
    );
    assert!(
        !setup_script.contains(OLD_PEG_HS_SHORT),
        "scripts/setup-peg-hs.sh must not reference old {OLD_PEG_HS_SHORT}"
    );

    for rel in ["docs/specifications.md", "README.md", "README.ja.md"] {
        let content = fs::read_to_string(repo_root().join(rel))
            .unwrap_or_else(|err| panic!("read {rel}: {err}"));
        assert!(
            content.contains(EXPECTED_PEG_HS_REV),
            "{rel} must reference {EXPECTED_PEG_HS_REV}"
        );
        assert!(
            !content.contains(OLD_PEG_HS_REV),
            "{rel} must not still reference {OLD_PEG_HS_REV}"
        );
        for (idx, line) in content.lines().enumerate() {
            if line.contains("0125-sync-peg-hs-758ba17.md") {
                // The previous pin is part of the ADR's historical title and filename.
                continue;
            }
            assert!(
                !line.contains(OLD_PEG_HS_SHORT),
                "{rel}:{} must not still reference {OLD_PEG_HS_SHORT}: {line}",
                idx + 1
            );
        }
    }

    for rel in ["README.md", "README.ja.md"] {
        let content = fs::read_to_string(repo_root().join(rel))
            .unwrap_or_else(|err| panic!("read {rel}: {err}"));
        assert!(
            content.contains(EXPECTED_PEG_HS_SHORT),
            "{rel} must reference short hash {EXPECTED_PEG_HS_SHORT}"
        );
    }

    for rel in ["tests/adr0089.rs", "tests/adr0096.rs"] {
        let content = fs::read_to_string(repo_root().join(rel))
            .unwrap_or_else(|err| panic!("read {rel}: {err}"));
        assert!(
            content.contains(EXPECTED_PEG_HS_REV),
            "{rel} must pin {EXPECTED_PEG_HS_REV}"
        );
    }

    for var in ["PEG_HS", "LIBPEGHS"] {
        if let Some(path) = non_empty_env(var)
            && let Some(rev_path) = find_revision_file(&path)
        {
            let actual = fs::read_to_string(&rev_path)
                .unwrap_or_else(|err| panic!("read {}: {err}", rev_path.display()));
            assert_eq!(
                actual.trim(),
                EXPECTED_PEG_HS_REV,
                "{} from {var} must record {EXPECTED_PEG_HS_REV}",
                rev_path.display()
            );
        }
    }
}

fn check_parse_and_recovery(
    parse: &dyn Fn(&str) -> PegParseOutput,
    label: &str,
) -> (PegParseOutput, PegParseOutput, PegParseOutput) {
    let empty_out = parse("");
    assert!(
        empty_out.errors.is_empty(),
        "{label}: expected no syntax errors for empty source, got {:?}",
        empty_out.errors
    );
    let mut empty_bag = DiagnosticBag::new();
    let empty_mod = cst_to_module(
        "empty.emet",
        "",
        &empty_out.cst,
        &empty_out.errors,
        &mut empty_bag,
    );
    assert!(
        empty_mod.is_some(),
        "{label}: cst_to_module should succeed for empty source: {:?}",
        empty_bag.resolve()
    );

    let valid_src = "f :: Int -> Int\nf x = x + 1\n";
    let valid_out = parse(valid_src);
    assert!(
        valid_out.errors.is_empty(),
        "{label}: expected no syntax errors for valid source, got {:?}",
        valid_out.errors
    );
    let mut valid_bag = DiagnosticBag::new();
    let valid_mod = cst_to_module(
        "valid.emet",
        valid_src,
        &valid_out.cst,
        &valid_out.errors,
        &mut valid_bag,
    );
    assert!(
        valid_mod.is_some(),
        "{label}: cst_to_module should succeed for valid source: {:?}",
        valid_bag.resolve()
    );

    let broken_src = "broken = (\nf :: Int -> Int\nf x = x + 1\n";
    let broken_out = parse(broken_src);
    assert!(
        !broken_out.errors.is_empty(),
        "{label}: expected syntax errors for broken source"
    );
    let mut broken_bag = DiagnosticBag::new();
    let recovered = cst_to_recovered_module(
        "broken.emet",
        broken_src,
        &broken_out.cst,
        &broken_out.errors,
        &mut broken_bag,
    );
    assert!(
        !recovered.decls.is_empty(),
        "{label}: expected recovered declarations after syntax error"
    );

    (empty_out, valid_out, broken_out)
}

#[test]
fn adr0125_i2_peg_hs_cli_and_libpeghs_parse_and_recover() {
    let lib_path = non_empty_env("LIBPEGHS");
    let lib_dir = non_empty_env("PEGHS_LIB_DIR");
    let cli_path = non_empty_env("PEG_HS");

    if lib_path.is_none() && lib_dir.is_none() && cli_path.is_none() && !cfg!(feature = "peghs") {
        return;
    }

    let mut lib_results = None;
    if lib_path.is_some() || lib_dir.is_some() || cfg!(feature = "peghs") {
        let lib = LibPegHs::open(lib_path.as_deref()).expect("open libpeghs");
        let grammar = lib
            .load_grammar(GRAMMAR_SOURCE, None, &BTreeMap::new())
            .expect("load grammar/Emet.hpeg via libpeghs");
        lib_results = Some(check_parse_and_recovery(
            &|src| {
                grammar
                    .parse_cbor_bytes(src.as_bytes())
                    .expect("parse via libpeghs")
            },
            "libpeghs",
        ));
    }

    let mut cli_results = None;
    if let Some(cli) = cli_path {
        let temp = TempDir::new("parse");
        let grammar_path = temp.0.join("Emet.hpeg");
        fs::write(&grammar_path, GRAMMAR_SOURCE).expect("write Emet.hpeg");

        let config = PegHsConfig {
            peg_hs_path: Some(cli),
            interpret: true,
            ..PegHsConfig::default()
        };
        let input_path = temp.0.join("input.emet");
        cli_results = Some(check_parse_and_recovery(
            &|src| {
                fs::write(&input_path, src).expect("write input.emet");
                run_peg_hs_parse_cbor(&grammar_path, &input_path, &config)
                    .expect("parse via peg-hs CLI")
            },
            "peg-hs CLI",
        ));
    }

    if let (Some((le, lv, lb)), Some((ce, cv, cb))) = (lib_results, cli_results) {
        assert_eq!(
            le.errors, ce.errors,
            "empty source errors differ between libpeghs and CLI"
        );
        assert_eq!(
            lv.errors, cv.errors,
            "valid source errors differ between libpeghs and CLI"
        );
        assert_eq!(
            lb.errors.len(),
            cb.errors.len(),
            "broken source error count differs between libpeghs and CLI"
        );
        assert_eq!(
            le.cst, ce.cst,
            "empty source CST differs between libpeghs and CLI"
        );
        assert_eq!(
            lv.cst, cv.cst,
            "valid source CST differs between libpeghs and CLI"
        );
        assert_eq!(
            lb.cst, cb.cst,
            "broken source CST differs between libpeghs and CLI"
        );
    }
}
