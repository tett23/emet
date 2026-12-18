#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use emet::peg_json::{PegHsConfig, run_peg_hs_parse_cbor};

fn pinned_peg_hs_rev() -> String {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/setup-peg-hs.sh");
    let contents = fs::read_to_string(&script).expect("read scripts/setup-peg-hs.sh");
    contents
        .lines()
        .find_map(|line| line.strip_prefix("peg_hs_rev="))
        .expect("peg_hs_rev in scripts/setup-peg-hs.sh")
        .trim()
        .to_owned()
}

struct TestDir(PathBuf);

impl TestDir {
    fn new(label: &str) -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "emet-peg-hs-{label}-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir(&path).expect("test directory");
        Self(path)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn adr0062_i2_existing_prefix_is_preserved() {
    let dir = TestDir::new("existing-prefix");
    let sentinel = dir.0.join("existing");
    fs::write(&sentinel, "keep me").expect("sentinel");
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/setup-peg-hs.sh");
    let output = Command::new("sh")
        .arg(script)
        .arg(&dir.0)
        .output()
        .expect("run setup");
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("prefix already exists"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read_to_string(sentinel).expect("sentinel"), "keep me");
    assert_eq!(fs::read_dir(&dir.0).expect("prefix entries").count(), 1);
}

#[test]
fn adr0062_i2_i3_a2_pinned_peg_hs_agrees_across_three_paths() {
    let prefix = std::env::var_os("EMET_PEG_HS_PREFIX")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("PEG_HS").and_then(|p| {
                Path::new(&p)
                    .parent()
                    .and_then(|bin| bin.parent())
                    .map(Path::to_path_buf)
            })
        })
        .expect("installed prefix via EMET_PEG_HS_PREFIX or PEG_HS");
    assert_eq!(
        fs::read_to_string(prefix.join("REVISION"))
            .expect("installed revision")
            .trim_end(),
        pinned_peg_hs_rev()
    );
    assert!(prefix.join("include/peghs.h").is_file());
    assert!(prefix.join("lib/libpeghs.a").is_file());
    let cli = prefix.join("bin/peg-hs");
    let library_name = format!("libpeghs.{}", std::env::consts::DLL_EXTENSION);
    let library = prefix.join("lib/shared").join(library_name);

    let modes = [
        PegHsConfig {
            peg_hs_path: Some(cli.clone()),
            interpret: true,
            ..PegHsConfig::default()
        },
        PegHsConfig {
            peg_hs_path: Some(cli),
            ..PegHsConfig::default()
        },
        PegHsConfig {
            libpeghs_path: Some(library),
            ..PegHsConfig::default()
        },
    ];

    let dir = TestDir::new("adapter");
    let grammar = dir.0.join("Probe.hpeg");
    let input = dir.0.join("sample.txt");
    fs::write(&grammar, "%module Probe\n%entry Start\nStart <- 'a' !.\n").expect("grammar");
    for (contents, expects_errors) in [("a", false), ("x", true)] {
        fs::write(&input, contents).expect("input");
        let parse = |mode| {
            run_peg_hs_parse_cbor(&grammar, &input, mode).unwrap_or_else(|error| {
                panic!("parse {contents:?} with {mode:?}: {:?}", error.resolve())
            })
        };
        let interpreted = parse(&modes[0]);
        assert_eq!(!interpreted.errors.is_empty(), expects_errors);
        assert_eq!(
            parse(&modes[1]),
            interpreted,
            "compiled CLI for {contents:?}"
        );
        assert_eq!(
            parse(&modes[2]),
            interpreted,
            "shared library for {contents:?}"
        );
    }
}
