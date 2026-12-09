#![no_main]

use emet::diagnostic::DiagnosticBag;
use emet::fmt::format_source;
use emet::numeric::parse_numeric_literal;
use emet::syntax::{check_literal, parse_module, validate_source_bytes};
use emet_fuzz::{MAX_FUZZ_LEN, lossy_utf8_capped};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let data = &data[..data.len().min(MAX_FUZZ_LEN)];
    let mut val_bag = DiagnosticBag::new();
    let validated = validate_source_bytes("fuzz.emet", data, &mut val_bag);
    let src = validated.unwrap_or_else(|| lossy_utf8_capped(data));

    let mut parse_bag = DiagnosticBag::new();
    let _ = parse_module("fuzz.emet", &src, &mut parse_bag);
    let _ = check_literal(&src);
    let _ = parse_numeric_literal(&src);

    if let Ok(formatted) = format_source("fuzz.emet", &src) {
        let reformatted = format_source("fuzz.emet", &formatted)
            .expect("formatted output must remain valid to format_source");
        assert_eq!(
            formatted, reformatted,
            "format_source must be idempotent on formatted output"
        );
        let mut reparse_bag = DiagnosticBag::new();
        assert!(
            parse_module("fuzz.emet", &formatted, &mut reparse_bag).is_some(),
            "formatted output must parse with parse_module"
        );
    }
});
