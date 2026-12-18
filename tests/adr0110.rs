use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::compiler::{BuildConfig, EmitKind, TargetTriple, compile_package_to_artifacts};
use emet::typesys::check_project_dir;

static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

fn unique_temp_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "emet_adr0110_{label}_{}_{}",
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
    let out = Command::new(&exe_path).output().expect("run native exe");
    assert!(
        out.status.success(),
        "native exe failed (status {:?}): {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[test]
fn adr0110_i1_bytestring_roundtrip_preserves_bytes() {
    let dir = unique_temp_dir("i1_bytestring");
    let manifest_toml = r#"
[package]
name = "hs_bs_roundtrip"
version = "0.1.0"

[dependencies]
hs_bs = { path = "hs", lang = "haskell" }
"#;
    let main_emet = r#"
import std::Data::ByteString
import hs_bs::{idBs, prependZero, lenBs, dropFirstByte}

pub main :: Int
main = ok ? 1 : 0
  where {
    emptyBs = ByteString.empty
    emptyRt = idBs emptyBs
    sample = ByteString.pack [0, 255, 65, 66]
    sampleRt = idBs sample
    prefixed = prependZero sample
    dropped = dropFirstByte sample
    ok = ByteString.length emptyRt == 0
      && lenBs emptyBs == 0
      && sampleRt == sample
      && ByteString.length sampleRt == 4
      && lenBs sample == 4
      && prefixed == ByteString.pack [0, 0, 255, 65, 66]
      && dropped == ByteString.pack [255, 65, 66]
  }
"#;
    let hs_src = r#"module BsOps (idBs, prependZero, lenBs, dropFirstByte) where

import qualified Data.ByteString as B
import qualified Data.ByteString.Internal as BI

idBs :: B.ByteString -> B.ByteString
idBs bs = bs

prependZero :: B.ByteString -> B.ByteString
prependZero bs = BI.fromBytes (0 : BI.toBytes bs)

lenBs :: B.ByteString -> Int
lenBs = B.length

dropFirstByte :: B.ByteString -> B.ByteString
dropFirstByte bs = BI.fromBytes (drop 1 (BI.toBytes bs))
"#;
    write_project(&dir, manifest_toml, main_emet, &[("hs/BsOps.hs", hs_src)]);

    let bag = check_project_dir(&dir);
    assert!(
        !bag.has_errors(false),
        "check_project_dir failed: {:?}",
        bag.resolve()
    );

    let native_out = run_native_exe_stdout(&dir);
    assert_eq!(native_out, "1");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0110_i2_text_roundtrip_and_nonzero_offset_slice() {
    let dir = unique_temp_dir("i2_text");
    let manifest_toml = r#"
[package]
name = "hs_text_roundtrip"
version = "0.1.0"

[dependencies]
hs_text = { path = "hs", lang = "haskell" }
"#;
    let main_emet = r#"
import std::Data::Text
import hs_text::{idText, sliceNonZero, textLen}

pub main :: Int
main = ok ? 1 : 0
  where {
    emptyTxt = Text.empty
    emptyRt = idText emptyTxt
    sample = Text.pack "aé界"
    sampleRt = idText sample
    sliced = sliceNonZero (Text.pack "aé界!")
    ok = Text.length emptyRt == 0
      && textLen emptyTxt == 0
      && sampleRt == sample
      && Text.length sampleRt == 3
      && textLen sample == 3
      && sliced == Text.pack "é界"
  }
"#;
    let hs_src = r#"module TextOps (idText, sliceNonZero, textLen) where

import qualified Data.Text as T
import qualified Data.Text.Internal as TI

idText :: T.Text -> T.Text
idText t = t

sliceNonZero :: T.Text -> T.Text
sliceNonZero t = TI.slice 1 5 t

textLen :: T.Text -> Int
textLen = T.length
"#;
    write_project(&dir, manifest_toml, main_emet, &[("hs/TextOps.hs", hs_src)]);

    let bag = check_project_dir(&dir);
    assert!(
        !bag.has_errors(false),
        "check_project_dir failed: {:?}",
        bag.resolve()
    );

    let native_out = run_native_exe_stdout(&dir);
    assert_eq!(native_out, "1");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0110_i3_nested_bytestring_in_containers() {
    let dir = unique_temp_dir("i3_nested_bs");
    let manifest_toml = r#"
[package]
name = "hs_nested_bs"
version = "0.1.0"

[dependencies]
hs_nest = { path = "hs", lang = "haskell" }
"#;
    let main_emet = r#"
import std::Data::ByteString
import hs_nest::{BoxBs, idListBs, idMaybeBs, idEitherBs, idTupleBs, unboxBs, makeBoxBs}

eqListBs :: List ByteString -> List ByteString -> Bool
eqListBs xs ys = case xs of {
  [] -> case ys of {
    [] -> True;
    _ : _ -> False
  };
  x : xt -> case ys of {
    [] -> False;
    y : yt -> x == y && eqListBs xt yt
  }
}

pub main :: Int
main = ok ? 1 : 0
  where {
    b1 = ByteString.pack [0, 1, 255]
    b2 = ByteString.pack [10, 20]
    okList = eqListBs (idListBs [b1, ByteString.empty, b2]) [b1, ByteString.empty, b2]
    okMaybe = case (idMaybeBs Nothing, idMaybeBs (Just b1)) of {
      (Nothing, Just x) -> x == b1;
      _ -> False
    }
    okEither = case (idEitherBs (Left b1), idEitherBs (Right 7)) of {
      (Left x, Right 7) -> x == b1;
      _ -> False
    }
    okTuple = case idTupleBs (b1, 42) of {
      (x, 42) -> x == b1;
      _ -> False
    }
    okAdt = unboxBs (makeBoxBs b2) == b2
    ok = okList && okMaybe && okEither && okTuple && okAdt
  }
"#;
    let hs_src = r#"module NestedBs
  ( BoxBs(..)
  , idListBs
  , idMaybeBs
  , idEitherBs
  , idTupleBs
  , makeBoxBs
  , unboxBs
  ) where

import qualified Data.ByteString as B

data BoxBs = BoxBs B.ByteString

idListBs :: [B.ByteString] -> [B.ByteString]
idListBs xs = xs

idMaybeBs :: Maybe B.ByteString -> Maybe B.ByteString
idMaybeBs x = x

idEitherBs :: Either B.ByteString Int -> Either B.ByteString Int
idEitherBs x = x

idTupleBs :: (B.ByteString, Int) -> (B.ByteString, Int)
idTupleBs x = x

makeBoxBs :: B.ByteString -> BoxBs
makeBoxBs b = BoxBs b

unboxBs :: BoxBs -> B.ByteString
unboxBs (BoxBs b) = b
"#;
    write_project(
        &dir,
        manifest_toml,
        main_emet,
        &[("hs/NestedBs.hs", hs_src)],
    );

    let bag = check_project_dir(&dir);
    assert!(
        !bag.has_errors(false),
        "check_project_dir failed: {:?}",
        bag.resolve()
    );

    let native_out = run_native_exe_stdout(&dir);
    assert_eq!(native_out, "1");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0110_i3_nested_bytestring_text_in_containers() {
    let dir = unique_temp_dir("i3_nested_both");
    let manifest_toml = r#"
[package]
name = "hs_nested_both"
version = "0.1.0"

[dependencies]
hs_nest = { path = "hs", lang = "haskell" }
"#;
    let main_emet = r#"
import std::Data::ByteString
import std::Data::Text
import hs_nest::{PairBox, idListText, idMaybeBs, idEitherText, idPairTuple, makePairBox, unboxPair}

eqListText :: List Text -> List Text -> Bool
eqListText xs ys = case xs of {
  [] -> case ys of {
    [] -> True;
    _ : _ -> False
  };
  x : xt -> case ys of {
    [] -> False;
    y : yt -> x == y && eqListText xt yt
  }
}

pub main :: Int
main = ok ? 1 : 0
  where {
    b = ByteString.pack [0, 255]
    t = Text.pack "aé界"
    okList = eqListText (idListText [Text.empty, t]) [Text.empty, t]
    okMaybe = case (idMaybeBs Nothing, idMaybeBs (Just b)) of {
      (Nothing, Just x) -> x == b;
      _ -> False
    }
    okEither = case idEitherText (Left t) of {
      Left x -> x == t;
      Right _ -> False
    }
    okTuple = case idPairTuple (b, t) of {
      (bx, tx) -> bx == b && tx == t
    }
    okAdt = case unboxPair (makePairBox b t) of {
      (bx, tx) -> bx == b && tx == t
    }
    ok = okList && okMaybe && okEither && okTuple && okAdt
  }
"#;
    let hs_src = r#"module NestedBoth
  ( PairBox(..)
  , idListText
  , idMaybeBs
  , idEitherText
  , idPairTuple
  , makePairBox
  , unboxPair
  ) where

import qualified Data.ByteString as B
import qualified Data.Text as T

data PairBox = PairBox B.ByteString T.Text

idListText :: [T.Text] -> [T.Text]
idListText xs = xs

idMaybeBs :: Maybe B.ByteString -> Maybe B.ByteString
idMaybeBs x = x

idEitherText :: Either T.Text Int -> Either T.Text Int
idEitherText x = x

idPairTuple :: (B.ByteString, T.Text) -> (B.ByteString, T.Text)
idPairTuple x = x

makePairBox :: B.ByteString -> T.Text -> PairBox
makePairBox b t = PairBox b t

unboxPair :: PairBox -> (B.ByteString, T.Text)
unboxPair (PairBox b t) = (b, t)
"#;
    write_project(
        &dir,
        manifest_toml,
        main_emet,
        &[("hs/NestedBoth.hs", hs_src)],
    );

    let bag = check_project_dir(&dir);
    assert!(
        !bag.has_errors(false),
        "check_project_dir failed: {:?}",
        bag.resolve()
    );

    let native_out = run_native_exe_stdout(&dir);
    assert_eq!(native_out, "1");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0110_a2_native_exe_no_sigsegv() {
    let dir = unique_temp_dir("a2_native");
    let manifest_toml = r#"
[package]
name = "hs_a2_native"
version = "0.1.0"

[dependencies]
hs_a2 = { path = "hs", lang = "haskell" }
"#;
    let main_emet = r#"
import std::Data::ByteString
import std::Data::Text
import hs_a2::{bsLen, textLen}

pub main :: Int
main = bsLen (ByteString.pack [0, 127, 255]) + textLen (Text.pack "aé界")
"#;
    let hs_src = r#"module NativeBoundary (bsLen, textLen) where

import qualified Data.ByteString as B
import qualified Data.Text as T

bsLen :: B.ByteString -> Int
bsLen = B.length

textLen :: T.Text -> Int
textLen = T.length
"#;
    write_project(
        &dir,
        manifest_toml,
        main_emet,
        &[("hs/NativeBoundary.hs", hs_src)],
    );

    let bag = check_project_dir(&dir);
    assert!(
        !bag.has_errors(false),
        "check_project_dir failed: {:?}",
        bag.resolve()
    );

    let native_out = run_native_exe_stdout(&dir);
    assert_eq!(native_out, "6");

    let _ = fs::remove_dir_all(&dir);
}
