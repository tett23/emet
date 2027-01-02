#[path = "support/native_exe.rs"]
mod native_exe;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::compiler::{BuildConfig, EmitKind, TargetTriple, compile_package_to_artifacts};
use emet::haskell_import::{
    collect_haskell_dep_sources, compile_haskell_deps_and_std, validate_haskell_safe_sugar_source,
};
use emet::typesys::check_project_dir;
use emet::vfs::OsSourceProvider;

static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

fn unique_temp_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "emet_adr0115_{label}_{}_{}",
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

fn write_project(dir: &Path, emet_toml: &str, main_emet: &str, hs_files: &[(&str, &str)]) {
    fs::create_dir_all(dir.join("src")).expect("create src/");
    fs::write(dir.join("emet.toml"), emet_toml).expect("write emet.toml");
    fs::write(dir.join("src/main.emet"), main_emet).expect("write src/main.emet");
    for (rel, body) in hs_files {
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create hs parent dir");
        }
        fs::write(path, body).expect("write hs file");
    }
}

fn run_native_exe_stdout(dir: &Path) -> String {
    let cfg = BuildConfig {
        target: host_target(),
        emit: EmitKind::Exe,
        ..BuildConfig::default()
    };
    let art = compile_package_to_artifacts(dir, &cfg).expect("compile native exe");
    let exe_path = dir.join("out_exe");
    fs::write(&exe_path, &art.wasm).expect("write exe");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&exe_path).expect("stat exe").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&exe_path, perms).expect("chmod +x");
    }
    let out = native_exe::output(&mut Command::new(&exe_path)).expect("run native exe");
    assert!(
        out.status.success(),
        "native exe failed (status {:?}): {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[test]
fn adr0115_i1_accept_unboxed_and_rankn_extensions() {
    let valid_sources = [
        "{-# LANGUAGE MagicHash #-}\nmodule M where\nx :: Int\nx = 1\n",
        "{-# LANGUAGE UnboxedTuples #-}\nmodule M where\nx :: Int\nx = 1\n",
        "{-# LANGUAGE UnboxedSums #-}\nmodule M where\nx :: Int\nx = 1\n",
        "{-# LANGUAGE RankNTypes #-}\nmodule M where\nx :: Int\nx = 1\n",
        "{-# LANGUAGE OverloadedStrings, LambdaCase, MagicHash, RankNTypes, UnboxedSums, UnboxedTuples #-}\nmodule M where\nx :: Int\nx = 1\n",
    ];
    for src in valid_sources {
        assert!(
            validate_haskell_safe_sugar_source(src, "M.hs").is_ok(),
            "expected extension source to pass validation: {src}"
        );
    }

    let rejected_sources = [
        ("CPP", "{-# LANGUAGE CPP #-}\nmodule M where\nx = 1\n"),
        (
            "ForeignFunctionInterface",
            "{-# LANGUAGE ForeignFunctionInterface #-}\nmodule M where\nx = 1\n",
        ),
        (
            "StaticPointers",
            "{-# LANGUAGE StaticPointers #-}\nmodule M where\nx = 1\n",
        ),
        (
            "TypeFamilies",
            "{-# LANGUAGE TypeFamilies #-}\nmodule M where\nx = 1\n",
        ),
        (
            "foreign import",
            "module M where\nforeign import ccall \"c_fn\" cFn :: Int -> Int\n",
        ),
    ];
    for (label, src) in rejected_sources {
        let err = validate_haskell_safe_sugar_source(src, "M.hs")
            .expect_err(&format!("{label} must still be rejected"));
        let bag = emet::diagnostic::DiagnosticBag::new().with(*err);
        assert!(
            bag.resolve().iter().any(|d| d.code().as_str() == "E03006"),
            "{label} should report E03006, got: {:#?}",
            bag.resolve()
        );
    }
}

#[test]
fn adr0115_i2_skip_wrapper_and_allow_unreferenced_ineligible_exports() {
    let dir = unique_temp_dir("i2_skip_wrapper");
    let hs_src = r#"{-# LANGUAGE MagicHash, UnboxedTuples, UnboxedSums, RankNTypes #-}
module MixedMod
  ( pureAdd
  , unboxedInc
  , stateHelper
  , utupleHelper
  , rank2Helper
  , ioAction
  , Ctx (..)
  ) where

import GHC.Exts (Int (..), Int#, State#, (+#))
import System.IO (Handle)

data Ctx s = Ctx Int# (State# s)

pureAdd :: Int -> Int -> Int
pureAdd a b = a + b

unboxedInc :: Int# -> Int#
unboxedInc n# = n# +# 1#

stateHelper :: State# s -> (# State# s, Int #)
stateHelper s = (# s, 7 #)

utupleHelper :: Int -> (# Int, Int #)
utupleHelper x = (# x, x + 1 #)

rank2Helper :: (forall a. a -> a) -> Int -> Int
rank2Helper f x = f x

ioAction :: Handle -> IO ()
ioAction _ = pure ()
"#;

    let manifest = r#"
[package]
name = "mixed_app"
version = "0.1.0"

[dependencies]
mixed = { path = "hs", lang = "haskell" }
"#;
    let main_all = r#"
import std::Haskell
import mixed::*

pub main :: Int
main = Haskell.toInt (pureAdd (Haskell.fromInt 19) (Haskell.fromInt 23))
"#;

    write_project(&dir, manifest, main_all, &[("hs/MixedMod.hs", hs_src)]);

    let res = check_project_dir(&dir);
    assert!(
        !res.has_errors(false),
        "expected unreferenced ineligible exports to be skipped cleanly, got: {:#?}",
        res.resolve()
    );

    let provider = OsSourceProvider::new();
    let collected = collect_haskell_dep_sources(&dir, "mixed", "hs", &provider, &BTreeMap::new())
        .expect("collect sources");
    let mut deps = BTreeMap::new();
    deps.insert("mixed".to_owned(), collected);
    let bundle = compile_haskell_deps_and_std(&deps, &BTreeSet::new(), &[])
        .expect("compile mixed Haskell bundle");
    let dep = bundle.deps.get("mixed").expect("mixed dep");

    assert!(
        dep.exports.iter().any(|e| e.name == "pureAdd"),
        "pureAdd must remain exported"
    );
    for ineligible in [
        "unboxedInc",
        "stateHelper",
        "utupleHelper",
        "rank2Helper",
        "ioAction",
    ] {
        assert!(
            dep.ineligible_exports.contains_key(ineligible),
            "expected `{ineligible}` in ineligible_exports, got: {:?}",
            dep.ineligible_exports
        );
        assert!(
            !dep.exports.iter().any(|e| e.name == ineligible),
            "`{ineligible}` must not appear in boundary exports"
        );
        let wrap_sym = format!("__hs_wrap__mixed__{ineligible}");
        assert!(
            !dep.core.funcs.iter().any(|f| f.name == wrap_sym),
            "wrapper `{wrap_sym}` must not be generated"
        );
    }
    assert!(
        !dep.data_types.iter().any(|d| d.name == "Ctx"),
        "ineligible data type `Ctx` must be excluded from data_types"
    );

    let native_out = run_native_exe_stdout(&dir);
    assert_eq!(native_out, "42");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0115_i3_reject_explicit_reference_to_ineligible_export() {
    let hs_src = r#"{-# LANGUAGE MagicHash, UnboxedTuples, RankNTypes #-}
module BadRefMod
  ( pureFn
  , unboxedFn
  , ioFn
  , rank2Fn
  ) where

import GHC.Exts (Int (..), Int#, (+#))

pureFn :: Int -> Int
pureFn x = x + 1

unboxedFn :: Int# -> Int#
unboxedFn n# = n# +# 1#

ioFn :: Int -> IO ()
ioFn _ = pure ()

rank2Fn :: (forall a. a -> a) -> Int -> Int
rank2Fn f x = f x
"#;
    let manifest = r#"
[package]
name = "bad_ref_app"
version = "0.1.0"

[dependencies]
dep = { path = "hs", lang = "haskell" }
"#;

    let cases = [
        (
            "named_unboxed",
            "import dep::{unboxedFn}\n\npub main :: Int\nmain = 0\n",
        ),
        (
            "named_io",
            "import dep::{ioFn}\n\npub main :: Int\nmain = 0\n",
        ),
        (
            "qualified_lower",
            "import dep\n\npub main :: Int\nmain = 0\n  where {\n    unused = dep.ioFn 1\n  }\n",
        ),
        (
            "qualified_upper",
            "import dep\n\npub main :: Int\nmain = 0\n  where {\n    unused = BadRefMod.rank2Fn (\\x -> x) 1\n  }\n",
        ),
    ];

    for (label, main_src) in cases {
        let dir = unique_temp_dir(&format!("i3_{label}"));
        write_project(&dir, manifest, main_src, &[("hs/BadRefMod.hs", hs_src)]);
        let res = check_project_dir(&dir);
        let diags = res.resolve();
        assert!(
            diags.iter().any(|d| d.code().as_str() == "E03006"),
            "{label}: expected E03006 diagnostic, got: {:#?}",
            diags
        );
        let _ = fs::remove_dir_all(&dir);
    }
}

#[test]
fn adr0115_i4_haskell_internal_unboxed_call_via_pure_boundary() {
    let dir = unique_temp_dir("i4_internal_unboxed");
    let mod_a = r#"{-# LANGUAGE MagicHash, UnboxedTuples #-}
module ModA (computePure) where

import GHC.Exts (Int (..))
import ModB (fastPairSum#, fastLoop#)

computePure :: Int -> Int -> Int
computePure (I# a#) (I# b#) =
  case fastPairSum# a# b# of
    (# s#, diff# #) -> case fastLoop# s# diff# of
      r# -> I# r#
"#;
    let mod_b = r#"{-# LANGUAGE MagicHash, UnboxedTuples #-}
module ModB (fastPairSum#, fastLoop#) where

import GHC.Exts (Int#, (+#), (-#))

fastPairSum# :: Int# -> Int# -> (# Int#, Int# #)
fastPairSum# x# y# = (# x# +# y#, x# -# y# #)

fastLoop# :: Int# -> Int# -> Int#
fastLoop# a# b# = a# +# b#
"#;

    let manifest = r#"
[package]
name = "internal_unboxed_app"
version = "0.1.0"

[dependencies]
hs_calc = { path = "hs", lang = "haskell" }
"#;
    let main_src = r#"
import std::Haskell
import hs_calc::{computePure}

pub main :: Int
main = Haskell.toInt (computePure (Haskell.fromInt 25) (Haskell.fromInt 4))
"#;

    write_project(
        &dir,
        manifest,
        main_src,
        &[("hs/ModA.hs", mod_a), ("hs/ModB.hs", mod_b)],
    );

    let res = check_project_dir(&dir);
    assert!(
        !res.has_errors(false),
        "check_project_dir failed: {:#?}",
        res.resolve()
    );
    let native_out = run_native_exe_stdout(&dir);
    assert_eq!(native_out, "50");
    let _ = fs::remove_dir_all(&dir);
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("create dst dir");
    for entry in fs::read_dir(src).expect("read src dir") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        let target = dst.join(entry.file_name());
        if path.is_dir() {
            copy_dir_recursive(&path, &target);
        } else {
            fs::copy(&path, &target).expect("copy file");
        }
    }
}

#[test]
fn adr0115_a2_unmodified_peg_runtime_check_and_run() {
    let peg_runtime_pkg =
        Path::new("/Users/tett23/repositories/src/github.com/tett23/peg-hs/packages/peg-runtime");
    if peg_runtime_pkg.join("src").is_dir() {
        let dir = unique_temp_dir("a2_peg_runtime_real");
        let dst_pkg = dir.join("peg-runtime");
        fs::create_dir_all(&dst_pkg).expect("create peg-runtime dir");
        fs::copy(
            peg_runtime_pkg.join("peg-runtime.cabal"),
            dst_pkg.join("peg-runtime.cabal"),
        )
        .expect("copy peg-runtime.cabal");
        copy_dir_recursive(&peg_runtime_pkg.join("src"), &dst_pkg.join("src"));

        let manifest = r#"
[package]
name = "peg_rt_consumer"
version = "0.1.0"

[dependencies]
peg_rt = { path = "peg-runtime/src", lang = "haskell" }
"#;
        // Exercises both Peg.Runtime.Entry.parseCborCst and
        // Peg.Runtime.Cbor.Direct.renderParseResultCbor against unmodified peg-runtime.
        let main_src = r#"
import std::Haskell
import std::Data::ByteString
import std::Data::Text
import peg_rt
import peg_rt::Syntax::{SyntaxKind, SyntaxNode, syntaxRoot}
import peg_rt::Internal::{SyntaxError}

type HsText = hs::Data::Text::Text

noErrors :: hs::Prelude::List SyntaxError
noErrors = Haskell.fromList []

kindName :: SyntaxKind -> HsText
kindName _ = Haskell.fromText (Text.pack "root")

miniRoot :: HsText -> SyntaxNode
miniRoot txt = syntaxRoot txt (SyntaxKind (Haskell.fromInt 0)) (Haskell.fromList [])

miniParser :: HsText -> hs::Prelude::Tuple2 SyntaxNode (hs::Prelude::List SyntaxError)
miniParser txt = Haskell.fromPair (miniRoot txt, noErrors)

pub main :: Int
main = ok ? ByteString.length directBytes : 0
  where {
    root = miniRoot (Haskell.fromText (Text.pack "hello"))
    directBytes = Haskell.toByteString (Peg.Runtime.Cbor.Direct.renderParseResultCbor (Haskell.fromFun kindName) root noErrors (Haskell.fromMaybe Nothing))
    entryRes = Peg.Runtime.Entry.parseCborCst (Haskell.fromFun miniParser) (Haskell.fromFun kindName) (Haskell.fromByteString (ByteString.pack [104, 101, 108, 108, 111]))
    ok = case Haskell.toPair entryRes of {
      (code, entryBytes) -> Haskell.toInt code == 0 && Haskell.toByteString entryBytes == directBytes
    }
  }
"#;
        write_project(&dir, manifest, main_src, &[]);

        let res = check_project_dir(&dir);
        assert!(
            !res.has_errors(false),
            "check_project_dir on unmodified peg-runtime failed: {:#?}",
            res.resolve()
        );

        let native_out = run_native_exe_stdout(&dir);
        let len: usize = native_out.parse().expect("numeric CBOR length output");
        assert!(len > 20, "expected non-empty CBOR payload, got {len}");

        // Explicitly referencing `Peg.Runtime.Cbor.Direct.hPutCbor` must trigger E03006.
        let bad_main = r#"
import peg_rt

pub main :: Int
main = 0
  where {
    unused = Peg.Runtime.Cbor.Direct.hPutCbor
  }
"#;
        fs::write(dir.join("src/main.emet"), bad_main).expect("write bad main.emet");
        let bad_res = check_project_dir(&dir);
        assert!(
            bad_res
                .resolve()
                .iter()
                .any(|d| d.code().as_str() == "E03006"),
            "explicit reference to Peg.Runtime.Cbor.Direct.hPutCbor must fail with E03006, got: {:#?}",
            bad_res.resolve()
        );
        let _ = fs::remove_dir_all(&dir);
    } else {
        // Fallback synthetic peg-runtime structure for CI environments without ../peg-hs.
        let dir = unique_temp_dir("a2_peg_runtime_fallback");
        let cabal = r#"
cabal-version: 3.0
name: peg-runtime
version: 0.1.0.0
library
  hs-source-dirs: src
  default-language: GHC2021
"#;
        let internal_hs = r#"{-# LANGUAGE OverloadedStrings, LambdaCase, MagicHash, RankNTypes, UnboxedSums, UnboxedTuples #-}
module Peg.Runtime.Internal (Pos (..), SyntaxError (..), enterWindow#) where

import GHC.Exts (Int (..), Int#, (+#))

data Pos = Pos !Int !Int !Int
data SyntaxError = SyntaxError !Int
enterWindow# :: Int# -> Int#
enterWindow# n# = n# +# 1#
"#;
        let direct_hs = r#"{-# LANGUAGE BangPatterns, LambdaCase, MagicHash, OverloadedStrings, UnboxedTuples #-}
module Peg.Runtime.Cbor.Direct (hPutCbor, renderParseResultCbor) where

import qualified Data.ByteString as BS
import qualified Data.ByteString.Internal as BSI
import System.IO (Handle)
import Peg.Runtime.Internal (Pos (..), SyntaxError (..))

hPutCbor :: Handle -> Pos -> IO ()
hPutCbor _ _ = pure ()

renderParseResultCbor :: (Int -> Int) -> Pos -> [SyntaxError] -> BS.ByteString
renderParseResultCbor f (Pos o l c) _ = BSI.fromBytes [f o, l, c]
"#;
        let entry_hs = r#"module Peg.Runtime.Entry (parseCborCst) where

import qualified Data.ByteString as BS
import Peg.Runtime.Cbor.Direct (renderParseResultCbor)
import Peg.Runtime.Internal (Pos (..), SyntaxError (..))

parseCborCst :: (Int -> (Pos, [SyntaxError])) -> (Int -> Int) -> BS.ByteString -> (Int, BS.ByteString)
parseCborCst p f _ =
  let (pos, errs) = p 1
   in (if null errs then 0 else 1, renderParseResultCbor f pos errs)
"#;
        let runtime_hs = r#"module Peg.Runtime (Pos (..)) where
import Peg.Runtime.Internal (Pos (..))
"#;
        let manifest = r#"
[package]
name = "peg_rt_fallback"
version = "0.1.0"

[dependencies]
peg_rt = { path = "pkg/src", lang = "haskell" }
"#;
        let main_src = r#"
import std::Haskell
import std::Data::ByteString
import peg_rt
import peg_rt::Internal::{Pos, SyntaxError}

noErrors :: hs::Prelude::List SyntaxError
noErrors = Haskell.fromList []

kindFn :: hs::Prelude::Int -> hs::Prelude::Int
kindFn x = Haskell.fromInt (Haskell.toInt x + 1)

posAt :: hs::Prelude::Int -> Pos
posAt n = Pos n (Haskell.fromInt 2) (Haskell.fromInt 3)

miniParser :: hs::Prelude::Int -> hs::Prelude::Tuple2 Pos (hs::Prelude::List SyntaxError)
miniParser n = Haskell.fromPair (posAt n, noErrors)

pub main :: Int
main = ok ? ByteString.length bs1 : 0
  where {
    hs1 = Peg.Runtime.Cbor.Direct.renderParseResultCbor (Haskell.fromFun kindFn) (posAt (Haskell.fromInt 1)) noErrors
    bs1 = Haskell.toByteString hs1
    res = Peg.Runtime.Entry.parseCborCst (Haskell.fromFun miniParser) (Haskell.fromFun kindFn) hs1
    ok = case Haskell.toPair res of {
      (code, bs2) -> Haskell.toInt code == 0 && Haskell.toByteString bs2 == bs1
    }
  }
"#;
        write_project(
            &dir,
            manifest,
            main_src,
            &[
                ("pkg/peg-runtime.cabal", cabal),
                ("pkg/src/Peg/Runtime.hs", runtime_hs),
                ("pkg/src/Peg/Runtime/Internal.hs", internal_hs),
                ("pkg/src/Peg/Runtime/Cbor/Direct.hs", direct_hs),
                ("pkg/src/Peg/Runtime/Entry.hs", entry_hs),
            ],
        );

        let res = check_project_dir(&dir);
        assert!(
            !res.has_errors(false),
            "fallback peg-runtime check_project_dir failed: {:#?}",
            res.resolve()
        );
        let native_out = run_native_exe_stdout(&dir);
        assert_eq!(native_out, "3");
        let _ = fs::remove_dir_all(&dir);
    }
}
