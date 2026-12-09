#![no_main]

use emet::diagnostic::DiagnosticBag;
use emet::peg_json::{decode_peg_auto, decode_peg_cbor, decode_peg_json, peg_ast_to_module};
use emet_fuzz::{MAX_FUZZ_LEN, lossy_utf8_capped};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let data = &data[..data.len().min(MAX_FUZZ_LEN)];
    let text = lossy_utf8_capped(data);

    let _ = decode_peg_json(&text);
    let _ = decode_peg_cbor(data);

    if let Ok(peg) = decode_peg_auto(data) {
        let mut bag = DiagnosticBag::new();
        let _ = peg_ast_to_module("fuzz.emet", &peg, &mut bag);
    }
});
