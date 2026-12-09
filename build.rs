use std::path::{Path, PathBuf};

fn find_lib_dir(base: &Path, candidates: &[&str], filename: &str) -> Option<PathBuf> {
    for rel in candidates {
        let dir = if rel.is_empty() {
            base.to_path_buf()
        } else {
            base.join(rel)
        };
        if dir.join(filename).is_file() {
            return Some(dir);
        }
    }
    None
}

fn main() {
    if std::env::var_os("CARGO_FEATURE_PEGHS").is_none() {
        return;
    }

    println!("cargo:rerun-if-env-changed=CARGO_FEATURE_PEGHS");
    println!("cargo:rerun-if-env-changed=PEGHS_LIB_DIR");
    println!("cargo:rerun-if-env-changed=PEGHS_STATIC");

    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let target_arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();

    if target_env == "musl"
        || target_arch == "wasm32"
        || !matches!(target_os.as_str(), "macos" | "linux")
    {
        eprintln!(
            "error: feature `peghs` is not supported for target_os=`{target_os}` target_arch=`{target_arch}` target_env=`{target_env}` (musl, wasm32, and non-macOS/non-glibc-Linux targets are rejected)"
        );
        std::process::exit(1);
    }

    let raw_dir = match std::env::var("PEGHS_LIB_DIR") {
        Ok(val) if !val.trim().is_empty() => PathBuf::from(val),
        _ => {
            eprintln!("error: `PEGHS_LIB_DIR` must be set when building with `--features peghs`");
            std::process::exit(1);
        }
    };

    let is_static = matches!(std::env::var("PEGHS_STATIC").as_deref(), Ok("1"));
    if is_static {
        let static_dir = find_lib_dir(&raw_dir, &["", "lib"], "libpeghs.a").unwrap_or_else(|| {
            eprintln!(
                "error: could not find `libpeghs.a` under `PEGHS_LIB_DIR` (`{}`)",
                raw_dir.display()
            );
            std::process::exit(1);
        });
        println!("cargo:rustc-link-search=native={}", static_dir.display());
        println!("cargo:rustc-link-lib=static=peghs");
        match target_os.as_str() {
            "macos" => {
                println!("cargo:rustc-link-lib=iconv");
                println!("cargo:rustc-link-lib=ffi");
            }
            "linux" => {
                println!("cargo:rustc-link-lib=gmp");
                println!("cargo:rustc-link-lib=ffi");
                println!("cargo:rustc-link-lib=m");
                println!("cargo:rustc-link-lib=rt");
                println!("cargo:rustc-link-lib=dl");
                println!("cargo:rustc-link-lib=pthread");
                println!("cargo:rustc-link-arg=-no-pie");
            }
            _ => unreachable!(),
        }
    } else {
        let shared_name = if target_os == "macos" {
            "libpeghs.dylib"
        } else {
            "libpeghs.so"
        };
        let shared_dir = find_lib_dir(&raw_dir, &["", "shared", "lib/shared", "lib"], shared_name)
            .unwrap_or_else(|| {
                eprintln!(
                    "error: could not find `{shared_name}` under `PEGHS_LIB_DIR` (`{}`)",
                    raw_dir.display()
                );
                std::process::exit(1);
            });
        println!("cargo:rustc-link-search=native={}", shared_dir.display());
        println!("cargo:rustc-link-lib=dylib=peghs");
        println!("cargo:rustc-link-arg=-Wl,-rpath,{}", shared_dir.display());
    }
}
