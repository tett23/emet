#![no_main]

use emet::runtime::x509::{CertPool, Certificate};
use emet_fuzz::{ByteCursor, MAX_FUZZ_LEN, lossy_utf8_capped};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let data = &data[..data.len().min(MAX_FUZZ_LEN)];
    let mut cursor = ByteCursor::new(data);
    let host_bytes = cursor.take_len_prefixed(256);
    let host = lossy_utf8_capped(host_bytes);
    let body = cursor.rest();

    if let Ok(cert) = Certificate::from_der(data) {
        let _ = cert.spki_sha256();
        let _ = cert.verify_hostname(&host);
        let _ = cert.verify_hostname("example.com");
    }
    if let Ok(cert) = Certificate::from_der(body) {
        let _ = cert.verify_hostname(&host);
    }

    let pem_text = lossy_utf8_capped(data);
    let _ = Certificate::from_pem(&pem_text);
    let mut pool = CertPool::new();
    let _ = pool.add_pem(&pem_text);
});
