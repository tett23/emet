//! Emet ADR 0089: sync peg-hs to upstream HEAD (`cd37a7cb4eae498d3a05cc8a9c91c4b210ad9582`).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use emet::cst::{GRAMMAR_SOURCE, cst_to_module, cst_to_recovered_module};
use emet::diagnostic::DiagnosticBag;
use emet::peg_json::{LibPegHs, PegHsConfig, PegParseOutput, run_peg_hs_parse_cbor};

const EXPECTED_PEG_HS_REV: &str = "7b924e0cf395b12bd7a2484c07a510199daa4201";
const OLD_PEG_HS_SHORT: &str = "6643a41";

fn repo_root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn adr0089_i1_setup_script_and_docs_pin_cd37a7c() {
    let setup_script =
        fs::read_to_string(repo_root().join("scripts/setup-peg-hs.sh")).expect("read setup script");
    assert!(
        setup_script.contains(&format!("peg_hs_rev={EXPECTED_PEG_HS_REV}")),
        "scripts/setup-peg-hs.sh must pin peg_hs_rev={EXPECTED_PEG_HS_REV}"
    );

    for rel in ["docs/specifications.md", "README.md", "README.ja.md"] {
        let content = fs::read_to_string(repo_root().join(rel))
            .unwrap_or_else(|err| panic!("read {rel}: {err}"));
        assert!(
            content.contains(EXPECTED_PEG_HS_REV),
            "{rel} must reference {EXPECTED_PEG_HS_REV}"
        );
        assert!(
            !content.contains(OLD_PEG_HS_SHORT),
            "{rel} must not still reference {OLD_PEG_HS_SHORT}"
        );
    }
}

fn non_empty_env(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn check_parse_and_recovery(parse: &dyn Fn(&str) -> PegParseOutput, label: &str) {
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
}

#[test]
fn adr0089_i2_cd37a7c_parser_parses_and_recovers_emet_source() {
    let lib_path = non_empty_env("LIBPEGHS");
    let lib_dir = non_empty_env("PEGHS_LIB_DIR");
    let cli_path = non_empty_env("PEG_HS");

    if lib_path.is_none() && lib_dir.is_none() && cli_path.is_none() && !cfg!(feature = "peghs") {
        return;
    }

    if lib_path.is_some() || lib_dir.is_some() || cfg!(feature = "peghs") {
        let lib = LibPegHs::open(lib_path.as_deref()).expect("open libpeghs");
        let grammar = lib
            .load_grammar(GRAMMAR_SOURCE, None, &BTreeMap::new())
            .expect("load grammar/Emet.hpeg via libpeghs");
        check_parse_and_recovery(
            &|src| {
                grammar
                    .parse_cbor_bytes(src.as_bytes())
                    .expect("parse via libpeghs")
            },
            "libpeghs",
        );
    }

    if let Some(cli) = cli_path {
        let dir = std::env::temp_dir().join(format!("emet-adr0089-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("create temp dir");
        let grammar_path = dir.join("Emet.hpeg");
        fs::write(&grammar_path, GRAMMAR_SOURCE).expect("write Emet.hpeg");

        let config = PegHsConfig {
            peg_hs_path: Some(cli),
            interpret: true,
            ..PegHsConfig::default()
        };
        let input_path = dir.join("input.emet");
        check_parse_and_recovery(
            &|src| {
                fs::write(&input_path, src).expect("write input.emet");
                run_peg_hs_parse_cbor(&grammar_path, &input_path, &config)
                    .expect("parse via peg-hs CLI")
            },
            "peg-hs CLI",
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
