use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::compiler::{BuildConfig, EmitKind, TargetTriple, compile_package_to_artifacts};

const EXPECTED_MIMOID_REV: &str = "d38130c131dd15429cbdf39ca9406aa52bee2ac6";
const DEFAULT_HOST_STACK_BYTES: usize = 8 * 1024 * 1024;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const MACHO_PAGE_SIZE: u64 = 0x4000;

static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

fn unique_temp_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "emet_adr0126_{label}_{}_{}",
        std::process::id(),
        seq
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

fn host_target() -> TargetTriple {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        TargetTriple::Aarch64AppleDarwin
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        TargetTriple::Aarch64UnknownLinuxGnu
    } else if cfg!(all(target_os = "linux", target_env = "musl")) {
        TargetTriple::X86_64UnknownLinuxMusl
    } else if cfg!(all(target_os = "windows", target_env = "gnu")) {
        TargetTriple::X86_64PcWindowsGnu
    } else if cfg!(target_os = "windows") {
        TargetTriple::X86_64PcWindowsMsvc
    } else {
        TargetTriple::X86_64UnknownLinuxGnu
    }
}

fn write_files(dir: &Path, files: &[(&str, &str)]) {
    for (rel, body) in files {
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent dir");
        }
        fs::write(path, body).expect("write file");
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn read_u32_le(bytes: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(bytes[off..off + 4].try_into().expect("u32 slice"))
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn read_u64_le(bytes: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(bytes[off..off + 8].try_into().expect("u64 slice"))
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn cstr_name(bytes: &[u8]) -> &str {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    std::str::from_utf8(&bytes[..end]).expect("utf8 Mach-O name")
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn parse_macho_data_bounds(image: &[u8]) -> (u64, u64, u64, u64) {
    const MH_MAGIC_64: u32 = 0xfeed_facf;
    const LC_SEGMENT_64: u32 = 0x19;

    assert!(image.len() >= 32, "Mach-O image too small");
    assert_eq!(read_u32_le(image, 0), MH_MAGIC_64, "expected MH_MAGIC_64");
    let ncmds = read_u32_le(image, 16) as usize;
    let mut off = 32usize;
    for _ in 0..ncmds {
        let cmd = read_u32_le(image, off);
        let cmdsize = read_u32_le(image, off + 4) as usize;
        assert!(cmdsize >= 8 && off + cmdsize <= image.len());
        if cmd == LC_SEGMENT_64 {
            let segname = cstr_name(&image[off + 8..off + 24]);
            if segname == "__DATA" {
                let seg_vmaddr = read_u64_le(image, off + 24);
                let seg_vmsize = read_u64_le(image, off + 32);
                let nsects = read_u32_le(image, off + 64) as usize;
                let mut sect_off = off + 72;
                for _ in 0..nsects {
                    let sectname = cstr_name(&image[sect_off..sect_off + 16]);
                    if sectname == "__data" {
                        let sect_addr = read_u64_le(image, sect_off + 32);
                        let sect_size = read_u64_le(image, sect_off + 40);
                        return (seg_vmaddr, seg_vmsize, sect_addr, sect_size);
                    }
                    sect_off += 80;
                }
            }
        }
        off += cmdsize;
    }
    panic!("__DATA/__data section not found in Mach-O image");
}

#[test]
fn adr0126_i1_a1_mimoid_rev_pinned() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));

    let cargo_toml = fs::read_to_string(root.join("Cargo.toml")).expect("read Cargo.toml");
    for dep in ["mimoid =", "mimoid-hs ="] {
        let line = cargo_toml
            .lines()
            .find(|l| l.trim_start().starts_with(dep))
            .unwrap_or_else(|| panic!("Cargo.toml missing `{dep}`"));
        assert!(
            line.contains(EXPECTED_MIMOID_REV),
            "Cargo.toml `{dep}` must pin {EXPECTED_MIMOID_REV}: {line}"
        );
    }

    for lock_rel in ["Cargo.lock", "fuzz/Cargo.lock"] {
        let lock = fs::read_to_string(root.join(lock_rel))
            .unwrap_or_else(|e| panic!("read {lock_rel}: {e}"));
        let sources: Vec<&str> = lock.lines().filter(|l| l.contains("mimoid.git")).collect();
        assert!(!sources.is_empty(), "{lock_rel} must reference mimoid.git");
        for line in sources {
            assert!(
                line.contains(EXPECTED_MIMOID_REV),
                "{lock_rel} must pin {EXPECTED_MIMOID_REV}: {line}"
            );
        }
    }

    for doc_rel in ["README.md", "README.ja.md", "docs/specifications.md"] {
        let doc = fs::read_to_string(root.join(doc_rel)).expect("read doc");
        assert!(
            doc.contains(EXPECTED_MIMOID_REV),
            "{doc_rel} must mention mimoid rev {EXPECTED_MIMOID_REV}"
        );
    }

    for test_rel in [
        "tests/adr0027.rs",
        "tests/adr0038.rs",
        "tests/adr0113.rs",
        "tests/adr0116.rs",
        "tests/adr0117.rs",
        "tests/adr0119.rs",
        "tests/adr0120.rs",
        "tests/adr0121.rs",
        "tests/adr0123.rs",
        "tests/adr0124.rs",
    ] {
        let src = fs::read_to_string(root.join(test_rel)).expect("read test");
        assert!(
            src.contains(EXPECTED_MIMOID_REV),
            "{test_rel} must pin {EXPECTED_MIMOID_REV}"
        );
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn adr0126_i2_a2_macho_large_data_executes() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    let dir = unique_temp_dir("i2_a2_macho_large_data");
    let manifest = r#"
[package]
name = "adr0126_large_data"
version = "0.1.0"
"#;

    // Emit 600 distinct escaping function values so mimoid's closure table in __DATA/__data
    // (32 bytes per closure + NATIVE_DATA_SIZE) exceeds a single 16 KiB Mach-O page.
    let fn_count = 600usize;
    let mut main_src = String::new();
    let mut expected_sum = 0i64;
    for i in 0..fn_count {
        let delta = (i % 7) as i64 + 1;
        expected_sum += delta;
        main_src.push_str(&format!("f{i} :: Int -> Int\nf{i} x = x + {delta}\n\n"));
    }
    main_src.push_str("applyFn :: (Int -> Int) -> Int -> Int\napplyFn g x = g x\n\n");
    main_src.push_str("fns :: List (Int -> Int)\nfns = [");
    for i in 0..fn_count {
        if i > 0 {
            main_src.push_str(", ");
        }
        main_src.push_str(&format!("f{i}"));
    }
    main_src.push_str("]\n\n");
    main_src.push_str(
        "sumAll :: List (Int -> Int) -> Int -> Int\nsumAll xs acc = case xs of {\n  [] -> acc;\n  g : rest -> sumAll rest (acc + applyFn g 0)\n}\n\n",
    );
    main_src.push_str("pub main :: Int\nmain = sumAll fns 0\n");

    write_files(
        &dir,
        &[("emet.toml", manifest), ("src/main.emet", &main_src)],
    );

    let cfg = BuildConfig {
        target: TargetTriple::Aarch64AppleDarwin,
        emit: EmitKind::Exe,
        ..BuildConfig::default()
    };
    let art = compile_package_to_artifacts(&dir, &cfg).expect("compile large-data Mach-O");
    let (seg_vmaddr, seg_vmsize, sect_addr, sect_size) = parse_macho_data_bounds(&art.wasm);
    assert!(
        sect_size > MACHO_PAGE_SIZE,
        "expected __data > {MACHO_PAGE_SIZE} bytes to exercise multi-page __DATA, got {sect_size}"
    );
    assert_eq!(
        seg_vmsize % MACHO_PAGE_SIZE,
        0,
        "__DATA vmsize must be page-aligned: {seg_vmsize:#x}"
    );
    assert!(
        sect_addr + sect_size <= seg_vmaddr + seg_vmsize,
        "__data end ({:#x}) exceeds __DATA segment end ({:#x})",
        sect_addr + sect_size,
        seg_vmaddr + seg_vmsize
    );

    let exe_path = dir.join("large_data_exe");
    fs::write(&exe_path, &art.wasm).expect("write exe");
    let mut perms = fs::metadata(&exe_path).expect("stat exe").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&exe_path, perms).expect("chmod +x");

    let out = Command::new(&exe_path)
        .output()
        .expect("run large-data Mach-O exe");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "large-data Mach-O failed (status {:?}): {stderr}",
        out.status.code()
    );
    assert!(!stderr.contains("dyld"), "unexpected dyld error: {stderr}");
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    assert_eq!(stdout, expected_sum.to_string());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0126_i3_a3_large_module_builds_on_default_stack() {
    // Build a deep let-binding chain via mimoid's compile_mcore_binary AND
    // compile an Emet package with many functions via compile_package_to_artifacts,
    // both from a thread explicitly constrained to the default 8 MiB stack size.
    let dir = unique_temp_dir("i3_a3_default_stack");
    let manifest = r#"
[package]
name = "adr0126_large_mod"
version = "0.1.0"
"#;

    let fn_count = 600usize;
    let mut main_src = String::new();
    main_src.push_str("step0 :: Int -> Int\nstep0 x = x + 1\n\n");
    for i in 1..fn_count {
        main_src.push_str(&format!(
            "step{i} :: Int -> Int\nstep{i} x = step{} (x + 1)\n\n",
            i - 1
        ));
    }
    main_src.push_str(&format!("pub main :: Int\nmain = step{} 0\n", fn_count - 1));

    write_files(
        &dir,
        &[("emet.toml", manifest), ("src/main.emet", &main_src)],
    );

    let dir_ref = &dir;
    let (native_len, wasi_len) = std::thread::scope(|scope| {
        let handle = std::thread::Builder::new()
            .name("default-8m-caller".to_owned())
            .stack_size(DEFAULT_HOST_STACK_BYTES)
            .spawn_scoped(scope, || {
                let native_cfg = BuildConfig {
                    target: host_target(),
                    emit: EmitKind::Exe,
                    ..BuildConfig::default()
                };
                let native_art = compile_package_to_artifacts(dir_ref, &native_cfg)
                    .expect("native build on 8 MiB stack");

                let wasi_cfg = BuildConfig {
                    target: TargetTriple::Wasm32WasiP1,
                    emit: EmitKind::Auto,
                    ..BuildConfig::default()
                };
                let wasi_art = compile_package_to_artifacts(dir_ref, &wasi_cfg)
                    .expect("wasm32-wasip1 build on 8 MiB stack");
                assert!(
                    wasi_art.wasm.starts_with(b"\0asm"),
                    "wasm32-wasip1 output must start with wasm magic"
                );
                (native_art.wasm.len(), wasi_art.wasm.len())
            })
            .expect("spawn 8 MiB caller thread");
        handle
            .join()
            .expect("8 MiB caller thread must not overflow stack or panic")
    });

    assert!(native_len > 0);
    assert!(wasi_len > 0);

    // Also verify deep MCOR binary compilation via mimoid::compile_mcore_binary on an 8 MiB stack.
    let mcor_bytes = {
        use mimoid::PrimOp;
        use mimoid::frontend_ir::{
            FrontendCoreModule, FrontendExpr, FrontendFunc, FrontendValType,
            MCORE_IR_SCHEMA_VERSION,
        };
        use mimoid::mcore::InlineHint;
        use std::collections::BTreeSet;

        let depth = 3_500usize;
        let mut body = FrontendExpr::Var(format!("x{}", depth - 1));
        for i in (0..depth).rev() {
            let name = format!("x{i}");
            let value = if i == 0 {
                FrontendExpr::IntLit(0)
            } else {
                FrontendExpr::Prim {
                    op: PrimOp::Add,
                    args: vec![
                        FrontendExpr::Var(format!("x{}", i - 1)),
                        FrontendExpr::IntLit(1),
                    ],
                }
            };
            body = FrontendExpr::Let {
                name,
                value: Box::new(value),
                body: Box::new(body),
                purity: None,
            };
        }
        let module = FrontendCoreModule {
            schema_version: MCORE_IR_SCHEMA_VERSION,
            source_lang: None,
            ctors: Vec::new(),
            builtins: Vec::new(),
            host_effects: Vec::new(),
            funcs: vec![FrontendFunc {
                name: "main".to_owned(),
                is_pub: true,
                params: Vec::new(),
                param_types: Vec::new(),
                ret_type: FrontendValType::SmallInt,
                constraints: Vec::new(),
                erased_params: BTreeSet::new(),
                unique_params: BTreeSet::new(),
                assumes: Vec::new(),
                inline_hint: InlineHint::default(),
                body,
            }],
            origins: Vec::new(),
            cafs: Vec::new(),
        };
        module.to_binary_bytes()
    };

    let mcor_ref = &mcor_bytes;
    let (deep_native_len, deep_wasi_len) = std::thread::scope(|scope| {
        let handle = std::thread::Builder::new()
            .name("default-8m-mcor".to_owned())
            .stack_size(DEFAULT_HOST_STACK_BYTES)
            .spawn_scoped(scope, || {
                let native_opts = mimoid::CompileOptions {
                    target: mimoid::TargetTriple::Aarch64AppleDarwin,
                    optimize: true,
                    ..mimoid::CompileOptions::default()
                };
                let native_out = mimoid::compile_mcore_binary(mcor_ref, &native_opts)
                    .expect("deep MCOR native compile on 8 MiB stack");

                let wasi_opts = mimoid::CompileOptions {
                    target: mimoid::TargetTriple::Wasm32Wasip1,
                    optimize: true,
                    ..mimoid::CompileOptions::default()
                };
                let wasi_out = mimoid::compile_mcore_binary(mcor_ref, &wasi_opts)
                    .expect("deep MCOR wasi compile on 8 MiB stack");
                (native_out.artifact.len(), wasi_out.wasm.len())
            })
            .expect("spawn 8 MiB MCOR thread");
        handle
            .join()
            .expect("8 MiB MCOR thread must not overflow stack or panic")
    });

    assert!(deep_native_len > 0);
    assert!(deep_wasi_len > 0);

    let _ = fs::remove_dir_all(&dir);
}
