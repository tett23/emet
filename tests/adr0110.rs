#[path = "support/native_exe.rs"]
mod native_exe;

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
import std::Haskell
import hs_bs::{idBs, prependZero, lenBs, dropFirstByte}

viaHs :: (hs::Data::ByteString::ByteString -> hs::Data::ByteString::ByteString) -> ByteString -> ByteString
viaHs f b = Haskell.toByteString (f (Haskell.fromByteString b))

hsLength :: ByteString -> Int
hsLength b = Haskell.toInt (lenBs (Haskell.fromByteString b))

pub main :: Int
main = ok ? 1 : 0
  where {
    emptyBs = ByteString.empty
    emptyRt = viaHs idBs emptyBs
    sample = ByteString.pack [0, 255, 65, 66]
    sampleRt = viaHs idBs sample
    prefixed = viaHs prependZero sample
    dropped = viaHs dropFirstByte sample
    ok = ByteString.length emptyRt == 0
      && hsLength emptyBs == 0
      && sampleRt == sample
      && ByteString.length sampleRt == 4
      && hsLength sample == 4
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
import std::Haskell
import hs_text::{idText, sliceNonZero, textLen}

viaHs :: (hs::Data::Text::Text -> hs::Data::Text::Text) -> Text -> Text
viaHs f t = Haskell.toText (f (Haskell.fromText t))

hsLength :: Text -> Int
hsLength t = Haskell.toInt (textLen (Haskell.fromText t))

pub main :: Int
main = ok ? 1 : 0
  where {
    emptyTxt = Text.empty
    emptyRt = viaHs idText emptyTxt
    sample = Text.pack "aé界"
    sampleRt = viaHs idText sample
    sliced = viaHs sliceNonZero (Text.pack "aé界!")
    ok = Text.length emptyRt == 0
      && hsLength emptyTxt == 0
      && sampleRt == sample
      && Text.length sampleRt == 3
      && hsLength sample == 3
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
import std::Haskell
import std::List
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
    okList = eqListBs (List.map Haskell.toByteString (Haskell.toList (idListBs (Haskell.fromList (List.map Haskell.fromByteString [b1, ByteString.empty, b2]))))) [b1, ByteString.empty, b2]
    okMaybe = case (Haskell.toMaybe (idMaybeBs (Haskell.fromMaybe Nothing)), Haskell.toMaybe (idMaybeBs (Haskell.fromMaybe (Just (Haskell.fromByteString b1))))) of {
      (Nothing, Just x) -> Haskell.toByteString x == b1;
      _ -> False
    }
    okEither = case (Haskell.toEither (idEitherBs (Haskell.fromEither (Left (Haskell.fromByteString b1)))), Haskell.toEither (idEitherBs (Haskell.fromEither (Right (Haskell.fromInt 7))))) of {
      (Left x, Right n) -> Haskell.toByteString x == b1 && Haskell.toInt n == 7;
      _ -> False
    }
    okTuple = case Haskell.toPair (idTupleBs (Haskell.fromPair (Haskell.fromByteString b1, Haskell.fromInt 42))) of {
      (x, n) -> Haskell.toByteString x == b1 && Haskell.toInt n == 42
    }
    okAdt = Haskell.toByteString (unboxBs (makeBoxBs (Haskell.fromByteString b2))) == b2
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
import std::Haskell
import std::List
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
    okList = eqListText (List.map Haskell.toText (Haskell.toList (idListText (Haskell.fromList (List.map Haskell.fromText [Text.empty, t]))))) [Text.empty, t]
    okMaybe = case (Haskell.toMaybe (idMaybeBs (Haskell.fromMaybe Nothing)), Haskell.toMaybe (idMaybeBs (Haskell.fromMaybe (Just (Haskell.fromByteString b))))) of {
      (Nothing, Just x) -> Haskell.toByteString x == b;
      _ -> False
    }
    okEither = case Haskell.toEither (idEitherText (Haskell.fromEither (Left (Haskell.fromText t)))) of {
      Left x -> Haskell.toText x == t;
      Right _ -> False
    }
    okTuple = case Haskell.toPair (idPairTuple (Haskell.fromPair (Haskell.fromByteString b, Haskell.fromText t))) of {
      (bx, tx) -> Haskell.toByteString bx == b && Haskell.toText tx == t
    }
    okAdt = case Haskell.toPair (unboxPair (makePairBox (Haskell.fromByteString b) (Haskell.fromText t))) of {
      (bx, tx) -> Haskell.toByteString bx == b && Haskell.toText tx == t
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
import std::Haskell
import hs_a2::{bsLen, textLen}

pub main :: Int
main = Haskell.toInt (bsLen (Haskell.fromByteString (ByteString.pack [0, 127, 255])))
  + Haskell.toInt (textLen (Haskell.fromText (Text.pack "aé界")))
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
