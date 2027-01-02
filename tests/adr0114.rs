#[path = "support/wasmtime.rs"]
mod wasmtime;

#[path = "support/native_exe.rs"]
mod native_exe;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::compiler::mcore_ir::{FrontendCoreModule, FrontendExpr, compile_source_to_mcore_ir};
use emet::compiler::{
    BuildConfig, EmitKind, TargetTriple, compile_and_run_compiled, compile_package_to_artifacts,
};
use emet::eval::{EvalConfig, Value, compile_and_eval};
use emet::numeric::BigInt;
use wasmtime::wasmtime;

static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

fn unique_temp_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "emet_adr0114_{label}_{}_{}",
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

fn write_project(dir: &Path, main_emet: &str) {
    fs::create_dir_all(dir.join("src")).expect("create src/");
    fs::write(
        dir.join("emet.toml"),
        "[package]\nname = \"adr0114_test\"\nversion = \"0.1.0\"\n",
    )
    .expect("write emet.toml");
    fs::write(dir.join("src/main.emet"), main_emet).expect("write src/main.emet");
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

fn run_wasm_main(dir: &Path) -> String {
    let cfg = BuildConfig {
        target: TargetTriple::Wasm32UnknownUnknown,
        emit: EmitKind::Wasm,
        ..BuildConfig::default()
    };
    let art = compile_package_to_artifacts(dir, &cfg).expect("compile wasm");
    let wasm_path = dir.join("out.wasm");
    fs::write(&wasm_path, &art.wasm).expect("write wasm");
    let out = Command::new(wasmtime())
        .arg("run")
        .arg("--invoke")
        .arg("main")
        .arg(&wasm_path)
        .output()
        .expect("run wasmtime");
    assert!(
        out.status.success(),
        "wasmtime failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn eval_interp_int(src: &str) -> BigInt {
    let res = compile_and_eval("adr0114.emet", src, "main", vec![], &EvalConfig::default())
        .expect("interpreter eval should succeed");
    match res.value {
        Value::Int(n) => n,
        other => panic!("expected Int from interpreter, got {other:?}"),
    }
}

fn eval_vm_int(src: &str) -> BigInt {
    let res = compile_and_run_compiled(
        "adr0114.emet",
        src,
        "main",
        vec![],
        &EvalConfig::default(),
        &BuildConfig::default(),
    )
    .expect("MSSA VM eval should succeed");
    match res.value {
        Value::Int(n) => n,
        other => panic!("expected Int from MSSA VM, got {other:?}"),
    }
}

fn collect_builtin_calls_in_expr(expr: &FrontendExpr, out: &mut Vec<String>) {
    match expr {
        FrontendExpr::BuiltinCall { name, args } => {
            out.push(name.clone());
            for a in args {
                collect_builtin_calls_in_expr(a, out);
            }
        }
        FrontendExpr::Let { value, body, .. } | FrontendExpr::LetThunk { value, body, .. } => {
            collect_builtin_calls_in_expr(value, out);
            collect_builtin_calls_in_expr(body, out);
        }
        FrontendExpr::LetRec { bindings, body } => {
            for b in bindings {
                collect_builtin_calls_in_expr(&b.value, out);
            }
            collect_builtin_calls_in_expr(body, out);
        }
        FrontendExpr::Force(inner)
        | FrontendExpr::Resume(inner)
        | FrontendExpr::Assume { body: inner, .. }
        | FrontendExpr::Throw(inner) => {
            collect_builtin_calls_in_expr(inner, out);
        }
        FrontendExpr::While { cond, body } => {
            collect_builtin_calls_in_expr(cond, out);
            collect_builtin_calls_in_expr(body, out);
        }
        FrontendExpr::TryCatch { body, handler, .. } => {
            collect_builtin_calls_in_expr(body, out);
            collect_builtin_calls_in_expr(handler, out);
        }
        FrontendExpr::Join { body, cont, .. } => {
            collect_builtin_calls_in_expr(body, out);
            collect_builtin_calls_in_expr(cont, out);
        }
        FrontendExpr::Jump { args, .. }
        | FrontendExpr::Prim { args, .. }
        | FrontendExpr::App { args, .. }
        | FrontendExpr::HostCall { args, .. }
        | FrontendExpr::Perform { args, .. }
        | FrontendExpr::MakeCon { fields: args, .. }
        | FrontendExpr::Closure { captures: args, .. } => {
            for a in args {
                collect_builtin_calls_in_expr(a, out);
            }
        }
        FrontendExpr::RecordMake { fields } => {
            for (_, field) in fields {
                collect_builtin_calls_in_expr(field, out);
            }
        }
        FrontendExpr::RecordGet { record, .. } => collect_builtin_calls_in_expr(record, out),
        FrontendExpr::RecordSet { record, value, .. } => {
            collect_builtin_calls_in_expr(record, out);
            collect_builtin_calls_in_expr(value, out);
        }
        FrontendExpr::CallClosure { closure, args, .. } => {
            collect_builtin_calls_in_expr(closure, out);
            for a in args {
                collect_builtin_calls_in_expr(a, out);
            }
        }
        FrontendExpr::Case {
            scrutinee,
            alts,
            default,
        } => {
            collect_builtin_calls_in_expr(scrutinee, out);
            for alt in alts {
                collect_builtin_calls_in_expr(&alt.body, out);
            }
            if let Some(def) = default {
                collect_builtin_calls_in_expr(def, out);
            }
        }
        FrontendExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            collect_builtin_calls_in_expr(cond, out);
            collect_builtin_calls_in_expr(then_br, out);
            collect_builtin_calls_in_expr(else_br, out);
        }
        FrontendExpr::Handle {
            body,
            handlers,
            ret,
        } => {
            collect_builtin_calls_in_expr(body, out);
            for h in handlers {
                collect_builtin_calls_in_expr(&h.body, out);
            }
            if let Some((_, r)) = ret {
                collect_builtin_calls_in_expr(r, out);
            }
        }
        FrontendExpr::Var(_)
        | FrontendExpr::IntLit(_)
        | FrontendExpr::BoolLit(_)
        | FrontendExpr::StrLit(_)
        | FrontendExpr::HostOpaqueLit { .. }
        | FrontendExpr::BigIntLit { .. }
        | FrontendExpr::FloatLit(_)
        | FrontendExpr::UnitLit
        | FrontendExpr::Erased => {}
    }
}

fn assert_no_byte_text_builtins(src: &str) {
    let bytes = compile_source_to_mcore_ir("adr0114.emet", src, &BuildConfig::default())
        .expect("compile_source_to_mcore_ir should succeed");
    let frontend = FrontendCoreModule::from_binary_bytes(&bytes)
        .expect("FrontendCoreModule::from_binary_bytes should succeed");
    let mut found = Vec::new();
    for f in &frontend.funcs {
        collect_builtin_calls_in_expr(&f.body, &mut found);
    }
    let bad: Vec<&String> = found
        .iter()
        .filter(|name| {
            name.starts_with("Bytes.")
                || name.starts_with("ByteString.")
                || name.starts_with("Text.")
        })
        .collect();
    assert!(
        bad.is_empty(),
        "unexpected unlowered byte/text BuiltinCalls: {bad:?}"
    );
}

#[test]
fn adr0114_i1_bytes_and_bytestring_lowering_matches_vm() {
    let src = r#"
import std::Bytes
import std::ByteString

addOne :: Nat -> Nat
addOne x = x + 1

isEven :: Nat -> Bool
isEven x = (x % 2) == 0

sumFolder :: Int -> Nat -> Int
sumFolder acc x = acc + x

pub main :: Int
main = ok1 * 100000 + ok2 * 10000 + ok3 * 1000 + ok4 * 100 + ok5 * 10 + ok6 + folded + extra
  where {
    b0 = Bytes.empty
    b1 = Bytes.singleton 65
    b2 = Bytes.fromList [66, 67, 68]
    b5 = Bytes.concatList [Bytes.concat b1 b2, Bytes.fromString "hi"]
    bs = ByteString.fromBytes b5
    bsRev = ByteString.reverse bs
    bsMap = ByteString.map addOne (ByteString.pack [10, 20, 30])
    bsFil = ByteString.filter isEven (ByteString.pack [1, 2, 3, 4, 5])
    folded = ByteString.foldl' sumFolder 0 bsMap
    ok1 = (Bytes.null b0 && ByteString.length bs == 6) ? 1 : 0
    ok2 = (ByteString.any isEven bsFil && ByteString.all isEven bsFil) ? 1 : 0
    ok3 = case ByteString.head bsRev of { Just h -> (h == 105) ? 1 : 0; Nothing -> 0 }
    ok4 = case ByteString.last bsRev of { Just l -> (l == 65) ? 1 : 0; Nothing -> 0 }
    ok5 = (ByteString.isPrefixOf (ByteString.pack [65, 66]) bs
           && ByteString.isSuffixOf (ByteString.pack [104, 105]) bs
           && ByteString.isInfixOf (ByteString.pack [67, 68]) bs) ? 1 : 0
    ok6 = case Bytes.toString b5 of { Just s -> (s == "ABCDhi") ? 1 : 0; Nothing -> 0 }
    extra = (ByteString.elem 67 bs && ByteString.notElem 99 bs && ByteString.length (ByteString.intercalate (ByteString.pack [45]) [ByteString.pack [1], ByteString.pack [2]]) == 3) ? 1000000 : 0
  }
"#;
    assert_no_byte_text_builtins(src);
    let interp = eval_interp_int(src);
    let vm = eval_vm_int(src);
    assert_eq!(interp, vm);

    let dir = unique_temp_dir("i1_bs");
    write_project(&dir, src);
    let native = run_native_exe_stdout(&dir);
    assert_eq!(native, vm.to_string());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0114_i1_slice_and_index_boundary_clamping() {
    let src = r#"
import std::Bytes
import std::ByteString

pub main :: Int
main = okEmpty * 1000000 + okClamp * 100000 + okRev * 10000 + idxNeg * 1000 + idxOob * 100 + idx0 * 10 + idx2
  where {
    emptyBs = ByteString.empty
    bs = ByteString.pack [0, 42, 255]
    b = ByteString.toBytes bs
    emptySlice = ByteString.slice 0 0 emptyBs
    clamped = ByteString.slice (-2) 10 bs
    reversed = ByteString.slice 3 1 bs
    okEmpty = (ByteString.length emptyBs == 0 && ByteString.null emptyBs && ByteString.length emptySlice == 0) ? 1 : 0
    okClamp = (ByteString.length clamped == 3 && Bytes.length (Bytes.slice (-5) 2 b) == 2) ? 1 : 0
    okRev = (ByteString.length reversed == 0 && Bytes.length (Bytes.slice 2 1 b) == 0) ? 1 : 0
    idxNeg = case ByteString.index bs (-1) of { Nothing -> 1; Just _ -> 0 }
    idxOob = case Bytes.index b 3 of { Nothing -> 1; Just _ -> 0 }
    idx0 = case ByteString.index bs 0 of { Just v -> (v == 0) ? 1 : 0; Nothing -> 0 }
    idx2 = case ByteString.index bs 2 of { Just v -> (v == 255) ? 1 : 0; Nothing -> 0 }
  }
"#;
    assert_no_byte_text_builtins(src);
    let interp = eval_interp_int(src);
    let vm = eval_vm_int(src);
    assert_eq!(interp, vm);
    assert_eq!(vm, BigInt::from_i64(1111111));

    let dir = unique_temp_dir("i1_clamp");
    write_project(&dir, src);
    let native = run_native_exe_stdout(&dir);
    assert_eq!(native, vm.to_string());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0114_i2_text_utf8_multibyte_and_lenient_decode() {
    let src = r#"
import std::ByteString
import std::Text
import std::Text::Encoding

pub main :: Int
main = okEmpty * 10000000 + okHeadEmpty * 1000000 + okLen * 100000 + okSlice * 10000 + okIdx * 1000 + okStrict * 100 + okRoundtrip * 10 + okLenient
  where {
    emptyT = Text.empty
    t = Text.pack "aé界🚀"
    t2 = Text.take 2 t
    t3 = Text.drop 2 t
    enc = Text.Encoding.encodeUtf8 t
    bad1 = ByteString.pack [255, 97]
    bad2 = ByteString.pack [231, 149]
    okEmpty = (Text.length emptyT == 0 && ByteString.length (Text.Encoding.encodeUtf8 emptyT) == 0) ? 1 : 0
    okHeadEmpty = case Text.head emptyT of { Nothing -> 1; Just _ -> 0 }
    okLen = (Text.length t == 4 && ByteString.length enc == 10) ? 1 : 0
    okSlice = (Text.unpack t2 == "aé" && Text.unpack t3 == "界🚀") ? 1 : 0
    okIdx = case Text.index t 2 of { Just ch -> (ch == '界') ? 1 : 0; Nothing -> 0 }
    okStrict = case Text.Encoding.decodeUtf8 bad1 of { Nothing -> 1; Just _ -> 0 }
    okRoundtrip = case Text.Encoding.decodeUtf8 enc of { Just dec -> (Text.unpack dec == "aé界🚀") ? 1 : 0; Nothing -> 0 }
    len1 = Text.Encoding.decodeUtf8Lenient bad1
    len2 = Text.Encoding.decodeUtf8Lenient bad2
    okLenient = (Text.unpack len1 == "\u{FFFD}a" && Text.unpack len2 == "\u{FFFD}") ? 1 : 0
  }
"#;
    assert_no_byte_text_builtins(src);
    let interp = eval_interp_int(src);
    let vm = eval_vm_int(src);
    assert_eq!(interp, vm);
    assert_eq!(vm, BigInt::from_i64(11111111));

    let dir = unique_temp_dir("i2_text");
    write_project(&dir, src);
    let native = run_native_exe_stdout(&dir);
    assert_eq!(native, vm.to_string());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0114_i3_haskell_boundary_builtins_lowered_without_builtin_call() {
    let src = r#"
import std::Bytes
import std::ByteString
import std::Text
import std::Text::Encoding

hsBoundarySim :: Text -> Int -> Int -> Text
hsBoundarySim t off len = Text.Encoding.decodeUtf8Lenient (ByteString.slice off (off + len) (ByteString.fromBytes (ByteString.toBytes (Text.Encoding.encodeUtf8 t))))

pub main :: Int
main = (Text.unpack out == "界") ? 0 : 1
  where {
    out = hsBoundarySim (Text.pack "ab界cd") 2 3
  }
"#;
    assert_no_byte_text_builtins(src);
    let dir = unique_temp_dir("i3_boundary");
    write_project(&dir, src);
    let native = run_native_exe_stdout(&dir);
    assert_eq!(native, "0");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0114_a2_native_exe_and_wasm_parity() {
    let src = r#"
import std::Bytes
import std::ByteString
import std::Text
import std::Text::Encoding

isSpaceOrA :: Char -> Bool
isSpaceOrA c = c == ' ' || c == 'a'

pub main :: Int
main = (Text.unpack rep == "hello,emet"
        && Text.unpack revT == "b"
        && ByteString.length bs == 10
        && Text.count (Text.pack "e") rep == 3) ? 42 : 99
  where {
    t = Text.strip (Text.pack "  hello world  ")
    ws = Text.words t
    joined = Text.intercalate (Text.pack ",") ws
    rep = Text.replace (Text.pack "world") (Text.pack "emet") joined
    bs = Text.Encoding.encodeUtf8 rep
    revT = Text.reverse (Text.dropWhile isSpaceOrA (Text.pack "aaab"))
  }
"#;
    assert_no_byte_text_builtins(src);
    let interp = eval_interp_int(src);
    let vm = eval_vm_int(src);
    assert_eq!(interp, BigInt::from_i64(42));
    assert_eq!(vm, BigInt::from_i64(42));

    let dir = unique_temp_dir("a2_parity");
    write_project(&dir, src);
    let native = run_native_exe_stdout(&dir);
    assert_eq!(native, "42");
    assert_eq!(run_wasm_main(&dir), "42");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0114_a2_extended_text_bytestring_and_closure_parity() {
    let src = r#"
import std::List
import std::ByteString
import std::Text

bumpChar :: Char -> Char
bumpChar 'a' = 'b'
bumpChar c = c

stepText :: Char -> Int -> Int
stepText c acc = acc * 10 + (c == 'é' ? 2 : 1)

isComma :: Nat -> Bool
isComma b = b == 44

pub main :: Int
main = (okText ? 10000 : 0) + (okBs ? 1000 : 0) + (okOrd ? 100 : 0) + (okShow ? 10 : 0) + (okClosure ? 1 : 0)
  where {
    ls = Text.lines (Text.pack "a\nb\n")
    ul = Text.unlines ls
    cks = Text.chunksOf 2 (Text.pack "abcd")
    sp = Text.splitOn (Text.pack "::") (Text.pack "x::y::z")
    bo = Text.breakOn (Text.pack ":") (Text.pack "k:v")
    boe = Text.breakOnEnd (Text.pack ":") (Text.pack "a:b:c")
    jl = Text.justifyLeft 4 '_' (Text.pack "hi")
    jr = Text.justifyRight 4 '_' (Text.pack "hi")
    jc = Text.center 4 '_' (Text.pack "hi")
    fr = Text.foldr stepText 0 (Text.pack "aéb")
    mp = Text.map bumpChar (Text.pack "aba")
    okText = Text.unpack ul == "a\nb\n"
          && List.length cks == 2
          && List.length sp == 3
          && Text.unpack (fst bo) == "k"
          && Text.unpack (snd bo) == ":v"
          && Text.unpack (fst boe) == "a:b:"
          && Text.unpack (snd boe) == "c"
          && Text.unpack jl == "hi__"
          && Text.unpack jr == "__hi"
          && Text.unpack jc == "_hi_"
          && fr == 121
          && Text.unpack mp == "bbb"
    bsParts = ByteString.split 44 (ByteString.pack [1, 44, 2])
    bsPart = ByteString.partition isComma (ByteString.pack [1, 44, 2])
    okBs = List.length bsParts == 2
        && ByteString.length (fst bsPart) == 1
        && ByteString.length (snd bsPart) == 2
        && (case ByteString.uncons (ByteString.pack [9, 8]) of { Just p -> fst p == 9 && ByteString.length (snd p) == 1; Nothing -> False })
        && (case ByteString.unsnoc (ByteString.pack [9, 8]) of { Just p -> snd p == 8 && ByteString.length (fst p) == 1; Nothing -> False })
    okOrd = (compare (Text.pack "a") (Text.pack "b") < 0)
         && (case Ord.ordering (ByteString.pack [1, 2]) (ByteString.pack [1, 3]) of { LT -> True; _ -> False })
         && (case Text.compareLength (Text.pack "ab") 3 of { LT -> True; _ -> False })
    okShow = show (Text.pack "a\n\"") == "\"a\\n\\\"\""
          && show (ByteString.pack [1, 2]) == "ByteString [1, 2]"
    lens = List.map Text.length [Text.pack "a", Text.pack "aé"]
    okClosure = List.length lens == 2
  }
"#;
    assert_no_byte_text_builtins(src);
    let interp = eval_interp_int(src);
    let vm = eval_vm_int(src);
    assert_eq!(interp, BigInt::from_i64(11111));
    assert_eq!(vm, BigInt::from_i64(11111));

    let dir = unique_temp_dir("a2_ext");
    write_project(&dir, src);
    let native = run_native_exe_stdout(&dir);
    assert_eq!(native, "11111");
    assert_eq!(run_wasm_main(&dir), "11111");
    let _ = fs::remove_dir_all(&dir);
}
