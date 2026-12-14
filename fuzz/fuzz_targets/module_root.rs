#![no_main]

use emet::cst::fuzz_module_root;
use emet_fuzz::MAX_FUZZ_LEN;
use libfuzzer_sys::fuzz_target;

// Emet ADR 0074 I2: the root of the syntax tree of any source is `Module`. The body lives in
// `emet::cst::fuzz_module_root`, which the tests also call; without libpeghs it does nothing.
fuzz_target!(|data: &[u8]| {
    let _ = fuzz_module_root(&data[..data.len().min(MAX_FUZZ_LEN)]);
});
