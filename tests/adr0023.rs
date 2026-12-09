use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::compiler::mssa::exec_ssa_program;
use emet::compiler::{
    BuildConfig, EmitKind, TargetTriple, compile_module_to_artifacts, compile_package_to_artifacts,
};
use emet::diagnostic::{DiagnosticBag, DiagnosticCode};
use emet::eval::{EvalConfig, compile_and_eval};
use emet::explain::DiagnosticRegistry;
use emet::run_cli;
use emet::syntax::parse_module;

fn unique_temp_dir(label: &str) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("emet_adr0023_{label}_{}_{id}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn run_cli_raw(args: &[&str]) -> (i32, Vec<u8>, String) {
    let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = run_cli(&owned, &mut stdout, &mut stderr);
    (code, stdout, String::from_utf8_lossy(&stderr).into_owned())
}

fn read_uleb128(bytes: &[u8], pos: &mut usize) -> u64 {
    let mut val = 0u64;
    let mut shift = 0u32;
    loop {
        let b = bytes[*pos];
        *pos += 1;
        val |= u64::from(b & 0x7F) << shift;
        if b & 0x80 == 0 {
            return val;
        }
        shift += 7;
    }
}

#[derive(Debug, Default)]
struct ParsedWasmSummary {
    types: Vec<(Vec<u8>, Vec<u8>)>,
    import_func_type_indices: Vec<u32>,
    func_type_indices: Vec<u32>,
    exports: BTreeMap<String, (u8, u32)>,
    code_bodies_count: usize,
    custom_sections: BTreeMap<String, Vec<u8>>,
}

fn parse_wasm_summary(bytes: &[u8]) -> ParsedWasmSummary {
    assert!(bytes.len() >= 8, "wasm binary too short");
    assert_eq!(
        &bytes[0..8],
        b"\0asm\x01\x00\x00\x00",
        "invalid wasm header"
    );
    let mut pos = 8usize;
    let mut summary = ParsedWasmSummary::default();
    while pos < bytes.len() {
        let sec_id = bytes[pos];
        pos += 1;
        let sec_len = usize::try_from(read_uleb128(bytes, &mut pos)).expect("section len");
        let end = pos + sec_len;
        assert!(end <= bytes.len(), "truncated wasm section");
        let payload = &bytes[pos..end];
        let mut p = 0usize;
        match sec_id {
            0 => {
                let nlen = usize::try_from(read_uleb128(payload, &mut p)).expect("custom name len");
                let name = std::str::from_utf8(&payload[p..p + nlen])
                    .expect("custom section utf8")
                    .to_owned();
                p += nlen;
                summary.custom_sections.insert(name, payload[p..].to_vec());
            }
            1 => {
                let count = usize::try_from(read_uleb128(payload, &mut p)).expect("type count");
                for _ in 0..count {
                    assert_eq!(payload[p], 0x60);
                    p += 1;
                    let plen = usize::try_from(read_uleb128(payload, &mut p)).expect("param len");
                    let params = payload[p..p + plen].to_vec();
                    p += plen;
                    let rlen = usize::try_from(read_uleb128(payload, &mut p)).expect("result len");
                    let results = payload[p..p + rlen].to_vec();
                    p += rlen;
                    summary.types.push((params, results));
                }
            }
            2 => {
                let count = usize::try_from(read_uleb128(payload, &mut p)).expect("import count");
                for _ in 0..count {
                    let mlen = usize::try_from(read_uleb128(payload, &mut p)).expect("mod len");
                    p += mlen;
                    let nlen = usize::try_from(read_uleb128(payload, &mut p)).expect("name len");
                    p += nlen;
                    let kind = payload[p];
                    p += 1;
                    match kind {
                        0x00 => {
                            let tid =
                                u32::try_from(read_uleb128(payload, &mut p)).expect("import tid");
                            summary.import_func_type_indices.push(tid);
                        }
                        0x01 => {
                            p += 1;
                            let flags = payload[p];
                            p += 1;
                            let _ = read_uleb128(payload, &mut p);
                            if flags & 0x01 != 0 {
                                let _ = read_uleb128(payload, &mut p);
                            }
                        }
                        0x02 => {
                            let flags = payload[p];
                            p += 1;
                            let _ = read_uleb128(payload, &mut p);
                            if flags & 0x01 != 0 {
                                let _ = read_uleb128(payload, &mut p);
                            }
                        }
                        0x03 => {
                            p += 2;
                        }
                        _ => {}
                    }
                }
            }
            3 => {
                let count = usize::try_from(read_uleb128(payload, &mut p)).expect("func count");
                for _ in 0..count {
                    let tid = u32::try_from(read_uleb128(payload, &mut p)).expect("type idx");
                    summary.func_type_indices.push(tid);
                }
            }
            7 => {
                let count = usize::try_from(read_uleb128(payload, &mut p)).expect("export count");
                for _ in 0..count {
                    let nlen =
                        usize::try_from(read_uleb128(payload, &mut p)).expect("export name len");
                    let name = std::str::from_utf8(&payload[p..p + nlen])
                        .expect("export name utf8")
                        .to_owned();
                    p += nlen;
                    let kind = payload[p];
                    p += 1;
                    let idx = u32::try_from(read_uleb128(payload, &mut p)).expect("export idx");
                    summary.exports.insert(name, (kind, idx));
                }
            }
            10 => {
                let count = usize::try_from(read_uleb128(payload, &mut p)).expect("code count");
                summary.code_bodies_count = count;
            }
            _ => {}
        }
        pos = end;
    }
    assert_eq!(
        summary.func_type_indices.len(),
        summary.code_bodies_count,
        "wasm function section and code section counts must match"
    );
    summary
}

fn write_sample_project(dir: &Path) {
    fs::create_dir_all(dir.join("src")).expect("create src");
    fs::write(
        dir.join("emet.toml"),
        "[package]\nname = \"wasm_pkg\"\nversion = \"0.1.0\"\n",
    )
    .expect("write emet.toml");
    fs::write(
        dir.join("src/math.emet"),
        "\
helper :: Int -> Int
helper x = x * 2

pub doublePlus :: Int -> Int
doublePlus x = helper x + 1
",
    )
    .expect("write math.emet");
    fs::write(
        dir.join("src/main.emet"),
        "\
import package::math::{doublePlus}

helper :: Int -> Int
helper x = x + 10

pub main :: Int
main = doublePlus (helper 5)
",
    )
    .expect("write main.emet");
}

#[test]
fn adr0023_i1_builtin_emet_build_lowers_multi_module_emet_toml_to_single_wasm() {
    let dir = unique_temp_dir("pkg_wasm");
    write_sample_project(&dir);

    // 1. Default `emet build` with no explicit input path from inside project root (`--emit auto`).
    let out = Command::new(env!("CARGO_BIN_EXE_emet"))
        .current_dir(&dir)
        .env_remove("MIMOID")
        .env_remove("EMETC")
        .args(["build"])
        .output()
        .expect("run emet build");
    assert!(
        out.status.success(),
        "default `emet build` in project failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stdout.is_empty());
    let default_wasm = dir.join("src/main.wasm");
    assert!(default_wasm.exists(), "expected src/main.wasm");
    let default_bytes = fs::read(&default_wasm).expect("read src/main.wasm");
    let summary = parse_wasm_summary(&default_bytes);
    assert!(summary.exports.contains_key("memory"));
    assert!(summary.exports.contains_key("main"));

    // 2. Explicit `--emit wasm -o <path>`.
    let explicit_wasm = dir.join("out.wasm");
    let main_path = dir.join("src/main.emet");
    let (code, stdout, stderr) = run_cli_raw(&[
        "build",
        main_path.to_str().expect("utf8"),
        "--emit",
        "wasm",
        "-o",
        explicit_wasm.to_str().expect("utf8"),
    ]);
    assert_eq!(code, 0, "explicit --emit wasm failed: {stderr}");
    assert!(stdout.is_empty());
    assert_eq!(fs::read(&explicit_wasm).expect("read"), default_bytes);

    // 3. Differential equivalence: mSSA VM on compiled package matches single-file evaluator.
    let artifacts = compile_package_to_artifacts(&dir, &BuildConfig::default())
        .unwrap_or_else(|e| panic!("compile_package_to_artifacts failed: {:?}", e.resolve()));
    let vm_res = exec_ssa_program(&artifacts.ssa, "main", vec![], &EvalConfig::default())
        .unwrap_or_else(|e| panic!("exec_ssa_program failed: {:?}", e.resolve()));
    let equiv_src = "\
mathHelper :: Int -> Int
mathHelper x = x * 2

doublePlus :: Int -> Int
doublePlus x = mathHelper x + 1

helper :: Int -> Int
helper x = x + 10

pub main :: Int
main = doublePlus (helper 5)
";
    let eval_res = compile_and_eval(
        "Equiv.emet",
        equiv_src,
        "main",
        vec![],
        &EvalConfig::default(),
    )
    .expect("eval equiv");
    assert_eq!(vm_res.value, eval_res.value);

    // 4. Effectful package is now compiled by integrated mimoid backend.
    let eff_dir = unique_temp_dir("pkg_wasm_effect");
    fs::create_dir_all(eff_dir.join("src")).expect("create src");
    fs::write(
        eff_dir.join("emet.toml"),
        "[package]\nname = \"eff_pkg\"\nversion = \"0.1.0\"\n",
    )
    .expect("write emet.toml");
    fs::write(
        eff_dir.join("src/main.emet"),
        "\
effect Ask {
  ask :: Unit -> Int
}

pub main :: Int
main = handle (perform ask ()) with {
  return x -> x
  ask () -> resume 42
}
",
    )
    .expect("write main.emet");
    let eff_out_path = eff_dir.join("eff.wasm");
    let (eff_code, eff_out, eff_err) = run_cli_raw(&[
        "build",
        eff_dir.join("src/main.emet").to_str().expect("utf8"),
        "--emit",
        "wasm",
        "-o",
        eff_out_path.to_str().expect("utf8"),
    ]);
    assert_eq!(eff_code, 0, "effectful build via mimoid failed: {eff_err}");
    assert!(eff_out.is_empty());
    let eff_bytes = fs::read(&eff_out_path).expect("read eff.wasm");
    assert!(eff_bytes.starts_with(b"\0asm\x01\x00\x00\x00"));

    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&eff_dir);
}

#[test]
fn adr0025_i2_adr0023_i2_builtin_emits_native_and_rejects_incompatible_wasm_emit() {
    let dir = unique_temp_dir("native_emit");
    let src_path = dir.join("App.emet");
    fs::write(&src_path, "pub main :: Int\nmain = 42\n").expect("write App.emet");

    let pkg_dir = unique_temp_dir("native_emit_pkg");
    write_sample_project(&pkg_dir);

    let native_triples = [
        "aarch64-apple-darwin",
        "aarch64-unknown-linux-gnu",
        "x86_64-unknown-linux-gnu",
        "x86_64-unknown-linux-musl",
    ];

    for triple in native_triples {
        // Explicit `--emit wasm` on native target rejects with E09009 (exit 2) without writing file.
        let explicit_wasm = dir.join(format!("explicit_{triple}_wasm.wasm"));
        let (code, stdout, stderr) = run_cli_raw(&[
            "build",
            src_path.to_str().expect("utf8"),
            "--emit",
            "wasm",
            "--target",
            triple,
            "-o",
            explicit_wasm.to_str().expect("utf8"),
        ]);
        assert_eq!(code, 2, "expected exit 2 for {triple} --emit wasm");
        assert!(stdout.is_empty());
        assert!(stderr.contains(triple) && stderr.contains("E09009"));
        assert!(!explicit_wasm.exists());

        // Built-in `auto` emits valid native executable directly via mimoid.
        let default_exe = dir.join("App");
        let _ = fs::remove_file(&default_exe);
        let (code_def, stdout_def, stderr_def) = run_cli_raw(&[
            "build",
            src_path.to_str().expect("utf8"),
            "--target",
            triple,
        ]);
        assert_eq!(code_def, 0, "native auto failed for {triple}: {stderr_def}");
        assert!(stdout_def.is_empty());
        assert!(
            default_exe.exists(),
            "must write default exe for `{triple}`"
        );

        // Package mode emits valid `.o` / `.a` directly.
        let pkg_out = pkg_dir.join(format!("pkg_{triple}.o"));
        let (pcode, pout, perr) = run_cli_raw(&[
            "build",
            pkg_dir.join("src/main.emet").to_str().expect("utf8"),
            "--target",
            triple,
            "--emit",
            "obj",
            "-o",
            pkg_out.to_str().expect("utf8"),
        ]);
        assert_eq!(pcode, 0, "pkg obj failed for {triple}: {perr}");
        assert!(pout.is_empty());
        assert!(pkg_out.exists());
    }

    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&pkg_dir);
}

#[test]
fn adr0023_i3_wasip1_flavor_differs_from_unknown_and_preserves_mcore_ir_and_mimoid() {
    let dir = unique_temp_dir("wasip1_and_compat");
    let src_path = dir.join("Main.emet");
    let src = "\
pub addOne :: Int -> Int
addOne x = x + 1

pub main :: Int
main = addOne 41
";
    fs::write(&src_path, src).expect("write Main.emet");

    let mut bag = DiagnosticBag::new();
    let module = parse_module("Main.emet", src, &mut bag).expect("parse");
    assert!(!bag.has_errors(false));

    let art_unknown = compile_module_to_artifacts(
        "Main.emet",
        src,
        &module,
        &BuildConfig {
            target: TargetTriple::Wasm32UnknownUnknown,
            ..BuildConfig::default()
        },
    )
    .expect("wasm32-unknown-unknown");
    let art_wasip1 = compile_module_to_artifacts(
        "Main.emet",
        src,
        &module,
        &BuildConfig {
            target: TargetTriple::Wasm32WasiP1,
            ..BuildConfig::default()
        },
    )
    .expect("wasm32-wasip1");

    assert_ne!(
        art_unknown.wasm, art_wasip1.wasm,
        "UnknownUnknown and WasiP1 must emit distinct Wasm binaries"
    );

    let sum_unknown = parse_wasm_summary(&art_unknown.wasm);
    assert!(sum_unknown.exports.contains_key("memory"));
    assert!(sum_unknown.exports.contains_key("main"));
    assert!(!sum_unknown.exports.contains_key("_start"));
    assert!(sum_unknown.custom_sections.contains_key("mimoid.abi.v1"));

    let sum_wasip1 = parse_wasm_summary(&art_wasip1.wasm);
    assert!(sum_wasip1.exports.contains_key("memory"));
    assert!(sum_wasip1.exports.contains_key("main"));
    let &(start_kind, start_idx) = sum_wasip1
        .exports
        .get("_start")
        .expect("WasiP1 must export _start when main exists");
    assert_eq!(start_kind, 0x00);
    let local_idx = (start_idx as usize)
        .checked_sub(sum_wasip1.import_func_type_indices.len())
        .expect("_start must be a defined local function");
    let start_tid = sum_wasip1.func_type_indices[local_idx];
    assert_eq!(
        sum_wasip1.types[start_tid as usize],
        (Vec::new(), Vec::new()),
        "_start must have WASI type () -> ()"
    );
    assert!(
        !sum_wasip1.import_func_type_indices.is_empty(),
        "WasiP1 Auto/Exe must import WASI functions"
    );

    // Library module without `main` builds cleanly without `_start`.
    let lib_src = "pub double :: Int -> Int\ndouble x = x + x\n";
    let mut lib_bag = DiagnosticBag::new();
    let lib_mod = parse_module("Lib.emet", lib_src, &mut lib_bag).expect("parse lib");
    let lib_unk = compile_module_to_artifacts(
        "Lib.emet",
        lib_src,
        &lib_mod,
        &BuildConfig {
            target: TargetTriple::Wasm32UnknownUnknown,
            emit: EmitKind::StaticLib,
            ..BuildConfig::default()
        },
    )
    .expect("lib unknown");
    let lib_wasi = compile_module_to_artifacts(
        "Lib.emet",
        lib_src,
        &lib_mod,
        &BuildConfig {
            target: TargetTriple::Wasm32WasiP1,
            emit: EmitKind::StaticLib,
            ..BuildConfig::default()
        },
    )
    .expect("lib wasip1");
    assert!(
        parse_wasm_summary(&lib_unk.wasm)
            .exports
            .contains_key("double")
    );
    let lib_wasi_sum = parse_wasm_summary(&lib_wasi.wasm);
    assert!(!lib_wasi_sum.exports.contains_key("_start"));

    // CLI `--emit mcore-ir` works across all 7 target triples.
    let all_triples = [
        "wasm32-unknown-unknown",
        "wasm32-wasip1",
        "wasm32-wasip2",
        "aarch64-apple-darwin",
        "aarch64-unknown-linux-gnu",
        "x86_64-unknown-linux-gnu",
        "x86_64-unknown-linux-musl",
    ];
    for triple in all_triples {
        let out_mcore = dir.join(format!("{triple}.mcore"));
        let (code, stdout, stderr) = run_cli_raw(&[
            "build",
            src_path.to_str().expect("utf8"),
            "--emit",
            "mcore-ir",
            "--target",
            triple,
            "-o",
            out_mcore.to_str().expect("utf8"),
        ]);
        assert_eq!(code, 0, "--emit mcore-ir failed for {triple}: {stderr}");
        assert!(stdout.is_empty());
        let bytes = fs::read(&out_mcore).expect("read mcore");
        assert_eq!(&bytes[0..4], b"MCOR");
    }

    // `--mimoid` and `--emetc` paths stay intact for native & wasip2 triples.
    let fake_mimoid = dir.join("mimoid");
    let mimoid_out = dir.join("mimoid_out.o");
    fs::write(
        &fake_mimoid,
        format!(
            "#!/bin/sh\ncat > /dev/null\nprintf 'OBJ' > \"{}\"\n",
            mimoid_out.display()
        ),
    )
    .expect("write fake mimoid");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&fake_mimoid, fs::Permissions::from_mode(0o755)).expect("chmod mimoid");
    }
    for triple in [
        "aarch64-apple-darwin",
        "x86_64-unknown-linux-musl",
        "wasm32-wasip2",
    ] {
        let _ = fs::remove_file(&mimoid_out);
        let (code, _, stderr) = run_cli_raw(&[
            "build",
            src_path.to_str().expect("utf8"),
            "--mimoid",
            fake_mimoid.to_str().expect("utf8"),
            "--target",
            triple,
            "-o",
            mimoid_out.to_str().expect("utf8"),
        ]);
        assert_eq!(code, 0, "--mimoid failed for {triple}: {stderr}");
        assert_eq!(fs::read(&mimoid_out).expect("read out"), b"OBJ");
    }

    // `--emetc` path stays intact for native & wasip2 triples.
    let fake_emetc = dir.join("emetc");
    let emetc_out = dir.join("emetc_out.o");
    fs::write(
        &fake_emetc,
        format!("#!/bin/sh\nprintf 'EMETC' > \"{}\"\n", emetc_out.display()),
    )
    .expect("write fake emetc");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&fake_emetc, fs::Permissions::from_mode(0o755)).expect("chmod emetc");
    }
    for triple in ["aarch64-apple-darwin", "wasm32-wasip2"] {
        let _ = fs::remove_file(&emetc_out);
        let (code, _, stderr) = run_cli_raw(&[
            "build",
            src_path.to_str().expect("utf8"),
            "--emetc",
            fake_emetc.to_str().expect("utf8"),
            "--target",
            triple,
            "-o",
            emetc_out.to_str().expect("utf8"),
        ]);
        assert_eq!(code, 0, "--emetc failed for {triple}: {stderr}");
        assert_eq!(fs::read(&emetc_out).expect("read out"), b"EMETC");
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0023_a1_multi_module_builtin_wasm_flags_dump_mcore_dump_mssa_stats_no_opt_no_tail_call() {
    let dir = unique_temp_dir("pkg_flags");
    fs::create_dir_all(dir.join("src")).expect("create src");
    fs::write(
        dir.join("emet.toml"),
        "[package]\nname = \"pkg_flags\"\nversion = \"0.1.0\"\n",
    )
    .expect("write emet.toml");
    fs::write(
        dir.join("src/rec.emet"),
        "\
pub sumTo :: Int -> Int -> Int
sumTo 0 acc = acc
sumTo n acc = sumTo (n - 1) (acc + n)
",
    )
    .expect("write rec.emet");
    fs::write(
        dir.join("src/main.emet"),
        "\
import package::rec::{sumTo}

pub main :: Int
main = sumTo 10 0
",
    )
    .expect("write main.emet");

    let main_path = dir.join("src/main.emet");
    let (code_opt, out_opt, err_opt) = run_cli_raw(&[
        "build",
        main_path.to_str().expect("utf8"),
        "--emit",
        "wasm",
        "--target",
        "wasm32-wasip1",
        "--dump-mcore",
        "--dump-mssa",
        "--stats",
        "-o",
        "-",
    ]);
    assert_eq!(code_opt, 0, "stderr: {err_opt}");
    assert!(out_opt.starts_with(b"\0asm\x01\x00\x00\x00"));
    assert!(err_opt.contains("mCore"));
    assert!(err_opt.contains("mSSA"));
    assert!(err_opt.contains("stats:"));
    let sum = parse_wasm_summary(&out_opt);
    assert!(sum.exports.contains_key("_start"));

    let (code_noopt, out_noopt, err_noopt) = run_cli_raw(&[
        "build",
        main_path.to_str().expect("utf8"),
        "--emit",
        "wasm",
        "--no-opt",
        "--no-tail-call",
        "--stats",
        "-o",
        "-",
    ]);
    assert_eq!(code_noopt, 0, "stderr: {err_noopt}");
    assert!(out_noopt.starts_with(b"\0asm\x01\x00\x00\x00"));
    assert!(err_noopt.contains("stats:"), "stderr: {err_noopt}");
    assert_ne!(out_opt, out_noopt);

    // Visibility violation (E03002) returns exit 1 on built-in `--emit wasm`.
    let vis_dir = unique_temp_dir("pkg_wasm_vis");
    fs::create_dir_all(vis_dir.join("src")).expect("create src");
    fs::write(
        vis_dir.join("emet.toml"),
        "[package]\nname = \"pkg_vis\"\nversion = \"0.1.0\"\n",
    )
    .expect("write emet.toml");
    fs::write(
        vis_dir.join("src/secret.emet"),
        "hidden :: Int\nhidden = 1\n",
    )
    .expect("secret");
    fs::write(
        vis_dir.join("src/main.emet"),
        "import package::secret::{hidden}\npub main :: Int\nmain = hidden\n",
    )
    .expect("main");
    let (vcode, vout, verr) = run_cli_raw(&[
        "build",
        vis_dir.join("src/main.emet").to_str().expect("utf8"),
        "--emit",
        "wasm",
    ]);
    assert_eq!(vcode, 1);
    assert!(vout.is_empty());
    assert!(verr.contains("E03002"), "stderr: {verr}");

    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&vis_dir);
}

#[test]
fn adr0025_i2_adr0023_a2_builtin_wasip2_component_and_library_boundaries() {
    let dir = unique_temp_dir("wasip2_component");
    let src_path = dir.join("App.emet");
    let src = "pub main :: Int\nmain = 7\n";
    fs::write(&src_path, src).expect("write App.emet");
    let out_wasm = dir.join("App.wasm");

    for emit in ["auto", "wasm", "exe", "obj"] {
        let _ = fs::remove_file(&out_wasm);
        let (code, stdout, stderr) = run_cli_raw(&[
            "build",
            src_path.to_str().expect("utf8"),
            "--emit",
            emit,
            "--target",
            "wasm32-wasip2",
            "-o",
            out_wasm.to_str().expect("utf8"),
        ]);
        assert_eq!(
            code, 0,
            "expected exit 0 for wasm32-wasip2 --emit {emit}: {stderr}"
        );
        assert!(stdout.is_empty());
        let bytes = fs::read(&out_wasm).expect("read wasip2 output");
        assert!(bytes.starts_with(b"\0asm"));
    }

    for emit in ["staticlib", "sharedlib"] {
        let rejected_out = dir.join(format!("rejected_{emit}.wasm"));
        let (code, stdout, stderr) = run_cli_raw(&[
            "build",
            src_path.to_str().expect("utf8"),
            "--emit",
            emit,
            "--target",
            "wasm32-wasip2",
            "-o",
            rejected_out.to_str().expect("utf8"),
        ]);
        assert_eq!(code, 2, "expected exit 2 for wasm32-wasip2 --emit {emit}");
        assert!(stdout.is_empty());
        assert!(stderr.contains("wasm32-wasip2") && stderr.contains("E09009"));
        assert!(!rejected_out.exists());
    }

    let mut bag = DiagnosticBag::new();
    let module = parse_module("App.emet", src, &mut bag).expect("parse");
    let valid_art = compile_module_to_artifacts("App.emet", src, &module, &BuildConfig::default())
        .expect("compile default");
    assert!(valid_art.wasm.starts_with(b"\0asm"));

    let native_art = compile_module_to_artifacts(
        "App.emet",
        src,
        &module,
        &BuildConfig {
            target: TargetTriple::Aarch64AppleDarwin,
            ..BuildConfig::default()
        },
    )
    .expect("native target now compiles directly via mimoid");
    assert!(!native_art.wasm.is_empty());

    let registry = DiagnosticRegistry::builtin();
    let err_wasm_on_native = compile_module_to_artifacts(
        "App.emet",
        src,
        &module,
        &BuildConfig {
            target: TargetTriple::Aarch64AppleDarwin,
            emit: EmitKind::Wasm,
            ..BuildConfig::default()
        },
    )
    .expect_err("`--emit wasm` on native target must error");
    let nat_code = err_wasm_on_native
        .resolve()
        .first()
        .expect("diagnostic")
        .code();
    assert_eq!(nat_code, DiagnosticCode::from_static("E09009"));
    assert!(registry.get(nat_code).is_some());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0023_a3_docs_status_and_roadmap_and_specifications_updated() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let adr_doc = fs::read_to_string(
        manifest_dir.join("docs/adr/0023-builtin-package-wasm-build-and-target-boundaries.md"),
    )
    .expect("ADR 0023");
    assert!(
        adr_doc.contains("Status: accepted\n") || adr_doc.contains("Status: superseded "),
        "ADR 0023 must be accepted or superseded"
    );

    let roadmap_doc = fs::read_to_string(manifest_dir.join("docs/roadmap.md")).expect("roadmap.md");
    assert!(
        !roadmap_doc.contains("ADR 0023"),
        "completed ADR 0023 must be removed from docs/roadmap.md"
    );

    let specs_doc =
        fs::read_to_string(manifest_dir.join("docs/specifications.md")).expect("specifications.md");
    assert!(
        specs_doc
            .contains("0023-builtin-package-wasm-build-and-target-boundaries.md)（`accepted`）")
            || specs_doc.contains(
                "0023-builtin-package-wasm-build-and-target-boundaries.md)（`superseded`）"
            ),
        "docs/specifications.md must mark ADR 0023 as accepted"
    );
    assert!(specs_doc.contains("wasm32-wasip1"));
    assert!(specs_doc.contains("wasm32-wasip2"));
}
