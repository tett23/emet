#![no_main]

use emet::cbor::{encode_cbor, parse_cbor, parse_cbor_with_depth};
use emet_fuzz::MAX_FUZZ_LEN;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let data = &data[..data.len().min(MAX_FUZZ_LEN)];

    if let Ok(val) = parse_cbor(data) {
        let encoded = encode_cbor(&val).expect("valid decoded CBOR must re-encode");
        let reparsed = parse_cbor(&encoded).expect("re-encoded CBOR must re-decode");
        assert_eq!(reparsed, val, "CBOR roundtrip mismatch");
    }

    let _ = parse_cbor_with_depth(data, 16);
});
