#![no_main]

use emet::runtime::dns::{DnsConfig, HostsTable, decode_message, read_name};
use emet_fuzz::{ByteCursor, MAX_FUZZ_LEN, lossy_utf8_capped};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let data = &data[..data.len().min(MAX_FUZZ_LEN)];
    let mut cursor = ByteCursor::new(data);
    let start_pos = usize::from(cursor.take_u16_le());
    let rest = cursor.rest();

    let _ = decode_message(data);
    let mut pos0 = 0usize;
    let _ = read_name(data, &mut pos0);
    if !rest.is_empty() {
        let mut pos = start_pos % rest.len();
        let _ = read_name(rest, &mut pos);
    }

    let text = lossy_utf8_capped(data);
    let _ = DnsConfig::parse_resolv_conf(&text);
    let _ = HostsTable::parse(&text);
});
