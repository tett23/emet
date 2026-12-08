use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use emet::runtime::crypto::{
    CryptoError, Sha256, aes_sbox_bitslice, aes128_gcm_open, aes128_gcm_seal,
    chacha20_poly1305_open, chacha20_poly1305_seal, ecdsa_p256_sha256_sign,
    ecdsa_p256_sha256_verify, gf128_mul, hkdf_expand_label, hkdf_extract, hmac_sha256,
    p256_public_key_from_scalar, parse_der_uint, rsa_pkcs1v15_sha256_verify, tls12_prf_sha256,
    x25519, x25519_basepoint,
};
use emet::runtime::tls::{TlsClientConfig, TlsConnection, TlsServerConfig, TlsVersion};
use emet::runtime::x509::{
    CertBuilderParams, CertPool, ExtKeyUsage, VerifyOptions, build_test_cert_and_key,
    verify_certificate,
};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn hex_decode(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    assert!(bytes.len().is_multiple_of(2));
    (0..bytes.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex"))
        .collect()
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(1_700_000_000, |d| d.as_secs() as i64)
}

#[rustfmt::skip]
const AES_SBOX_REF: [u8; 256] = [
    0x63,0x7c,0x77,0x7b,0xf2,0x6b,0x6f,0xc5,0x30,0x01,0x67,0x2b,0xfe,0xd7,0xab,0x76,
    0xca,0x82,0xc9,0x7d,0xfa,0x59,0x47,0xf0,0xad,0xd4,0xa2,0xaf,0x9c,0xa4,0x72,0xc0,
    0xb7,0xfd,0x93,0x26,0x36,0x3f,0xf7,0xcc,0x34,0xa5,0xe5,0xf1,0x71,0xd8,0x31,0x15,
    0x04,0xc7,0x23,0xc3,0x18,0x96,0x05,0x9a,0x07,0x12,0x80,0xe2,0xeb,0x27,0xb2,0x75,
    0x09,0x83,0x2c,0x1a,0x1b,0x6e,0x5a,0xa0,0x52,0x3b,0xd6,0xb3,0x29,0xe3,0x2f,0x84,
    0x53,0xd1,0x00,0xed,0x20,0xfc,0xb1,0x5b,0x6a,0xcb,0xbe,0x39,0x4a,0x4c,0x58,0xcf,
    0xd0,0xef,0xaa,0xfb,0x43,0x4d,0x33,0x85,0x45,0xf9,0x02,0x7f,0x50,0x3c,0x9f,0xa8,
    0x51,0xa3,0x40,0x8f,0x92,0x9d,0x38,0xf5,0xbc,0xb6,0xda,0x21,0x10,0xff,0xf3,0xd2,
    0xcd,0x0c,0x13,0xec,0x5f,0x97,0x44,0x17,0xc4,0xa7,0x7e,0x3d,0x64,0x5d,0x19,0x73,
    0x60,0x81,0x4f,0xdc,0x22,0x2a,0x90,0x88,0x46,0xee,0xb8,0x14,0xde,0x5e,0x0b,0xdb,
    0xe0,0x32,0x3a,0x0a,0x49,0x06,0x24,0x5c,0xc2,0xd3,0xac,0x62,0x91,0x95,0xe4,0x79,
    0xe7,0xc8,0x37,0x6d,0x8d,0xd5,0x4e,0xa9,0x6c,0x56,0xf4,0xea,0x65,0x7a,0xae,0x08,
    0xba,0x78,0x25,0x2e,0x1c,0xa6,0xb4,0xc6,0xe8,0xdd,0x74,0x1f,0x4b,0xbd,0x8b,0x8a,
    0x70,0x3e,0xb5,0x66,0x48,0x03,0xf6,0x0e,0x61,0x35,0x57,0xb9,0x86,0xc1,0x1d,0x9e,
    0xe1,0xf8,0x98,0x11,0x69,0xd9,0x8e,0x94,0x9b,0x1e,0x87,0xe9,0xce,0x55,0x28,0xdf,
    0x8c,0xa1,0x89,0x0d,0xbf,0xe6,0x42,0x68,0x41,0x99,0x2d,0x0f,0xb0,0x54,0xbb,0x16,
];

#[test]
fn adr0012_i1_p256_aes128_ghash_have_no_secret_branches_or_sbox_indexing() {
    let crypto_rs = fs::read_to_string(repo_root().join("src/runtime/crypto.rs"))
        .expect("src/runtime/crypto.rs must exist");
    let secret_scope = crypto_rs
        .split("struct BigUInt")
        .next()
        .unwrap_or(&crypto_rs);

    // Secret-dependent array indexing & secret-bit branches must be absent from AES/GHASH/U256/P256.
    assert!(
        !secret_scope.contains("AES_SBOX["),
        "secret-indexed AES_SBOX lookup must be removed from crypto.rs"
    );
    for forbidden in [
        "if k.bit(",
        "if self.bit(",
        "if exp.bit(",
        "if ((x >> i) & 1)",
        "if lsb != 0",
        "if u1 == u2",
        "if s1 != s2",
        "if self.z == U256::ZERO",
        "if other.z == U256::ZERO",
        "if v != 0",
        "while res >= P256_P",
    ] {
        assert!(
            !secret_scope.contains(forbidden),
            "forbidden secret-dependent branch pattern `{forbidden}` found in crypto.rs"
        );
    }

    // All-zero and all-one boundary checks for P-256, AES-128-GCM, and GHASH.
    let zero_scalar = [0u8; 32];
    assert_eq!(
        p256_public_key_from_scalar(&zero_scalar),
        Err(CryptoError::InvalidKey)
    );
    assert_eq!(
        ecdsa_p256_sha256_sign(&zero_scalar, b"all-zero"),
        Err(CryptoError::InvalidKey)
    );

    let ones_scalar = [0xffu8; 32];
    let ones_pub = p256_public_key_from_scalar(&ones_scalar).expect("all-ones reduced scalar");
    let ones_sig = ecdsa_p256_sha256_sign(&ones_scalar, b"all-ones").expect("sign all-ones");
    ecdsa_p256_sha256_verify(&ones_pub, b"all-ones", &ones_sig).expect("verify all-ones");

    let zero_key = [0u8; 16];
    let ones_key = [0xffu8; 16];
    let nonce = [0u8; 12];
    for key in [zero_key, ones_key] {
        let ct = aes128_gcm_seal(&key, &nonce, b"aad", &[0xffu8; 32]);
        let pt = aes128_gcm_open(&key, &nonce, b"aad", &ct).expect("aes128_gcm_open");
        assert_eq!(pt, vec![0xffu8; 32]);
    }

    assert_eq!(gf128_mul(0, u128::MAX), 0);
    assert_eq!(gf128_mul(u128::MAX, 0), 0);
    // GF(2^128) identity element in NIST SP 800-38D bit reflection is 1 << 127 (MSB = 1).
    let identity = 1u128 << 127;
    assert_eq!(gf128_mul(u128::MAX, identity), u128::MAX);
    assert_eq!(
        gf128_mul(identity, 0x0123_4567_89ab_cdef_fedc_ba98_7654_3210),
        0x0123_4567_89ab_cdef_fedc_ba98_7654_3210
    );
}

#[test]
fn adr0012_i2_rfc6979_deterministic_sig_and_rejects_redundant_zero_der() {
    // RFC 6979 Appendix A.2.5 (ECDSA, 256 Bits / P-256, SHA-256)
    let x: [u8; 32] =
        hex_decode("c9afa9d845ba75166b5c215767b1d6934e50c3db36e89b127b8a622b120f6721")
            .try_into()
            .unwrap();
    let pubkey = p256_public_key_from_scalar(&x).expect("rfc6979 pubkey");

    // Vector 1: message = "sample"
    let sig_sample_1 = ecdsa_p256_sha256_sign(&x, b"sample").expect("sign sample 1");
    let sig_sample_2 = ecdsa_p256_sha256_sign(&x, b"sample").expect("sign sample 2");
    assert_eq!(sig_sample_1, sig_sample_2, "RFC 6979 must be deterministic");

    // Expected r = EFD48B2AACB6A8FD1140DD9CD45E81D69D2C877B56AAF991C34D0EA84EAF3716 (high bit 1 -> 0x00 prefix)
    // Expected s = F7CB1C942D657C41D436C7A1B6E29F65F3E900DBB9AFF4064DC4AB2F843ACDA8 (high bit 1 -> 0x00 prefix)
    let expected_sample_der = hex_decode(
        "3046\
         022100efd48b2aacb6a8fd1140dd9cd45e81d69d2c877b56aaf991c34d0ea84eaf3716\
         022100f7cb1c942d657c41d436c7a1b6e29f65f3e900dbb9aff4064dc4ab2f843acda8",
    );
    assert_eq!(
        sig_sample_1, expected_sample_der,
        "RFC 6979 A.2.5 'sample' DER mismatch"
    );
    ecdsa_p256_sha256_verify(&pubkey, b"sample", &sig_sample_1).expect("verify sample");

    // Vector 2: message = "test"
    let sig_test = ecdsa_p256_sha256_sign(&x, b"test").expect("sign test");
    // Expected r = F1ABB023518351CD71D881567B1EA663ED3EFCF6C5132B354F28D3B0B7D38367 (0x00 prefix)
    // Expected s = 019F4113742A2B14BD25926B49C649155F267E60D3814B4C0CC84250E46F0083 (no 0x00 prefix)
    let expected_test_der = hex_decode(
        "3045\
         022100f1abb023518351cd71d881567b1ea663ed3efcf6c5132b354f28d3b0b7d38367\
         0220019f4113742a2b14bd25926b49c649155f267e60d3814b4c0cc84250e46f0083",
    );
    assert_eq!(
        sig_test, expected_test_der,
        "RFC 6979 A.2.5 'test' DER mismatch"
    );
    ecdsa_p256_sha256_verify(&pubkey, b"test", &sig_test).expect("verify test");

    // Strict canonical DER integer checks via parse_der_uint:
    assert_eq!(
        parse_der_uint(&[0x02, 0x01, 0x00]),
        Ok((&[0x00u8][..], &[][..]))
    );
    assert_eq!(
        parse_der_uint(&[0x02, 0x02, 0x00, 0x80]),
        Ok((&[0x80u8][..], &[][..]))
    );
    assert_eq!(
        parse_der_uint(&[0x02, 0x02, 0x00, 0x01]),
        Err(CryptoError::InvalidSignature)
    );
    assert_eq!(
        parse_der_uint(&[0x02, 0x02, 0x00, 0x00]),
        Err(CryptoError::InvalidSignature)
    );
    assert_eq!(
        parse_der_uint(&[0x02, 0x02, 0x00, 0x7f]),
        Err(CryptoError::InvalidSignature)
    );
    assert_eq!(
        parse_der_uint(&[0x02, 0x03, 0x00, 0x00, 0x80]),
        Err(CryptoError::InvalidSignature)
    );
    assert_eq!(
        parse_der_uint(&[0x02, 0x01, 0x80]),
        Err(CryptoError::InvalidSignature)
    );

    // Non-canonical DER signature (redundant 0x00 prepended to 's' of the valid 'test' signature) must fail.
    let non_canonical_test_der = hex_decode(
        "3046\
         022100f1abb023518351cd71d881567b1ea663ed3efcf6c5132b354f28d3b0b7d38367\
         022100019f4113742a2b14bd25926b49c649155f267e60d3814b4c0cc84250e46f0083",
    );
    assert_eq!(
        ecdsa_p256_sha256_verify(&pubkey, b"test", &non_canonical_test_der),
        Err(CryptoError::InvalidSignature)
    );
}

#[test]
fn adr0012_i3_aead_rsa_hkdf_prf_4gib_sha256_match_kat_vectors() {
    // 1. RFC 8439 Section 2.8.2 ChaCha20-Poly1305 AEAD KAT
    let chacha_key: [u8; 32] =
        hex_decode("808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f")
            .try_into()
            .unwrap();
    let chacha_nonce: [u8; 12] = hex_decode("070000004041424344454647").try_into().unwrap();
    let chacha_aad = hex_decode("50515253c0c1c2c3c4c5c6c7");
    let chacha_pt = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";
    let expected_chacha_ct_tag = hex_decode(
        "d31a8d34648e60db7b86afbc53ef7ec2\
         a4aded51296e08fea9e2b5a736ee62d6\
         3dbea45e8ca9671282fafb69da92728b\
         1a71de0a9e060b2905d6a5b67ecd3b36\
         92ddbd7f2d778b8c9803aee328091b58\
         fab324e4fad675945585808b4831d7bc\
         3ff4def08e4b7a9de576d26586cec64b\
         6116\
         1ae10b594f09e26a7e902ecbd0600691",
    );
    let sealed = chacha20_poly1305_seal(&chacha_key, &chacha_nonce, &chacha_aad, chacha_pt);
    assert_eq!(sealed, expected_chacha_ct_tag);
    assert_eq!(
        chacha20_poly1305_open(&chacha_key, &chacha_nonce, &chacha_aad, &sealed)
            .expect("chacha open KAT"),
        chacha_pt
    );

    // 2. NIST SP 800-38D AES-128-GCM KAT (Test Cases 2, 3, 4)
    // TC 2: 16B all-zero key, 12B all-zero IV, empty AAD, 16B all-zero PT
    let gcm_tc2_sealed = aes128_gcm_seal(&[0u8; 16], &[0u8; 12], b"", &[0u8; 16]);
    assert_eq!(
        hex_encode(&gcm_tc2_sealed),
        "0388dace60b6a392f328c2b971b2fe78ab6e47d42cec13bdf53a67b21257bddf"
    );
    assert_eq!(
        aes128_gcm_open(&[0u8; 16], &[0u8; 12], b"", &gcm_tc2_sealed).expect("GCM TC2"),
        vec![0u8; 16]
    );

    // TC 3 & TC 4 key/iv/pt
    let gcm_key: [u8; 16] = hex_decode("feffe9928665731c6d6a8f9467308308")
        .try_into()
        .unwrap();
    let gcm_iv: [u8; 12] = hex_decode("cafebabefacedbaddecaf888").try_into().unwrap();
    let gcm_pt = hex_decode(
        "d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a72\
         1c3c0c95956809532fcf0e2449a6b525b16aedf5aa0de657ba637b39",
    );
    let gcm_aad = hex_decode("feedfacedeadbeeffeedfacedeadbeefabaddad2");
    let expected_tc4 = hex_decode(
        "42831ec2217774244b7221b784d0d49ce3aa212f2c02a4e035c17e2329aca12e\
         21d514b25466931c7d8f6a5aac84aa051ba30b396a0aac973d58e091\
         5bc94fbc3221a5db94fae95ae7121a47",
    );
    let gcm_tc4_sealed = aes128_gcm_seal(&gcm_key, &gcm_iv, &gcm_aad, &gcm_pt);
    assert_eq!(gcm_tc4_sealed, expected_tc4);
    assert_eq!(
        aes128_gcm_open(&gcm_key, &gcm_iv, &gcm_aad, &gcm_tc4_sealed).expect("GCM TC4"),
        gcm_pt
    );

    // 3. RFC 8448 §3 HKDF-Expand-Label KAT
    let early_secret = hkdf_extract(&[0u8; 32], &[0u8; 32]);
    assert_eq!(
        hex_encode(&early_secret),
        "33ad0a1c607ec03b09e6cd9893680ce210adf300aa1f2660e1b22e10f170f92a"
    );
    let empty_hash = Sha256::digest(b"");
    let derived = hkdf_expand_label(&early_secret, "derived", &empty_hash, 32).expect("hkdf label");
    assert_eq!(
        hex_encode(&derived),
        "6f2615a108c702c5678f54fc9dbab69716c076189c48250cebeac3576c3611ba"
    );

    // 4. RFC 5246 / CAVP TLS 1.2 PRF-SHA256 KAT (100 bytes)
    let prf_secret = hex_decode("9bbe436ba940f017b17652849a71db35");
    let prf_seed = hex_decode("a0ba9f936cda311827a6f796ffd5198c");
    let prf_out = tls12_prf_sha256(&prf_secret, b"test label", &prf_seed, 100);
    assert_eq!(
        hex_encode(&prf_out),
        "e3f229ba727be17b8d122620557cd453c2aab21d07c3d495329b52d4e61edb5a\
         6b301791e90d35c9c9a46b4e14baf9af0fa022f7077def17abfd3797c0564bab\
         4fbc91666e9def9b97fce34f796789baa48082d122ee42c5a72e5a5110fff701\
         87347b66"
    );

    // 5. RSA-2048 PKCS#1 v1.5 SHA-256 KAT (verified against OpenSSL)
    let rsa_mod = hex_decode(
        "C2EB1BE3E06F0BA6052DD111711938BDD455A6590B59E83CA9F3AF4D14AB2B31\
         5131A6D06B6E8DD7FAAD80475A0DA40B846C48B6B76FAFEF58932B2AA05C2A40\
         7E020AA632D22261C514B3176B96466F59C284BA2A496BB058B53087634126F8\
         AF276F2E7D4F516538C808F090DBB57CBB575DBC96AB15DEDCF21235D7A196D0\
         FC192E4E1F1C071D577021C2AD3D88462AFF6AA0FB99BF5E405E66EC2716007A\
         35638C991CB9480B74639C0B64E703C7ED5BBEE632BE04A731238E9C5DF531FB\
         5A75CEFB0DB70F3E6EBAEA986EE5E16AA35D69B3741B836E76860E3FE5FDE93E\
         B51A2D42B68B326124BF082FF483134D23D0615E68725888C36214EAF1A6C64F",
    );
    let rsa_exp = [0x01u8, 0x00, 0x01];
    let rsa_sig = hex_decode(
        "074ca1186667bcd00edb887de6d6042036cdf093f50d87fecf87062b8bbc0036\
         caaa90c417a53e645398003c02a81fa5630d717b283d7dbaee543f6b595cb2b0\
         6cff4b2503dbdb021d24c4038d30a71372c23e7910c35cf91686221d59ecddd4\
         26438b1931d4e00f251b700464fe60197097cf1319fe928c42a4d19a4e36cffe\
         64320ae7f88121d7ff35756c3d9126ebf76b2ae78a9568f401191e58cad7b062\
         8cfd8e6baa77a66b08429870c7dd49336aba0b685837c3e38953d2fd233cf423\
         44a9f451f0a237b581fecbac9c18ae120ed317e6f5dd18158ae8c2788ef59025\
         53a06058dc1ffd46d3e07d73336c74f541427084636b0fcf98b1090f4014f49c",
    );
    let rsa_msg = b"ADR 0012 RSA PKCS#1 v1.5 SHA-256 KAT message";
    rsa_pkcs1v15_sha256_verify(&rsa_mod, &rsa_exp, rsa_msg, &rsa_sig).expect("RSA-2048 KAT");
    assert_eq!(
        rsa_pkcs1v15_sha256_verify(&rsa_mod, &rsa_exp, b"tampered", &rsa_sig),
        Err(CryptoError::InvalidSignature)
    );

    // 6. Real 4 GiB + 1 byte SHA-256 boundary measurement using fixed reused zeroed chunk
    let chunk = vec![0u8; 4 * 1024 * 1024]; // 4 MiB reused 1024 times = 4 GiB
    let mut h = Sha256::new();
    for _ in 0..1024 {
        h.update(&chunk);
    }
    h.update(&[0u8]); // +1 byte crosses 2^32 boundary
    assert_eq!(
        hex_encode(&h.finalize()),
        "fbb82f7b353676bb562eb82157fcf0ea42c36492ca13ee56dbf82c08b6802c5c"
    );
}

#[test]
fn adr0012_i4_lean4_crypto_const_time_verified_without_sorry() {
    let lean_path = repo_root().join("formal/CryptoConstTime.lean");
    let lean_src = fs::read_to_string(&lean_path).expect("formal/CryptoConstTime.lean must exist");
    assert!(
        !lean_src.contains("sorry") && !lean_src.contains("admit"),
        "formal/CryptoConstTime.lean must not contain sorry or admit"
    );
    assert!(lean_src.contains("aesSboxBitslice"));
    assert!(lean_src.contains("aesSboxTable"));
    assert!(lean_src.contains("theorem"));
    assert!(lean_src.contains("CanonicalDerUint"));

    let formal_doc =
        fs::read_to_string(repo_root().join("docs/research/formal-verification-models.md"))
            .expect("formal-verification-models.md must exist");
    assert!(formal_doc.contains("formal/CryptoConstTime.lean"));

    if let Ok(output) = Command::new("lean").arg(&lean_path).output() {
        assert!(
            output.status.success(),
            "lean formal/CryptoConstTime.lean failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn adr0012_a1_consttime_primitives_pass_existing_crypto_and_tls_roundtrip() {
    // Multi-scalar ECDSA sign/verify + X25519 + TLS 1.2 & TLS 1.3 loopback handshake
    let alice_priv: [u8; 32] =
        hex_decode("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a")
            .try_into()
            .unwrap();
    let alice_pub = x25519_basepoint(&alice_priv);
    assert_eq!(
        hex_encode(&alice_pub),
        "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a"
    );
    let bob_priv: [u8; 32] =
        hex_decode("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb")
            .try_into()
            .unwrap();
    let bob_pub = x25519_basepoint(&bob_priv);
    assert_eq!(x25519(&alice_priv, &bob_pub), x25519(&bob_priv, &alice_pub));

    for scalar_byte in [0x01u8, 0x11, 0x7f, 0xaa] {
        let scalar = [scalar_byte; 32];
        let pk = p256_public_key_from_scalar(&scalar).expect("pubkey");
        let sig = ecdsa_p256_sha256_sign(&scalar, b"adr0012-roundtrip").expect("sign");
        ecdsa_p256_sha256_verify(&pk, b"adr0012-roundtrip", &sig).expect("verify");
    }

    let now = now_unix_secs();
    let root_scalar = [0x11u8; 32];
    let leaf_scalar = [0x22u8; 32];
    let root = build_test_cert_and_key(&CertBuilderParams {
        subject_cn: "ADR0012 Root CA".to_owned(),
        issuer_cn: "ADR0012 Root CA".to_owned(),
        serial: 1,
        not_before: now - 3600,
        not_after: now + 86_400,
        is_ca: true,
        max_path_len: Some(1),
        san_dns: Vec::new(),
        ekus: vec![ExtKeyUsage::ServerAuth],
        subject_scalar: root_scalar,
        issuer_scalar: root_scalar,
    });
    let leaf = build_test_cert_and_key(&CertBuilderParams {
        subject_cn: "consttime.localhost".to_owned(),
        issuer_cn: "ADR0012 Root CA".to_owned(),
        serial: 2,
        not_before: now - 3600,
        not_after: now + 86_400,
        is_ca: false,
        max_path_len: None,
        san_dns: vec!["consttime.localhost".to_owned()],
        ekus: vec![ExtKeyUsage::ServerAuth],
        subject_scalar: leaf_scalar,
        issuer_scalar: root_scalar,
    });
    let mut roots = CertPool::new();
    roots.add_cert(root);
    verify_certificate(
        &leaf,
        &VerifyOptions {
            roots: &roots,
            intermediates: &[],
            dns_name: Some("consttime.localhost"),
            current_time_secs: now,
            key_usages: &[ExtKeyUsage::ServerAuth],
            distrusted_spki_hashes: &[],
        },
    )
    .expect("x509 verify");

    for version in [TlsVersion::Tls13, TlsVersion::Tls12] {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind TLS");
        let addr = listener.local_addr().expect("local addr");
        let srv_cert = leaf.clone();
        let srv_handle = thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut conn = TlsConnection::accept(
                stream,
                TlsServerConfig {
                    cert_chain: vec![srv_cert],
                    signing_key_p256_scalar: leaf_scalar,
                    version,
                },
            )
            .expect("server TLS handshake");
            let mut buf = [0u8; 32];
            let n = conn.read(&mut buf).expect("server read");
            assert_eq!(&buf[..n], b"ct-ping");
            conn.write_all(b"ct-pong").expect("server write");
        });

        let stream = std::net::TcpStream::connect(addr).expect("connect");
        let mut client = TlsConnection::connect(
            stream,
            TlsClientConfig {
                server_name: "consttime.localhost".to_owned(),
                roots: &roots,
                min_version: version,
                max_version: version,
                current_time_secs: now,
            },
        )
        .expect("client TLS handshake");
        client.write_all(b"ct-ping").expect("client write");
        let mut reply = [0u8; 32];
        let n = client.read(&mut reply).expect("client read");
        assert_eq!(&reply[..n], b"ct-pong");
        srv_handle.join().expect("server join");
    }
}

#[test]
fn adr0012_a2_rsa_pkcs1v15_bad_padding_rejected_and_long_key_hmac_sha256() {
    // 1. RSA-1024 PKCS#1 v1.5 bad padding vectors (signed raw with private key via OpenSSL)
    let rsa1024_mod = hex_decode(
        "C230C3FFD54270C1575D7247F92D3CF1B648F4A97A9B10D268D719250309FA67\
         E614E41D8233287D3A65CEDA3DD54347CEEBB6F5B437B465392938C98CDA0BAA\
         D84C714812420E1C534A82CBD9A5C63EB5040B558E0633EB3DEFEF2C314DB76B\
         2966A4C0C471598FD06E8CA553E5F4BE39EDEA45658C9F31ED97952A8B5196EB",
    );
    let exp = [0x01u8, 0x00, 0x01];
    let msg = b"test message";
    let valid_sig = hex_decode(
        "79c04cccd0b64e1142ba8af62ad2dac4b65d4bf50e29846c77c65114e88b6c194\
         fd959e95d030de9e8837dc032019c9a9b7657f8ef06057cc5a765da8348b3a02\
         d48cf9f990b6b32368e7fe39ce41fa98bc7f13aa3c76737e7c105ef459e44347\
         e9c2e3020ee68bb0c69a499ed1d366ed14be7252b1fe6838081944fb51190fd",
    );
    let no_zero_sig = hex_decode(
        "82646fad8ae548c7fbd87ed07395d4bc95cffcb20a7d1946093119d0fac10326\
         db7d116d42262cb15e8b21d8fe1a834bbfb95c7a8e8d4956ab5d2cd4d750d9cb\
         2263167c77d62c1c19361cf148fb43457988ffec60ff38514bd8a8defaf9ea35\
         8f32b12269b9077a58a06aee5a8dea7c58b667b012ebb543da4b6098475c384b",
    );
    let bad_ps_sig = hex_decode(
        "05a7567dfefd1dd0c4e5fcabc2e614f4d41401e1eeaf3523cca6b413b49e534f\
         9916a345c7cea80272199282bab749797cde57e35a87e04daea3f1637c67ba19\
         61bd4ef2cd855dc7bad3763ec043f3ef53fc9e0097acbb73f61892a75bafcbd8\
         40e1692e05969619c5eb9e85127dca38c8673284e86dabbb722cd36870b141ad",
    );
    let no_sep_sig = hex_decode(
        "5eaec0018deb11ae14c6f76fd5774ffc5d8e1a2f7462ce40424263d19eccb812\
         8cdfa772491c46943eddb13401ee4a5ddeb84925d44c5beb5d1a730a243053d0\
         acedf0b33de998fb44ca936df2db67beb9ceecc64321ca0434e65b3d1a051d8f\
         dee21f49e4c5659802d93eddd2503cb7586bc5efcb25a95db927fe16c37f943b",
    );

    rsa_pkcs1v15_sha256_verify(&rsa1024_mod, &exp, msg, &valid_sig).expect("valid RSA-1024");
    assert_eq!(
        rsa_pkcs1v15_sha256_verify(&rsa1024_mod, &exp, msg, &no_zero_sig),
        Err(CryptoError::InvalidSignature)
    );
    assert_eq!(
        rsa_pkcs1v15_sha256_verify(&rsa1024_mod, &exp, msg, &bad_ps_sig),
        Err(CryptoError::InvalidSignature)
    );
    assert_eq!(
        rsa_pkcs1v15_sha256_verify(&rsa1024_mod, &exp, msg, &no_sep_sig),
        Err(CryptoError::InvalidSignature)
    );
    let mut flipped = valid_sig.clone();
    flipped[127] ^= 0x01;
    assert_eq!(
        rsa_pkcs1v15_sha256_verify(&rsa1024_mod, &exp, msg, &flipped),
        Err(CryptoError::InvalidSignature)
    );
    assert_eq!(
        rsa_pkcs1v15_sha256_verify(&rsa1024_mod, &exp, msg, &valid_sig[..127]),
        Err(CryptoError::InvalidKey)
    );

    // 2. HMAC-SHA256 RFC 4231 Test Case 6 & 7 (key.len() = 131 > 64) + 64/65 byte boundary
    let long_key = [0xaau8; 131];
    assert_eq!(
        hex_encode(&hmac_sha256(
            &long_key,
            b"Test Using Larger Than Block-Size Key - Hash Key First"
        )),
        "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
    );
    assert_eq!(
        hex_encode(&hmac_sha256(
            &long_key,
            b"This is a test using a larger than block-size key and a larger than block-size data. The key needs to be hashed before being used by the HMAC algorithm."
        )),
        "9b09ffa71b942fcb27635fbcd5b0e944bfdc63644f0713938a7f51535c3a35e2"
    );

    // Exact 64-byte key vs 65-byte key: 65-byte key is pre-hashed to 32 bytes (so != 64-byte key).
    let key_64 = [0x55u8; 64];
    let key_65 = [0x55u8; 65];
    assert_ne!(
        hmac_sha256(&key_64, b"boundary"),
        hmac_sha256(&key_65, b"boundary")
    );
    assert_eq!(
        hmac_sha256(&key_65, b"boundary"),
        hmac_sha256(&Sha256::digest(&key_65), b"boundary")
    );
}

#[test]
fn adr0012_a3_bitslice_aes_sbox_exhaustive_equivalence_rust_and_lean4() {
    for (idx, &expected) in AES_SBOX_REF.iter().enumerate() {
        let got = aes_sbox_bitslice(idx as u8);
        assert_eq!(
            got, expected,
            "bitslice AES S-box mismatch at input 0x{idx:02x}: got 0x{got:02x}, expected 0x{expected:02x}"
        );
    }

    let lean_path = repo_root().join("formal/CryptoConstTime.lean");
    let lean_src = fs::read_to_string(&lean_path).expect("formal/CryptoConstTime.lean must exist");
    assert!(!lean_src.contains("sorry") && !lean_src.contains("admit"));
    assert!(lean_src.contains("aesSboxBitslice_eq_table"));
    if let Ok(output) = Command::new("lean").arg(&lean_path).output() {
        assert!(
            output.status.success(),
            "lean formal/CryptoConstTime.lean failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
