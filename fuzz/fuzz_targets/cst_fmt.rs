#![no_main]

use emet::cst::fuzz_cst_format;
use emet_fuzz::MAX_FUZZ_LEN;
use libfuzzer_sys::fuzz_target;

// Emet ADR 0070: an arbitrary peg-hs syntax tree in CBOR through `cst_to_module` and the
// formatter. The body lives in `emet::cst::fuzz_cst_format`, which the tests also call.
fuzz_target!(|data: &[u8]| {
    let _ = fuzz_cst_format(&data[..data.len().min(MAX_FUZZ_LEN)]);
});
