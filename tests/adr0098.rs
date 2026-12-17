use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use emet::cbor::{encode_cbor, parse_cbor};
use emet::compiler::{
    BuildConfig, TargetTriple, compile_and_run_compiled, compile_module_to_artifacts,
};
use emet::diagnostic::DiagnosticBag;
use emet::embed::{ConcurrencyMode, EmbedCompileOptions, EmbedEmitKind, EmbedEngine};
use emet::eval::EvalConfig;
use emet::ffi::{
    EmetBytes, emet_buffer_free, emet_compile_cbor, emet_engine_free, emet_engine_new,
    emet_load_memory_project, emet_program_free,
};
use emet::json::JsonValue;
use emet::run_cli;
use emet::syntax::parse_module;

fn unique_temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!(
        "emet_adr0098_{label}_{}_{nanos}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn read_u32_leb(bytes: &[u8], pos: &mut usize) -> Option<u32> {
    let mut result = 0u32;
    let mut shift = 0u32;
    loop {
        let b = *bytes.get(*pos)?;
        *pos += 1;
        result |= u32::from(b & 0x7F) << shift;
        if b & 0x80 == 0 {
            return Some(result);
        }
        shift += 7;
        if shift >= 35 {
            return None;
        }
    }
}

/// Returns `Some(true)` if the Wasm Memory section (id 5) declares a `shared` memory (`0x03`),
/// `Some(false)` if it declares non-shared memory (`0x00` or `0x01`), or `None` if no Memory section.
fn wasm_memory_is_shared(wasm: &[u8]) -> Option<bool> {
    if wasm.len() < 8 || &wasm[..8] != b"\0asm\x01\x00\x00\x00" {
        return None;
    }
    let mut pos = 8usize;
    while pos < wasm.len() {
        let sec_id = wasm[pos];
        pos += 1;
        let sec_len = usize::try_from(read_u32_leb(wasm, &mut pos)?).ok()?;
        let sec_end = pos.checked_add(sec_len)?;
        if sec_end > wasm.len() {
            return None;
        }
        if sec_id == 5 {
            let mut inner = pos;
            let count = read_u32_leb(wasm, &mut inner)?;
            if count == 0 {
                return None;
            }
            let flags = *wasm.get(inner)?;
            return Some((flags & 0x02) != 0);
        }
        pos = sec_end;
    }
    None
}

fn run_wasm_main(wasm: &[u8], shared: bool) -> Option<String> {
    let wasmtime_bin = std::env::var_os("EMET_WASMTIME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("wasmtime"));
    let dir = unique_temp_dir("wasm_run");
    let wasm_path = dir.join("prog.wasm");
    fs::write(&wasm_path, wasm).expect("write wasm");
    let mut cmd = Command::new(&wasmtime_bin);
    cmd.arg("run");
    if shared {
        cmd.arg("-W")
            .arg("threads=y")
            .arg("-W")
            .arg("shared-memory=y");
    }
    cmd.arg("--invoke").arg("main").arg(&wasm_path);
    let out = cmd.output();
    let _ = fs::remove_dir_all(&dir);
    let Ok(output) = out else {
        return None;
    };
    assert!(
        output.status.success(),
        "wasmtime failed (shared={shared}): {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Some(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn run_cli_captured(args: &[&str]) -> (i32, String, String) {
    let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_cli(&owned, &mut out, &mut err);
    (
        code,
        String::from_utf8_lossy(&out).into_owned(),
        String::from_utf8_lossy(&err).into_owned(),
    )
}

#[test]
fn adr0098_i1_multithread_compile_option_and_shared_wasm() {
    assert_eq!(
        BuildConfig::default().concurrency,
        ConcurrencyMode::SingleThread
    );
    assert_eq!(
        EmbedCompileOptions::default().concurrency,
        ConcurrencyMode::SingleThread
    );

    let src = "\
pub data Pair = Pair Int Int

pub sumPair :: Pair -> Int
sumPair p = case p of {
  Pair a b -> a + b
}

pub fib :: Int -> Int
fib n = n <= 1 ? n : fib (n - 1) + fib (n - 2)

pub main :: Int
main = sumPair (Pair (fib 10) 7)
";
    let mut bag = DiagnosticBag::new();
    let module = parse_module("adr0098_i1.emet", src, &mut bag).expect("parse module");
    assert!(!bag.has_errors(false));

    let st_cfg = BuildConfig {
        target: TargetTriple::Wasm32UnknownUnknown,
        ..BuildConfig::default()
    };
    let mt_cfg = BuildConfig {
        target: TargetTriple::Wasm32UnknownUnknown,
        concurrency: ConcurrencyMode::MultiThread,
        ..BuildConfig::default()
    };

    let st_art = compile_module_to_artifacts("adr0098_i1.emet", src, &module, &st_cfg)
        .expect("SingleThread compile");
    let mt_art = compile_module_to_artifacts("adr0098_i1.emet", src, &module, &mt_cfg)
        .expect("MultiThread compile");

    assert_eq!(
        wasm_memory_is_shared(&st_art.wasm),
        Some(false),
        "SingleThread Wasm must not emit shared memory"
    );
    assert_eq!(
        wasm_memory_is_shared(&mt_art.wasm),
        Some(true),
        "MultiThread Wasm must emit shared memory (0x03)"
    );

    let vm_st = compile_and_run_compiled(
        "adr0098_i1.emet",
        src,
        "main",
        vec![],
        &EvalConfig::default(),
        &st_cfg,
    )
    .expect("SingleThread mSSA VM run");
    let vm_mt = compile_and_run_compiled(
        "adr0098_i1.emet",
        src,
        "main",
        vec![],
        &EvalConfig::default(),
        &mt_cfg,
    )
    .expect("MultiThread mSSA VM run");
    assert_eq!(vm_st.value, vm_mt.value);

    if let (Some(out_st), Some(out_mt)) = (
        run_wasm_main(&st_art.wasm, false),
        run_wasm_main(&mt_art.wasm, true),
    ) {
        assert_eq!(out_st, "62");
        assert_eq!(out_mt, out_st);
    }

    // CLI `--concurrency multi-thread` and `--concurrency single-thread`
    let dir = unique_temp_dir("cli_concurrency");
    let in_file = dir.join("main.emet");
    let out_mt_cli = dir.join("mt.wasm");
    let out_st_cli = dir.join("st.wasm");
    fs::write(&in_file, src).expect("write source");

    let (code_mt, _, err_mt) = run_cli_captured(&[
        "build",
        in_file.to_str().expect("utf8"),
        "--concurrency",
        "multi-thread",
        "-o",
        out_mt_cli.to_str().expect("utf8"),
    ]);
    assert_eq!(code_mt, 0, "CLI multi-thread build failed: {err_mt}");
    let cli_mt_bytes = fs::read(&out_mt_cli).expect("read mt.wasm");
    assert_eq!(wasm_memory_is_shared(&cli_mt_bytes), Some(true));

    let (code_st, _, err_st) = run_cli_captured(&[
        "build",
        in_file.to_str().expect("utf8"),
        "--concurrency",
        "single-thread",
        "-o",
        out_st_cli.to_str().expect("utf8"),
    ]);
    assert_eq!(code_st, 0, "CLI single-thread build failed: {err_st}");
    let cli_st_bytes = fs::read(&out_st_cli).expect("read st.wasm");
    assert_eq!(wasm_memory_is_shared(&cli_st_bytes), Some(false));

    let (bad_code, _, bad_err) = run_cli_captured(&[
        "build",
        in_file.to_str().expect("utf8"),
        "--concurrency",
        "bogus-mode",
        "-o",
        out_st_cli.to_str().expect("utf8"),
    ]);
    assert_eq!(bad_code, 2, "invalid --concurrency must exit with 2");
    assert!(bad_err.contains("concurrency"));
    let _ = fs::remove_dir_all(&dir);

    // EmbedCompileOptions and C ABI `"concurrency": "multi_thread"` | `"single_thread"`
    let mut files = BTreeMap::new();
    files.insert(
        "emet.toml".to_owned(),
        "[package]\nname = \"adr0098_embed\"\nversion = \"0.1.0\"\n".to_owned(),
    );
    files.insert("src/main.emet".to_owned(), src.to_owned());

    let engine = EmbedEngine::new();
    let embed_mt = engine
        .compile_memory_project(
            &files,
            &EmbedCompileOptions {
                target: TargetTriple::Wasm32UnknownUnknown,
                emit: EmbedEmitKind::Auto,
                concurrency: ConcurrencyMode::MultiThread,
                ..EmbedCompileOptions::default()
            },
        )
        .expect("embed compile multi-thread");
    assert_eq!(wasm_memory_is_shared(&embed_mt.wasm), Some(true));

    let files_cbor = encode_cbor(&JsonValue::Object(
        files
            .into_iter()
            .map(|(k, v)| (k, JsonValue::String(v)))
            .collect(),
    ))
    .expect("encode files");
    let req_mt_cbor = encode_cbor(&JsonValue::Object(vec![
        (
            "target".into(),
            JsonValue::String("wasm32-unknown-unknown".into()),
        ),
        ("emit".into(), JsonValue::String("wasm".into())),
        (
            "concurrency".into(),
            JsonValue::String("multi_thread".into()),
        ),
    ]))
    .expect("encode mt req");
    let req_st_cbor = encode_cbor(&JsonValue::Object(vec![
        (
            "target".into(),
            JsonValue::String("wasm32-unknown-unknown".into()),
        ),
        ("emit".into(), JsonValue::String("wasm".into())),
        (
            "concurrency".into(),
            JsonValue::String("single_thread".into()),
        ),
    ]))
    .expect("encode st req");

    unsafe {
        let eng = emet_engine_new();
        assert!(!eng.is_null());
        let mut prog = std::ptr::null_mut();
        let mut diag = EmetBytes::empty();
        assert_eq!(
            emet_load_memory_project(
                eng,
                files_cbor.as_ptr(),
                files_cbor.len(),
                &mut prog,
                &mut diag,
            ),
            0
        );
        emet_buffer_free(diag);

        let mut out_art_mt = EmetBytes::empty();
        let mut out_resp_mt = EmetBytes::empty();
        assert_eq!(
            emet_compile_cbor(
                prog,
                req_mt_cbor.as_ptr(),
                req_mt_cbor.len(),
                &mut out_art_mt,
                &mut out_resp_mt,
            ),
            0
        );
        let resp_mt = parse_cbor(std::slice::from_raw_parts(out_resp_mt.ptr, out_resp_mt.len))
            .expect("parse mt resp");
        assert_eq!(resp_mt.get("ok").and_then(JsonValue::as_bool), Some(true));
        let mt_bytes = std::slice::from_raw_parts(out_art_mt.ptr, out_art_mt.len);
        assert_eq!(wasm_memory_is_shared(mt_bytes), Some(true));
        emet_buffer_free(out_art_mt);
        emet_buffer_free(out_resp_mt);

        let mut out_art_st = EmetBytes::empty();
        let mut out_resp_st = EmetBytes::empty();
        assert_eq!(
            emet_compile_cbor(
                prog,
                req_st_cbor.as_ptr(),
                req_st_cbor.len(),
                &mut out_art_st,
                &mut out_resp_st,
            ),
            0
        );
        let resp_st = parse_cbor(std::slice::from_raw_parts(out_resp_st.ptr, out_resp_st.len))
            .expect("parse st resp");
        assert_eq!(resp_st.get("ok").and_then(JsonValue::as_bool), Some(true));
        let st_bytes = std::slice::from_raw_parts(out_art_st.ptr, out_art_st.len);
        assert_eq!(wasm_memory_is_shared(st_bytes), Some(false));
        emet_buffer_free(out_art_st);
        emet_buffer_free(out_resp_st);

        emet_program_free(prog);
        emet_engine_free(eng);
    }
}

#[test]
fn adr0098_i2_parallel_project_parse_matches_sequential() {
    let mut files = BTreeMap::new();
    files.insert(
        "emet.toml".to_owned(),
        "[package]\nname = \"adr0098_par_parse\"\nversion = \"0.1.0\"\n".to_owned(),
    );

    let mut imports = String::new();
    let mut sum_terms = Vec::new();
    for idx in 1..=8 {
        files.insert(
            format!("src/mod{idx}.emet"),
            format!(
                "\
pub data Box{idx} = Box{idx} Int

pub val{idx} :: Int -> Int
val{idx} x = case Box{idx} x of {{
  Box{idx} y -> y + {idx}
}}
"
            ),
        );
        imports.push_str(&format!("import package::mod{idx}::{{val{idx}}}\n"));
        sum_terms.push(format!("val{idx} {idx}"));
    }
    files.insert(
        "src/main.emet".to_owned(),
        format!(
            "{imports}\npub main :: Int\nmain = {}\n",
            sum_terms.join(" + ")
        ),
    );

    let engine = EmbedEngine::new();
    let par = engine
        .load_memory_project(&files)
        .expect("parallel project load");
    let seq = engine
        .load_memory_project_with_parallel_parse(&files, false)
        .expect("sequential project load");

    assert_eq!(par.parsed_modules(), seq.parsed_modules());
    assert_eq!(par.exports(), seq.exports());
    let par_res = par.call_function("main", vec![]).expect("par call main");
    let seq_res = seq.call_function("main", vec![]).expect("seq call main");
    assert_eq!(par_res, seq_res);

    // Verify deterministic diagnostic order when multiple modules have errors.
    let mut err_files = BTreeMap::new();
    err_files.insert(
        "emet.toml".to_owned(),
        "[package]\nname = \"adr0098_par_err\"\nversion = \"0.1.0\"\n".to_owned(),
    );
    let mut err_imports = String::new();
    for idx in 1..=8 {
        let body = if idx % 2 == 0 {
            format!("pub bad{idx} :: Int\nbad{idx} = \"not an int\"\n")
        } else {
            format!("pub broken{idx} = case\n")
        };
        err_files.insert(format!("src/err{idx}.emet"), body);
        err_imports.push_str(&format!("import package::err{idx} ()\n"));
    }
    err_files.insert(
        "src/main.emet".to_owned(),
        format!("{err_imports}\npub main :: Int\nmain = 0\n"),
    );

    let par_err = engine
        .load_memory_project(&err_files)
        .expect_err("parallel project load with errors");
    let seq_err = engine
        .load_memory_project_with_parallel_parse(&err_files, false)
        .expect_err("sequential project load with errors");
    assert_eq!(par_err.resolve(), seq_err.resolve());
}
