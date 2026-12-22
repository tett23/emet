use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::compiler::{BuildConfig, EmitKind, TargetTriple, compile_package_to_artifacts};
use emet::typesys::check_project_dir;

const EXPECTED_MIMOID_REV: &str = "d38130c131dd15429cbdf39ca9406aa52bee2ac6";

static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

fn unique_temp_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "emet_adr0119_{label}_{}_{}",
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

fn compile_and_run_native(dir: &Path) -> String {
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

fn compile_and_run_wasi_if_available(dir: &Path) -> Option<String> {
    let cfg = BuildConfig {
        target: TargetTriple::Wasm32WasiP1,
        emit: EmitKind::Auto,
        ..BuildConfig::default()
    };
    let art = compile_package_to_artifacts(dir, &cfg).expect("compile wasm32-wasip1");
    assert!(
        art.wasm.starts_with(b"\0asm"),
        "wasm32-wasip1 output must start with wasm magic"
    );
    let wasm_path = dir.join("out.wasm");
    fs::write(&wasm_path, &art.wasm).expect("write wasm");

    let wasmtime_bin = std::env::var_os("EMET_WASMTIME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("wasmtime"));
    let probe = Command::new(&wasmtime_bin).arg("--version").output().ok()?;
    if !probe.status.success() {
        return None;
    }
    let out = Command::new(&wasmtime_bin)
        .arg("run")
        .arg(&wasm_path)
        .output()
        .expect("run wasmtime on wasm32-wasip1");
    assert!(
        out.status.success(),
        "wasmtime failed (status {:?}): {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    Some(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

#[test]
fn adr0119_i1_i2_a2_data_text_missing_symbols_parity() {
    let dir = unique_temp_dir("i1_i2_text");
    let hs_src = r#"module TextCheck (checkTextAll) where

import Data.Char (isDigit, isSpace)
import qualified Data.Text as T

bit :: Int -> Bool -> Int
bit n cond = if cond then n else 0

checkTextAll :: Int -> Int
checkTextAll _ =
  let e = T.empty
      s = T.pack "  ab,cd,,ef  "
      u = T.pack "a😀b"
      cAll = T.all isDigit (T.pack "123") && not (T.all isDigit (T.pack "1a3")) && T.all (const False) e
      cAny = T.any isDigit (T.pack "a9b") && not (T.any isDigit (T.pack "abc")) && not (T.any (const True) e)
      (bo1, bo2) = T.breakOn (T.pack "::") (T.pack "a::b::c")
      (bo3, bo4) = T.breakOn (T.pack "zz") (T.pack "abc")
      cBreakOn = T.unpack bo1 == "a" && T.unpack bo2 == "::b::c" && T.unpack bo3 == "abc" && T.null bo4
      (be1, be2) = T.breakOnEnd (T.pack "::") (T.pack "a::b::c")
      (be3, be4) = T.breakOnEnd (T.pack "zz") (T.pack "abc")
      cBreakOnEnd = T.unpack be1 == "a::b::" && T.unpack be2 == "c" && T.null be3 && T.unpack be4 == "abc"
      cCons = T.unpack (T.cons 'x' e) == "x" && T.unpack (T.cons 'x' (T.pack "yz")) == "xyz"
      cCount = T.count (T.pack "ab") (T.pack "ababxab") == 3 && T.count (T.pack "zz") (T.pack "abc") == 0
      cDrop = T.unpack (T.drop (-1) (T.pack "abc")) == "abc" && T.unpack (T.drop 9 (T.pack "abc")) == "" && T.unpack (T.drop 1 u) == "😀b"
      cDropEnd = T.unpack (T.dropEnd 0 e) == "" && T.unpack (T.dropEnd (-1) (T.pack "abc")) == "abc" && T.unpack (T.dropEnd 9 (T.pack "abc")) == "" && T.unpack (T.dropEnd 1 (T.pack "あいう")) == "あい"
      cDropWhile = T.unpack (T.dropWhile isSpace s) == "ab,cd,,ef  " && T.null (T.dropWhile isSpace e)
      cDropWhileEnd = T.unpack (T.dropWhileEnd isSpace s) == "  ab,cd,,ef" && T.null (T.dropWhileEnd isSpace e)
      cFilter = T.unpack (T.filter isDigit (T.pack "a1b2c3")) == "123" && T.null (T.filter isDigit e)
      cFoldr = T.foldr (:) "" (T.pack "あいう") == "あいう" && T.foldr (:) "z" e == "z"
      cHead = T.head (T.pack "あいう") == 'あ' && T.head (T.pack "x") == 'x'
      cLines = T.lines e == [] && map T.unpack (T.lines (T.pack "a\nb\n")) == ["a", "b"] && map T.unpack (T.lines (T.pack "\n")) == [""]
      (sp1, sp2) = T.span isDigit (T.pack "12ab")
      cSpan = T.unpack sp1 == "12" && T.unpack sp2 == "ab"
      cSplit = map T.unpack (T.split (== ',') (T.pack "a,,b,")) == ["a", "", "b", ""] && map T.unpack (T.split (== ',') e) == [""]
      (sa1, sa2) = T.splitAt 0 e
      (sa3, sa4) = T.splitAt 2 u
      (sa5, sa6) = T.splitAt 99 (T.pack "ab")
      cSplitAt = T.null sa1 && T.null sa2 && T.unpack sa3 == "a😀" && T.unpack sa4 == "b" && T.unpack sa5 == "ab" && T.null sa6
      cStripEnd = T.unpack (T.stripEnd s) == "  ab,cd,,ef" && T.null (T.stripEnd e)
      cStripPrefix = fmap T.unpack (T.stripPrefix e (T.pack "ab")) == Just "ab" && fmap T.unpack (T.stripPrefix (T.pack "ab") (T.pack "abcd")) == Just "cd" && T.stripPrefix (T.pack "zz") e == Nothing
      cStripStart = T.unpack (T.stripStart s) == "ab,cd,,ef  " && T.null (T.stripStart e)
      cStripSuffix = fmap T.unpack (T.stripSuffix e (T.pack "ab")) == Just "ab" && fmap T.unpack (T.stripSuffix (T.pack "cd") (T.pack "abcd")) == Just "ab" && T.stripSuffix (T.pack "zz") e == Nothing
      cTake = T.unpack (T.take (-1) (T.pack "abc")) == "" && T.unpack (T.take 9 (T.pack "abc")) == "abc" && T.unpack (T.take 1 (T.pack "あいう")) == "あ"
      cTakeWhile = T.unpack (T.takeWhile isDigit (T.pack "12ab")) == "12" && T.null (T.takeWhile isDigit e)
      cTakeWhileEnd = T.unpack (T.takeWhileEnd isDigit (T.pack "ab34")) == "34" && T.null (T.takeWhileEnd isDigit e)
      cUnwords = T.null (T.unwords []) && T.unpack (T.unwords [T.pack "a", T.pack "b", T.pack "c"]) == "a b c"
      cWords = T.words e == [] && map T.unpack (T.words (T.pack "  a\tb\n c  ")) == ["a", "b", "c"]
  in bit 1 cAll
   + bit 2 cAny
   + bit 4 cBreakOn
   + bit 8 cBreakOnEnd
   + bit 16 cCons
   + bit 32 cCount
   + bit 64 cDrop
   + bit 128 cDropEnd
   + bit 256 cDropWhile
   + bit 512 cDropWhileEnd
   + bit 1024 cFilter
   + bit 2048 cFoldr
   + bit 4096 cHead
   + bit 8192 cLines
   + bit 16384 cSpan
   + bit 32768 cSplit
   + bit 65536 cSplitAt
   + bit 131072 cStripEnd
   + bit 262144 cStripPrefix
   + bit 524288 cStripStart
   + bit 1048576 cStripSuffix
   + bit 2097152 cTake
   + bit 4194304 cTakeWhile
   + bit 8388608 cTakeWhileEnd
   + bit 16777216 cUnwords
   + bit 33554432 cWords
"#;
    let manifest = r#"
[package]
name = "adr0119_text_app"
version = "0.1.0"

[dependencies]
hs_text = { path = "hs", lang = "haskell" }
"#;
    let main_src = r#"
import std::Haskell
import hs_text::{checkTextAll}

pub main :: Int
main = Haskell.toInt (checkTextAll (Haskell.fromInt 0))
"#;
    write_project(&dir, manifest, main_src, &[("hs/TextCheck.hs", hs_src)]);
    let bag = check_project_dir(&dir);
    assert!(
        !bag.has_errors(false),
        "check_project_dir failed: {:#?}",
        bag.resolve()
    );

    let expected = ((1i64 << 26) - 1).to_string();
    let native_out = compile_and_run_native(&dir);
    assert_eq!(native_out, expected, "native Data.Text 26-symbol check");

    if let Some(wasi_out) = compile_and_run_wasi_if_available(&dir) {
        assert_eq!(wasi_out, native_out, "wasm32-wasip1 vs native parity");
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0119_i1_i2_a2_containers_char_list_bs_symbols_parity() {
    let dir = unique_temp_dir("i1_i2_containers");
    let hs_src = r#"module OtherStdCheck (checkOtherAll) where

import qualified Data.ByteString as BS
import Data.Char (isAsciiUpper)
import Data.List (inits, mapAccumL)
import qualified Data.Map.Strict as M
import qualified Data.Set as S

bit :: Int -> Bool -> Int
bit n cond = if cond then n else 0

checkOtherAll :: Int -> Int
checkOtherAll _ =
  let em = M.empty :: M.Map Int Int
      m1 = M.fromList [(3, 30), (1, 10), (2, 20)] :: M.Map Int Int
      m2 = M.fromListWith (\new old -> new * 10 + old) [(1, 2), (2, 3), (1, 4), (1, 5)] :: M.Map Int Int
      ms = M.fromSet (\k -> k * 2) (S.fromList [1, 3, 5]) :: M.Map Int Int
      mf = M.filter (> 15) m1
      mm = M.map (+ 1) m1
      mk = M.mapWithKey (\k v -> k + v) m1
      -- Data.Map.Strict re-exports (8)
      cElems = M.elems m1 == [10, 20, 30] && M.elems em == []
      cFromList = M.lookup 2 m1 == Just 20 && M.lookup 9 m1 == Nothing
      cKeys = M.keys m1 == [1, 2, 3] && M.keys em == []
      cMap = M.toAscList mm == [(1, 11), (2, 21), (3, 31)]
      cMember = M.member 2 m1 && not (M.member 9 m1) && not (M.member 1 em)
      cNull = M.null em && not (M.null m1)
      cToAscList = M.toAscList m1 == [(1, 10), (2, 20), (3, 30)] && M.toAscList em == []
      cToList = M.toList m1 == [(1, 10), (2, 20), (3, 30)] && M.toList em == []
      -- Data.Map.Strict new (5)
      cFilter = M.toAscList mf == [(2, 20), (3, 30)] && M.null (M.filter (> 0) em)
      cFromListWith = M.toAscList m2 == [(1, 92), (2, 3)] && M.null (M.fromListWith (+) ([] :: [(Int, Int)]))
      cFromSet = M.toAscList ms == [(1, 2), (3, 6), (5, 10)] && M.null (M.fromSet id (S.empty :: S.Set Int))
      cKeysSet = S.toAscList (M.keysSet m1) == [1, 2, 3] && S.null (M.keysSet em)
      cMapWithKey = M.toAscList mk == [(1, 11), (2, 22), (3, 33)] && M.null (M.mapWithKey (+) em)
      -- Data.Set (1)
      es = S.empty :: S.Set Int
      s12 = S.fromList [1, 2]
      s34 = S.fromList [3, 4]
      s23 = S.fromList [2, 3]
      cDisjoint = S.disjoint es s12 && S.disjoint s12 es && S.disjoint s12 s34 && not (S.disjoint s12 s23)
      -- Data.Char (1)
      cIsAsciiUpper = isAsciiUpper 'A' && isAsciiUpper 'Z' && not (isAsciiUpper 'a') && not (isAsciiUpper '0')
      -- Data.List (2)
      cInits = inits ([] :: [Int]) == [[]] && inits [1 :: Int, 2, 3] == [[], [1], [1, 2], [1, 2, 3]]
      (acc, mapped) = mapAccumL (\s x -> (s + x, s * 10 + x)) (0 :: Int) [1, 2, 3]
      cMapAccumL = acc == 6 && mapped == [1, 12, 33] && mapAccumL (\s x -> (s + x, x)) (5 :: Int) [] == (5, [])
      -- Data.ByteString pure (4)
      ebs = BS.empty
      bs = BS.pack [65, 66, 67, 68, 69]
      needle = BS.pack [67, 68]
      missing = BS.pack [90, 91]
      (br1, br2) = BS.breakSubstring needle bs
      (br3, br4) = BS.breakSubstring ebs bs
      (br5, br6) = BS.breakSubstring missing ebs
      (br7, br8) = BS.breakSubstring missing bs
      cBsBreakSub =
        BS.unpack br1 == [65, 66]
          && BS.unpack br2 == [67, 68, 69]
          && BS.null br3
          && BS.unpack br4 == [65, 66, 67, 68, 69]
          && BS.null br5
          && BS.null br6
          && BS.unpack br7 == [65, 66, 67, 68, 69]
          && BS.null br8
      cBsPrefix = BS.isPrefixOf ebs bs && BS.isPrefixOf (BS.pack [65, 66]) bs && not (BS.isPrefixOf needle ebs) && not (BS.isPrefixOf missing bs)
      cBsNull = BS.null ebs && not (BS.null bs)
      (bsa1, bsa2) = BS.splitAt 0 ebs
      (bsa3, bsa4) = BS.splitAt 2 bs
      (bsa5, bsa6) = BS.splitAt 99 bs
      cBsSplitAt = BS.null bsa1 && BS.null bsa2 && BS.unpack bsa3 == [65, 66] && BS.unpack bsa4 == [67, 68, 69] && BS.unpack bsa5 == [65, 66, 67, 68, 69] && BS.null bsa6
  in bit 1 cElems
   + bit 2 cFromList
   + bit 4 cKeys
   + bit 8 cMap
   + bit 16 cMember
   + bit 32 cNull
   + bit 64 cToAscList
   + bit 128 cToList
   + bit 256 cFilter
   + bit 512 cFromListWith
   + bit 1024 cFromSet
   + bit 2048 cKeysSet
   + bit 4096 cMapWithKey
   + bit 8192 cDisjoint
   + bit 16384 cIsAsciiUpper
   + bit 32768 cInits
   + bit 65536 cMapAccumL
   + bit 131072 cBsBreakSub
   + bit 262144 cBsPrefix
   + bit 524288 cBsNull
   + bit 1048576 cBsSplitAt
"#;
    let manifest = r#"
[package]
name = "adr0119_containers_app"
version = "0.1.0"

[dependencies]
hs_other = { path = "hs", lang = "haskell" }
"#;
    let main_src = r#"
import std::Haskell
import hs_other::{checkOtherAll}
import hs::Data::Char::{isAsciiUpper}

pub main :: Int
main = Haskell.toBool (isAsciiUpper (Haskell.fromChar 'A')) ? Haskell.toInt (checkOtherAll (Haskell.fromInt 0)) : 0
"#;
    write_project(&dir, manifest, main_src, &[("hs/OtherStdCheck.hs", hs_src)]);
    let bag = check_project_dir(&dir);
    assert!(
        !bag.has_errors(false),
        "check_project_dir failed: {:#?}",
        bag.resolve()
    );

    let expected = ((1i64 << 21) - 1).to_string();
    let native_out = compile_and_run_native(&dir);
    assert_eq!(
        native_out, expected,
        "native containers/char/list/bytestring 21-symbol check"
    );

    if let Some(wasi_out) = compile_and_run_wasi_if_available(&dir) {
        assert_eq!(wasi_out, native_out, "wasm32-wasip1 vs native parity");
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0119_i3_a1_mimoid_rev_consistency() {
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
        let mut seen = 0usize;
        for pkg in ["\"mimoid\"", "\"mimoid-hs\""] {
            let marker = format!("name = {pkg}");
            let section = lock
                .split(&marker)
                .nth(1)
                .unwrap_or_else(|| panic!("{lock_rel} missing package {pkg}"));
            let source_line = section
                .lines()
                .find(|l| l.trim_start().starts_with("source = "))
                .unwrap_or_else(|| panic!("{lock_rel} missing source for {pkg}"));
            assert!(
                source_line.contains(EXPECTED_MIMOID_REV),
                "{lock_rel} {pkg} must pin {EXPECTED_MIMOID_REV}: {source_line}"
            );
            seen += 1;
        }
        assert_eq!(seen, 2);
    }
}
