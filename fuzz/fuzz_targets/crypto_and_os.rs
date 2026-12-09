#![no_main]

use emet::runtime::crypto::{
    aes128_gcm_open, chacha20_poly1305_open, ecdsa_p256_sha256_verify, ecdsa_p384_sha384_verify,
    ed25519_verify, parse_der_uint, rsa_pkcs1v15_sha256_verify, rsa_pss_sha256_verify,
};
use emet::runtime::os::{
    checked_timespec_nanos, parse_elf64_vdso_gettimeofday, parse_elf64_vdso_symbol,
    validate_linux_openat_args,
};
use emet_fuzz::{ByteCursor, MAX_FUZZ_LEN};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let data = &data[..data.len().min(MAX_FUZZ_LEN)];
    let _ = parse_der_uint(data);
    let _ = parse_elf64_vdso_gettimeofday(data);
    let _ = parse_elf64_vdso_symbol(data, "__vdso_gettimeofday", Some("LINUX_2.6"));
    let _ = validate_linux_openat_args(data);

    let mut cursor = ByteCursor::new(data);
    let sec = cursor.take_u64_le() as i64;
    let nsec = cursor.take_u64_le() as i64;
    let _ = checked_timespec_nanos(sec, nsec);

    let key32: [u8; 32] = cursor.take_array();
    let key16: [u8; 16] = cursor.take_array();
    let nonce12: [u8; 12] = cursor.take_array();
    let aad = cursor.take_len_prefixed(256);
    let msg = cursor.take_len_prefixed(512);
    let pubkey = cursor.take_len_prefixed(256);
    let modulus = cursor.take_len_prefixed(1024);
    let exponent = cursor.take_len_prefixed(32);
    let rest = cursor.rest();

    let _ = chacha20_poly1305_open(&key32, &nonce12, aad, rest);
    let _ = aes128_gcm_open(&key16, &nonce12, aad, rest);
    let _ = ecdsa_p256_sha256_verify(pubkey, msg, rest);
    let _ = ecdsa_p384_sha384_verify(pubkey, msg, rest);
    let _ = ed25519_verify(&key32, msg, rest);
    let _ = rsa_pkcs1v15_sha256_verify(modulus, exponent, msg, rest);
    let _ = rsa_pss_sha256_verify(modulus, exponent, msg, rest);
});
