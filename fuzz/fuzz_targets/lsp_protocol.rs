#![no_main]

use emet::json::parse_json;
use emet::lsp::{LspServer, lsp_pos_to_utf8_offset, recover_parsed_prefix, utf8_offset_to_lsp_pos};
use emet_fuzz::{ByteCursor, MAX_FUZZ_LEN, lossy_utf8_capped};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let data = &data[..data.len().min(MAX_FUZZ_LEN)];
    let mut cursor = ByteCursor::new(data);
    let raw_off1 = usize::from(cursor.take_u16_le());
    let raw_off2 = usize::from(cursor.take_u16_le());
    let text = lossy_utf8_capped(cursor.rest());

    let off1 = raw_off1.min(text.len());
    let off2 = raw_off2.min(text.len());
    let (lo, hi) = if off1 <= off2 {
        (off1, off2)
    } else {
        (off2, off1)
    };

    let pos_lo = utf8_offset_to_lsp_pos(&text, lo);
    let pos_hi = utf8_offset_to_lsp_pos(&text, hi);
    assert!(
        pos_lo <= pos_hi,
        "utf8_offset_to_lsp_pos must be monotonic: {lo} -> {pos_lo:?}, {hi} -> {pos_hi:?}"
    );

    let back_lo = lsp_pos_to_utf8_offset(&text, pos_lo.0, pos_lo.1);
    let back_hi = lsp_pos_to_utf8_offset(&text, pos_hi.0, pos_hi.1);
    assert!(back_lo <= text.len() && text.is_char_boundary(back_lo));
    assert!(back_hi <= text.len() && text.is_char_boundary(back_hi));
    assert!(
        back_lo <= back_hi,
        "lsp_pos_to_utf8_offset must be monotonic"
    );

    let _ = recover_parsed_prefix("file:///fuzz.emet", &text);

    if let Ok(msg) = parse_json(&text) {
        let mut server = LspServer::new();
        let _ = server.handle_message(&msg);
    }
});
