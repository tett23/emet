#![no_main]

use std::collections::BTreeMap;

use emet::cbor::encode_cbor;
use emet::embed::lint_project;
use emet::ffi::{
    EmetBytes, emet_buffer_free, emet_call_cbor, emet_compile_cbor, emet_engine_free,
    emet_engine_new, emet_ide_query_cbor, emet_load_memory_project, emet_program_free,
};
use emet::json::JsonValue;
use emet::vfs::MemorySourceProvider;
use emet_fuzz::{ByteCursor, MAX_FUZZ_LEN, lossy_utf8_capped};
use libfuzzer_sys::fuzz_target;

fn minimal_project_cbor() -> Vec<u8> {
    let files = JsonValue::Object(vec![
        (
            "emet.toml".to_owned(),
            JsonValue::String("[package]\nname = \"fuzz_cabi\"\nversion = \"0.1.0\"\n".to_owned()),
        ),
        (
            "src/main.emet".to_owned(),
            JsonValue::String("pub add :: Int -> Int -> Int\nadd x y = x + y\n".to_owned()),
        ),
    ]);
    let cfg = JsonValue::Object(vec![
        (
            "step_limit".to_owned(),
            JsonValue::Number("10000".to_owned()),
        ),
        (
            "max_return_spread".to_owned(),
            JsonValue::Number("4096".to_owned()),
        ),
    ]);
    encode_cbor(&JsonValue::Object(vec![
        ("files".to_owned(), files),
        ("config".to_owned(), cfg),
    ]))
    .expect("encode minimal project CBOR")
}

fuzz_target!(|data: &[u8]| {
    let data = &data[..data.len().min(MAX_FUZZ_LEN)];
    let mut cursor = ByteCursor::new(data);
    let mode = cursor.take_u8();
    let payload = cursor.rest();

    // Exercise Rust embedding VFS/lint entry points.
    let src_text = lossy_utf8_capped(payload);
    let mut files = BTreeMap::new();
    files.insert("emet.toml".to_owned(), src_text.clone());
    files.insert("src/main.emet".to_owned(), src_text);
    let _ = MemorySourceProvider::from_files(files.clone());
    let _ = lint_project(&files);

    unsafe {
        let eng = emet_engine_new();
        assert!(!eng.is_null(), "emet_engine_new returned null");

        // 1. Fuzz emet_load_memory_project with arbitrary CBOR bytes.
        let mut raw_prog = std::ptr::null_mut();
        let mut raw_diag = EmetBytes::empty();
        let rc_raw_load = emet_load_memory_project(
            eng,
            payload.as_ptr(),
            payload.len(),
            &mut raw_prog,
            &mut raw_diag,
        );
        assert_ne!(rc_raw_load, -1, "emet_load_memory_project caught panic");
        emet_buffer_free(raw_diag);
        emet_program_free(raw_prog);

        // 2. Fuzz emet_ide_query_cbor with arbitrary CBOR bytes.
        let mut ide_resp = EmetBytes::empty();
        let rc_ide = emet_ide_query_cbor(eng, payload.as_ptr(), payload.len(), &mut ide_resp);
        assert_ne!(rc_ide, -1, "emet_ide_query_cbor caught panic");
        emet_buffer_free(ide_resp);

        // 3. Load minimal valid EmetProgram and fuzz emet_call_cbor / emet_compile_cbor.
        let min_proj = minimal_project_cbor();
        let mut prog = std::ptr::null_mut();
        let mut diag = EmetBytes::empty();
        let rc_load =
            emet_load_memory_project(eng, min_proj.as_ptr(), min_proj.len(), &mut prog, &mut diag);
        emet_buffer_free(diag);
        if rc_load == 0 && !prog.is_null() {
            // Raw CBOR into emet_call_cbor.
            let mut call_resp = EmetBytes::empty();
            let rc_call = emet_call_cbor(prog, payload.as_ptr(), payload.len(), &mut call_resp);
            assert_ne!(rc_call, -1, "emet_call_cbor caught panic on raw payload");
            emet_buffer_free(call_resp);

            // Structured bounded call into emet_call_cbor.
            let structured_call = encode_cbor(&JsonValue::Object(vec![
                (
                    "fn".to_owned(),
                    JsonValue::String(if mode & 1 == 0 {
                        "add".to_owned()
                    } else {
                        lossy_utf8_capped(payload)
                    }),
                ),
                (
                    "args".to_owned(),
                    JsonValue::Array(vec![
                        JsonValue::Number(i64::from(cursor.take_u16_le()).to_string()),
                        JsonValue::Number(i64::from(cursor.take_u16_le()).to_string()),
                    ]),
                ),
                (
                    "config".to_owned(),
                    JsonValue::Object(vec![
                        (
                            "step_limit".to_owned(),
                            JsonValue::Number("10000".to_owned()),
                        ),
                        (
                            "max_return_spread".to_owned(),
                            JsonValue::Number("4096".to_owned()),
                        ),
                    ]),
                ),
            ]))
            .expect("encode structured call");
            let mut call_resp2 = EmetBytes::empty();
            let rc_call2 = emet_call_cbor(
                prog,
                structured_call.as_ptr(),
                structured_call.len(),
                &mut call_resp2,
            );
            assert_ne!(
                rc_call2, -1,
                "emet_call_cbor caught panic on structured call"
            );
            emet_buffer_free(call_resp2);

            // Raw CBOR into emet_compile_cbor.
            let mut art = EmetBytes::empty();
            let mut comp_resp = EmetBytes::empty();
            let rc_comp = emet_compile_cbor(
                prog,
                payload.as_ptr(),
                payload.len(),
                &mut art,
                &mut comp_resp,
            );
            assert_ne!(rc_comp, -1, "emet_compile_cbor caught panic");
            emet_buffer_free(art);
            emet_buffer_free(comp_resp);
        }
        emet_program_free(prog);
        emet_engine_free(eng);
    }
});
