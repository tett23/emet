#![no_main]

use emet::json::{parse_json, parse_json_with_max_depth, render_json};
use emet_fuzz::{MAX_FUZZ_LEN, lossy_utf8_capped};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let data = &data[..data.len().min(MAX_FUZZ_LEN)];

    if let Ok(s) = std::str::from_utf8(data) {
        if let Ok(val) = parse_json(s) {
            let rendered = render_json(&val);
            let reparsed = parse_json(&rendered).expect("rendered JSON must re-parse");
            assert_eq!(reparsed, val, "JSON roundtrip mismatch");
        }
        let _ = parse_json_with_max_depth(s, 16);
    }

    let lossy = lossy_utf8_capped(data);
    if let Ok(val) = parse_json(&lossy) {
        let rendered = render_json(&val);
        let reparsed = parse_json(&rendered).expect("rendered lossy JSON must re-parse");
        assert_eq!(reparsed, val, "lossy JSON roundtrip mismatch");
    }
});
