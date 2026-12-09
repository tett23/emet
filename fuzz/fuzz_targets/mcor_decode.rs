#![no_main]

use emet::compiler::mcore_ir::{
    FrontendCoreModule, MCORE_MAX_EXPR_DEPTH, parse_frontend_core_binary,
};
use emet_fuzz::MAX_FUZZ_LEN;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let data = &data[..data.len().min(MAX_FUZZ_LEN)];

    if let Ok(module) = parse_frontend_core_binary(data) {
        let _ = module.validate();
        let _ = module.validate_expr_depth(MCORE_MAX_EXPR_DEPTH);
        let _ = module.to_binary_bytes();
    }

    let _ = FrontendCoreModule::from_binary_bytes(data);
});
