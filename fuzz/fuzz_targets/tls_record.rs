#![no_main]

use std::sync::OnceLock;

use emet::runtime::tls::{
    ServerSigningKey, TlsClientConfig, TlsConnection, TlsRecord, TlsServerOptions, TlsVersion,
};
use emet::runtime::x509::{CertBuilderParams, CertPool, Certificate, build_test_cert_and_key};
use emet_fuzz::{MAX_FUZZ_LEN, MemStream};
use libfuzzer_sys::fuzz_target;

const SERVER_SCALAR: [u8; 32] = [7u8; 32];

fn server_cert() -> &'static Certificate {
    static CERT: OnceLock<Certificate> = OnceLock::new();
    CERT.get_or_init(|| {
        build_test_cert_and_key(&CertBuilderParams {
            subject_cn: "example.com".to_owned(),
            issuer_cn: "example.com".to_owned(),
            serial: 1,
            not_before: 1_600_000_000,
            not_after: 1_900_000_000,
            is_ca: false,
            max_path_len: None,
            san_dns: vec!["example.com".to_owned()],
            ekus: vec![],
            subject_scalar: SERVER_SCALAR,
            issuer_scalar: SERVER_SCALAR,
        })
    })
}

fuzz_target!(|data: &[u8]| {
    let data = &data[..data.len().min(MAX_FUZZ_LEN)];

    let _ = TlsRecord::decode_with_limit(data, MAX_FUZZ_LEN);

    let roots = CertPool::new();
    let _ = TlsConnection::connect(
        MemStream::new(data),
        TlsClientConfig {
            server_name: "example.com".to_owned(),
            roots: &roots,
            min_version: TlsVersion::Tls12,
            max_version: TlsVersion::Tls13,
            current_time_secs: 1_700_000_000,
        },
    );

    let _ = TlsConnection::accept_with_options(
        MemStream::new(data),
        TlsServerOptions {
            cert_chain: vec![server_cert().clone()],
            signing_key: ServerSigningKey::EcP256(SERVER_SCALAR),
            min_version: TlsVersion::Tls12,
            max_version: TlsVersion::Tls13,
        },
    );
});
