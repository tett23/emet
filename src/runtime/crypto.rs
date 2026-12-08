//! Pure-Rust cryptographic primitives independent of OpenSSL and external crates (ADR 0007).
//!
//! Includes:
//! - SHA-256 with `MAX_ASM_SIZE = 65536` chunking and 64-bit state serialization
//! - HMAC-SHA256 (RFC 2104 / RFC 4231) and HKDF-SHA256 (RFC 5869 / RFC 8446)
//! - X25519 (RFC 7748)
//! - ChaCha20-Poly1305 (RFC 8439) and AES-128-GCM (NIST SP 800-38D)
//! - ECDSA P-256 SHA-256 sign/verify and RSA PKCS#1 v1.5 SHA-256 verify

use std::fmt;

/// Maximum chunk size processed per SHA-256 compression batch (`64 KiB`, Go `maxAsmSize`).
pub const MAX_ASM_SIZE: usize = 65_536;

/// Cryptographic verification or AEAD error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CryptoError {
    InvalidLength,
    InvalidState,
    AuthenticationFailed,
    InvalidSignature,
    InvalidKey,
}

impl fmt::Display for CryptoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLength => f.write_str("invalid cryptographic input length"),
            Self::InvalidState => f.write_str("invalid serialized hash state"),
            Self::AuthenticationFailed => f.write_str("AEAD authentication failed"),
            Self::InvalidSignature => f.write_str("invalid cryptographic signature"),
            Self::InvalidKey => f.write_str("invalid cryptographic key"),
        }
    }
}

impl std::error::Error for CryptoError {}

/// Constant-time equality comparison for equal-length slices.
#[must_use]
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

// ============================================================================
// SHA-256 (FIPS 180-4)
// ============================================================================

const SHA256_INIT: [u32; 8] = [
    0x6a09_e667,
    0xbb67_ae85,
    0x3c6e_f372,
    0xa54f_f53a,
    0x510e_527f,
    0x9b05_688c,
    0x1f83_d9ab,
    0x5be0_cd19,
];

const SHA256_K: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

const SHA256_MAGIC: &[u8; 4] = b"sha\x03";

/// Incremental SHA-256 hasher with `MAX_ASM_SIZE = 64 KiB` chunking and binary state serialization.
#[derive(Debug, Clone)]
pub struct Sha256 {
    h: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    /// Creates a new SHA-256 hasher initialized with FIPS 180-4 IV constants.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            h: SHA256_INIT,
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    /// Computes the SHA-256 digest of `data` in a single call.
    #[must_use]
    pub fn digest(data: &[u8]) -> [u8; 32] {
        let mut h = Self::new();
        h.update(data);
        h.finalize()
    }

    /// Feeds `data` into the hasher, splitting large inputs into `MAX_ASM_SIZE` (64 KiB) chunks.
    pub fn update(&mut self, data: &[u8]) {
        for chunk in data.chunks(MAX_ASM_SIZE) {
            self.update_chunk(chunk);
        }
    }

    fn update_chunk(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                compress_sha256_block(&mut self.h, &block);
                self.buf_len = 0;
            }
        }
        let (chunks, rem) = data.as_chunks::<64>();
        for blk in chunks {
            compress_sha256_block(&mut self.h, blk);
        }
        data = rem;
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    /// Finalizes the digest and returns the 32-byte SHA-256 hash.
    #[must_use]
    pub fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.update_chunk(&[0x80]);
        if self.buf_len > 56 {
            let zeros = [0u8; 64];
            let pad = 64 - self.buf_len;
            self.update_chunk(&zeros[..pad]);
        }
        let pad = 56 - self.buf_len;
        if pad > 0 {
            let zeros = [0u8; 56];
            self.update_chunk(&zeros[..pad]);
        }
        self.update_chunk(&bit_len.to_be_bytes());
        let mut out = [0u8; 32];
        for (i, &word) in self.h.iter().enumerate() {
            out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    /// Serializes the internal hash state (compatible with 64-bit `> 4 GiB` byte counts).
    #[must_use]
    pub fn marshal_binary(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(4 + 32 + 64 + 8);
        out.extend_from_slice(SHA256_MAGIC);
        for &word in &self.h {
            out.extend_from_slice(&word.to_be_bytes());
        }
        out.extend_from_slice(&self.buf);
        out.extend_from_slice(&self.total_len.to_be_bytes());
        out
    }

    /// Restores a serialized SHA-256 state created by [`Sha256::marshal_binary`].
    pub fn unmarshal_binary(data: &[u8]) -> Result<Self, CryptoError> {
        if data.len() != 108 || &data[0..4] != SHA256_MAGIC {
            return Err(CryptoError::InvalidState);
        }
        let mut h = [0u32; 8];
        for (i, dst) in h.iter_mut().enumerate() {
            let off = 4 + i * 4;
            *dst = u32::from_be_bytes(data[off..off + 4].try_into().unwrap());
        }
        let mut buf = [0u8; 64];
        buf.copy_from_slice(&data[36..100]);
        let total_len = u64::from_be_bytes(data[100..108].try_into().unwrap());
        let buf_len = (total_len % 64) as usize;
        Ok(Self {
            h,
            buf,
            buf_len,
            total_len,
        })
    }
}

fn compress_sha256_block(state: &mut [u32; 8], block: &[u8; 64]) {
    let mut w = [
        u32::from_be_bytes([block[0], block[1], block[2], block[3]]),
        u32::from_be_bytes([block[4], block[5], block[6], block[7]]),
        u32::from_be_bytes([block[8], block[9], block[10], block[11]]),
        u32::from_be_bytes([block[12], block[13], block[14], block[15]]),
        u32::from_be_bytes([block[16], block[17], block[18], block[19]]),
        u32::from_be_bytes([block[20], block[21], block[22], block[23]]),
        u32::from_be_bytes([block[24], block[25], block[26], block[27]]),
        u32::from_be_bytes([block[28], block[29], block[30], block[31]]),
        u32::from_be_bytes([block[32], block[33], block[34], block[35]]),
        u32::from_be_bytes([block[36], block[37], block[38], block[39]]),
        u32::from_be_bytes([block[40], block[41], block[42], block[43]]),
        u32::from_be_bytes([block[44], block[45], block[46], block[47]]),
        u32::from_be_bytes([block[48], block[49], block[50], block[51]]),
        u32::from_be_bytes([block[52], block[53], block[54], block[55]]),
        u32::from_be_bytes([block[56], block[57], block[58], block[59]]),
        u32::from_be_bytes([block[60], block[61], block[62], block[63]]),
    ];

    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;

    macro_rules! round {
        ($i:expr, $wi:expr) => {{
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[$i])
                .wrapping_add($wi);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }};
    }

    macro_rules! expand_round {
        ($i:expr) => {{
            let w0 = w[$i & 15];
            let w1 = w[($i + 1) & 15];
            let w9 = w[($i + 9) & 15];
            let w14 = w[($i + 14) & 15];
            let s0 = w1.rotate_right(7) ^ w1.rotate_right(18) ^ (w1 >> 3);
            let s1 = w14.rotate_right(17) ^ w14.rotate_right(19) ^ (w14 >> 10);
            let wi = w0.wrapping_add(s0).wrapping_add(w9).wrapping_add(s1);
            w[$i & 15] = wi;
            round!($i, wi);
        }};
    }

    macro_rules! rounds_16 {
        ($base:expr) => {
            expand_round!($base);
            expand_round!($base + 1);
            expand_round!($base + 2);
            expand_round!($base + 3);
            expand_round!($base + 4);
            expand_round!($base + 5);
            expand_round!($base + 6);
            expand_round!($base + 7);
            expand_round!($base + 8);
            expand_round!($base + 9);
            expand_round!($base + 10);
            expand_round!($base + 11);
            expand_round!($base + 12);
            expand_round!($base + 13);
            expand_round!($base + 14);
            expand_round!($base + 15);
        };
    }

    macro_rules! expand_round_last {
        ($i:expr) => {{
            let w0 = w[$i & 15];
            let w1 = w[($i + 1) & 15];
            let w9 = w[($i + 9) & 15];
            let w14 = w[($i + 14) & 15];
            let s0 = w1.rotate_right(7) ^ w1.rotate_right(18) ^ (w1 >> 3);
            let s1 = w14.rotate_right(17) ^ w14.rotate_right(19) ^ (w14 >> 10);
            let wi = w0.wrapping_add(s0).wrapping_add(w9).wrapping_add(s1);
            round!($i, wi);
        }};
    }

    round!(0, w[0]);
    round!(1, w[1]);
    round!(2, w[2]);
    round!(3, w[3]);
    round!(4, w[4]);
    round!(5, w[5]);
    round!(6, w[6]);
    round!(7, w[7]);
    round!(8, w[8]);
    round!(9, w[9]);
    round!(10, w[10]);
    round!(11, w[11]);
    round!(12, w[12]);
    round!(13, w[13]);
    round!(14, w[14]);
    round!(15, w[15]);
    rounds_16!(16);
    rounds_16!(32);
    expand_round!(48);
    expand_round!(49);
    expand_round!(50);
    expand_round!(51);
    expand_round!(52);
    expand_round!(53);
    expand_round!(54);
    expand_round!(55);
    expand_round!(56);
    expand_round!(57);
    expand_round!(58);
    expand_round!(59);
    expand_round!(60);
    expand_round!(61);
    expand_round_last!(62);
    expand_round_last!(63);

    state[0] = state[0].wrapping_add(a);
    state[1] = state[1].wrapping_add(b);
    state[2] = state[2].wrapping_add(c);
    state[3] = state[3].wrapping_add(d);
    state[4] = state[4].wrapping_add(e);
    state[5] = state[5].wrapping_add(f);
    state[6] = state[6].wrapping_add(g);
    state[7] = state[7].wrapping_add(h);
}

// ============================================================================
// HMAC-SHA256 & HKDF-SHA256
// ============================================================================

/// Computes HMAC-SHA256 (RFC 2104).
#[must_use]
pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        let hashed = Sha256::digest(key);
        k_block[..32].copy_from_slice(&hashed);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }

    let mut inner = Sha256::new();
    inner.update(&ipad);
    inner.update(data);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(&opad);
    outer.update(&inner_hash);
    outer.finalize()
}

/// Computes HKDF-Extract using SHA-256 (RFC 5869).
#[must_use]
pub fn hkdf_extract(salt: &[u8], ikm: &[u8]) -> [u8; 32] {
    let zero_salt = [0u8; 32];
    let actual_salt = if salt.is_empty() {
        &zero_salt[..]
    } else {
        salt
    };
    hmac_sha256(actual_salt, ikm)
}

/// Computes HKDF-Expand using SHA-256 (RFC 5869).
pub fn hkdf_expand(prk: &[u8], info: &[u8], len: usize) -> Result<Vec<u8>, CryptoError> {
    if len > 255 * 32 {
        return Err(CryptoError::InvalidLength);
    }
    let mut okm = Vec::with_capacity(len);
    let mut t = Vec::new();
    let mut counter = 1u8;
    while okm.len() < len {
        let mut msg = Vec::with_capacity(t.len() + info.len() + 1);
        msg.extend_from_slice(&t);
        msg.extend_from_slice(info);
        msg.push(counter);
        t = hmac_sha256(prk, &msg).to_vec();
        let take = (len - okm.len()).min(32);
        okm.extend_from_slice(&t[..take]);
        counter = counter.wrapping_add(1);
    }
    Ok(okm)
}

/// Computes TLS 1.3 `HKDF-Expand-Label` using SHA-256 (RFC 8446 §7.1).
pub fn hkdf_expand_label(
    secret: &[u8],
    label: &str,
    context: &[u8],
    len: usize,
) -> Result<Vec<u8>, CryptoError> {
    let full_label = format!("tls13 {label}");
    if full_label.len() > 255 || context.len() > 255 || len > u16::MAX as usize {
        return Err(CryptoError::InvalidLength);
    }
    let mut hkdf_label = Vec::with_capacity(4 + full_label.len() + context.len());
    hkdf_label.extend_from_slice(&(len as u16).to_be_bytes());
    hkdf_label.push(full_label.len() as u8);
    hkdf_label.extend_from_slice(full_label.as_bytes());
    hkdf_label.push(context.len() as u8);
    hkdf_label.extend_from_slice(context);
    hkdf_expand(secret, &hkdf_label, len)
}

/// Computes TLS 1.2 PRF using HMAC-SHA256 (RFC 5246 §5).
pub fn tls12_prf_sha256(secret: &[u8], label: &[u8], seed: &[u8], len: usize) -> Vec<u8> {
    let mut label_seed = Vec::with_capacity(label.len() + seed.len());
    label_seed.extend_from_slice(label);
    label_seed.extend_from_slice(seed);

    let mut out = Vec::with_capacity(len);
    let mut a = hmac_sha256(secret, &label_seed).to_vec();
    while out.len() < len {
        let mut msg = Vec::with_capacity(a.len() + label_seed.len());
        msg.extend_from_slice(&a);
        msg.extend_from_slice(&label_seed);
        let p = hmac_sha256(secret, &msg);
        let take = (len - out.len()).min(32);
        out.extend_from_slice(&p[..take]);
        a = hmac_sha256(secret, &a).to_vec();
    }
    out
}

// ============================================================================
// X25519 (RFC 7748)
// ============================================================================

type Fe25519 = [i64; 16];

fn fe_add(a: &Fe25519, b: &Fe25519) -> Fe25519 {
    let mut o = [0i64; 16];
    for i in 0..16 {
        o[i] = a[i] + b[i];
    }
    o
}

fn fe_sub(a: &Fe25519, b: &Fe25519) -> Fe25519 {
    let mut o = [0i64; 16];
    for i in 0..16 {
        o[i] = a[i] - b[i];
    }
    o
}

fn fe_carry(o: &mut Fe25519) {
    for i in 0..16 {
        o[i] += 1 << 16;
        let c = o[i] >> 16;
        o[(i + 1) * usize::from(i < 15)] += c - 1 + 37 * (c - 1) * i64::from(i == 15);
        o[i] -= c << 16;
    }
}

fn fe_mul(a: &Fe25519, b: &Fe25519) -> Fe25519 {
    let mut t = [0i64; 31];
    for i in 0..16 {
        for j in 0..16 {
            t[i + j] += a[i] * b[j];
        }
    }
    for i in 0..15 {
        t[i] += 38 * t[i + 16];
    }
    let mut o = [0i64; 16];
    o.copy_from_slice(&t[..16]);
    fe_carry(&mut o);
    fe_carry(&mut o);
    o
}

fn fe_sq(a: &Fe25519) -> Fe25519 {
    fe_mul(a, a)
}

fn fe_inv(z: &Fe25519) -> Fe25519 {
    let mut o = *z;
    for a in (0..=253).rev() {
        o = fe_sq(&o);
        if a != 2 && a != 4 {
            o = fe_mul(&o, z);
        }
    }
    o
}

fn fe_cswap(p: &mut Fe25519, q: &mut Fe25519, b: i64) {
    let c = !(b - 1);
    for i in 0..16 {
        let t = c & (p[i] ^ q[i]);
        p[i] ^= t;
        q[i] ^= t;
    }
}

fn fe_from_bytes(s: &[u8; 32]) -> Fe25519 {
    let mut o = [0i64; 16];
    for i in 0..16 {
        o[i] = i64::from(s[2 * i]) + (i64::from(s[2 * i + 1]) << 8);
    }
    o[15] &= 0x7fff;
    o
}

fn fe_to_bytes(inp: &Fe25519) -> [u8; 32] {
    let mut t = *inp;
    fe_carry(&mut t);
    fe_carry(&mut t);
    fe_carry(&mut t);
    let mut m = [0i64; 16];
    for _ in 0..2 {
        m[0] = t[0] - 0xffed;
        for i in 1..15 {
            m[i] = t[i] - 0xffff - ((m[i - 1] >> 16) & 1);
            m[i - 1] &= 0xffff;
        }
        m[15] = t[15] - 0x7fff - ((m[14] >> 16) & 1);
        let b = (m[15] >> 16) & 1;
        m[14] &= 0xffff;
        fe_cswap(&mut t, &mut m, 1 - b);
    }
    let mut out = [0u8; 32];
    for i in 0..16 {
        out[2 * i] = (t[i] & 0xff) as u8;
        out[2 * i + 1] = ((t[i] >> 8) & 0xff) as u8;
    }
    out
}

/// Computes X25519 Diffie-Hellman scalar multiplication (RFC 7748).
#[must_use]
pub fn x25519(scalar: &[u8; 32], u_coord: &[u8; 32]) -> [u8; 32] {
    let mut z = *scalar;
    z[0] &= 248;
    z[31] &= 127;
    z[31] |= 64;

    let x = fe_from_bytes(u_coord);
    let mut a: Fe25519 = [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    let mut b = x;
    let mut c: Fe25519 = [0; 16];
    let mut d: Fe25519 = [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    let a24: Fe25519 = [0xdb41, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

    for i in (0..=254).rev() {
        let r = i64::from((z[i >> 3] >> (i & 7)) & 1);
        fe_cswap(&mut a, &mut b, r);
        fe_cswap(&mut c, &mut d, r);

        let e = fe_add(&a, &c);
        a = fe_sub(&a, &c);
        c = fe_add(&b, &d);
        b = fe_sub(&b, &d);
        d = fe_sq(&e);
        let f = fe_sq(&a);
        a = fe_mul(&c, &a);
        c = fe_mul(&b, &e);
        let e = fe_add(&a, &c);
        a = fe_sub(&a, &c);
        b = fe_sq(&a);
        c = fe_sub(&d, &f);
        a = fe_mul(&c, &a24);
        a = fe_add(&a, &d);
        c = fe_mul(&c, &a);
        a = fe_mul(&d, &f);
        d = fe_mul(&b, &x);
        b = fe_sq(&e);

        fe_cswap(&mut a, &mut b, r);
        fe_cswap(&mut c, &mut d, r);
    }

    let c_inv = fe_inv(&c);
    let res = fe_mul(&a, &c_inv);
    fe_to_bytes(&res)
}

/// Computes the X25519 public key from `scalar` using basepoint `u = 9`.
#[must_use]
pub fn x25519_basepoint(scalar: &[u8; 32]) -> [u8; 32] {
    let mut base = [0u8; 32];
    base[0] = 9;
    x25519(scalar, &base)
}

// ============================================================================
// ChaCha20-Poly1305 (RFC 8439)
// ============================================================================

#[inline]
fn chacha_qr(s: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    s[a] = s[a].wrapping_add(s[b]);
    s[d] = (s[d] ^ s[a]).rotate_left(16);
    s[c] = s[c].wrapping_add(s[d]);
    s[b] = (s[b] ^ s[c]).rotate_left(12);
    s[a] = s[a].wrapping_add(s[b]);
    s[d] = (s[d] ^ s[a]).rotate_left(8);
    s[c] = s[c].wrapping_add(s[d]);
    s[b] = (s[b] ^ s[c]).rotate_left(7);
}

fn chacha20_block(key: &[u8; 32], counter: u32, nonce: &[u8; 12]) -> [u8; 64] {
    let mut state = [0u32; 16];
    state[0] = 0x6170_7865;
    state[1] = 0x3320_646e;
    state[2] = 0x7962_2d32;
    state[3] = 0x6b20_6574;
    for i in 0..8 {
        state[4 + i] = u32::from_le_bytes(key[i * 4..(i + 1) * 4].try_into().unwrap());
    }
    state[12] = counter;
    for i in 0..3 {
        state[13 + i] = u32::from_le_bytes(nonce[i * 4..(i + 1) * 4].try_into().unwrap());
    }

    let mut working = state;
    for _ in 0..10 {
        chacha_qr(&mut working, 0, 4, 8, 12);
        chacha_qr(&mut working, 1, 5, 9, 13);
        chacha_qr(&mut working, 2, 6, 10, 14);
        chacha_qr(&mut working, 3, 7, 11, 15);
        chacha_qr(&mut working, 0, 5, 10, 15);
        chacha_qr(&mut working, 1, 6, 11, 12);
        chacha_qr(&mut working, 2, 7, 8, 13);
        chacha_qr(&mut working, 3, 4, 9, 14);
    }

    let mut out = [0u8; 64];
    for i in 0..16 {
        let w = working[i].wrapping_add(state[i]);
        out[i * 4..(i + 1) * 4].copy_from_slice(&w.to_le_bytes());
    }
    out
}

fn chacha20_xor(key: &[u8; 32], initial_counter: u32, nonce: &[u8; 12], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut counter = initial_counter;
    for chunk in data.chunks(64) {
        let block = chacha20_block(key, counter, nonce);
        for (b, k) in chunk.iter().zip(block.iter()) {
            out.push(b ^ k);
        }
        counter = counter.wrapping_add(1);
    }
    out
}

fn poly1305_mac(key: &[u8; 32], msg: &[u8]) -> [u8; 16] {
    let r0 = u32::from_le_bytes(key[0..4].try_into().unwrap()) & 0x0fff_ffff;
    let r1 = u32::from_le_bytes(key[4..8].try_into().unwrap()) & 0x0fff_fffc;
    let r2 = u32::from_le_bytes(key[8..12].try_into().unwrap()) & 0x0fff_fffc;
    let r3 = u32::from_le_bytes(key[12..16].try_into().unwrap()) & 0x0fff_fffc;

    // Represent r as 26-bit limbs (5 limbs: 26*5 = 130 bits).
    let r_raw =
        (u128::from(r0)) | (u128::from(r1) << 32) | (u128::from(r2) << 64) | (u128::from(r3) << 96);
    let r_limbs = [
        (r_raw & 0x3ff_ffff) as u64,
        ((r_raw >> 26) & 0x3ff_ffff) as u64,
        ((r_raw >> 52) & 0x3ff_ffff) as u64,
        ((r_raw >> 78) & 0x3ff_ffff) as u64,
        ((r_raw >> 104) & 0x3ff_ffff) as u64,
    ];
    let s1 = r_limbs[1] * 5;
    let s2 = r_limbs[2] * 5;
    let s3 = r_limbs[3] * 5;
    let s4 = r_limbs[4] * 5;

    let mut h = [0u64; 5];
    for chunk in msg.chunks(16) {
        let mut block = [0u8; 17];
        block[..chunk.len()].copy_from_slice(chunk);
        block[chunk.len()] = 1;
        let lo = u64::from_le_bytes(block[0..8].try_into().unwrap());
        let hi = u64::from_le_bytes(block[8..16].try_into().unwrap());
        let top = u64::from(block[16]);

        h[0] += lo & 0x3ff_ffff;
        h[1] += (lo >> 26) & 0x3ff_ffff;
        h[2] += ((lo >> 52) | (hi << 12)) & 0x3ff_ffff;
        h[3] += (hi >> 14) & 0x3ff_ffff;
        h[4] += (hi >> 40) | (top << 24);

        let d0 = u128::from(h[0]) * u128::from(r_limbs[0])
            + u128::from(h[1]) * u128::from(s4)
            + u128::from(h[2]) * u128::from(s3)
            + u128::from(h[3]) * u128::from(s2)
            + u128::from(h[4]) * u128::from(s1);
        let d1 = u128::from(h[0]) * u128::from(r_limbs[1])
            + u128::from(h[1]) * u128::from(r_limbs[0])
            + u128::from(h[2]) * u128::from(s4)
            + u128::from(h[3]) * u128::from(s3)
            + u128::from(h[4]) * u128::from(s2);
        let d2 = u128::from(h[0]) * u128::from(r_limbs[2])
            + u128::from(h[1]) * u128::from(r_limbs[1])
            + u128::from(h[2]) * u128::from(r_limbs[0])
            + u128::from(h[3]) * u128::from(s4)
            + u128::from(h[4]) * u128::from(s3);
        let d3 = u128::from(h[0]) * u128::from(r_limbs[3])
            + u128::from(h[1]) * u128::from(r_limbs[2])
            + u128::from(h[2]) * u128::from(r_limbs[1])
            + u128::from(h[3]) * u128::from(r_limbs[0])
            + u128::from(h[4]) * u128::from(s4);
        let d4 = u128::from(h[0]) * u128::from(r_limbs[4])
            + u128::from(h[1]) * u128::from(r_limbs[3])
            + u128::from(h[2]) * u128::from(r_limbs[2])
            + u128::from(h[3]) * u128::from(r_limbs[1])
            + u128::from(h[4]) * u128::from(r_limbs[0]);

        let c = (d0 >> 26) as u64;
        h[0] = (d0 as u64) & 0x3ff_ffff;
        let d1 = d1 + u128::from(c);
        let c = (d1 >> 26) as u64;
        h[1] = (d1 as u64) & 0x3ff_ffff;
        let d2 = d2 + u128::from(c);
        let c = (d2 >> 26) as u64;
        h[2] = (d2 as u64) & 0x3ff_ffff;
        let d3 = d3 + u128::from(c);
        let c = (d3 >> 26) as u64;
        h[3] = (d3 as u64) & 0x3ff_ffff;
        let d4 = d4 + u128::from(c);
        let c = (d4 >> 26) as u64;
        h[4] = (d4 as u64) & 0x3ff_ffff;
        h[0] += c * 5;
        let c = h[0] >> 26;
        h[0] &= 0x3ff_ffff;
        h[1] += c;
    }

    // Final carry propagation + conditional subtract of 2^130 - 5
    let mut c = h[1] >> 26;
    h[1] &= 0x3ff_ffff;
    h[2] += c;
    c = h[2] >> 26;
    h[2] &= 0x3ff_ffff;
    h[3] += c;
    c = h[3] >> 26;
    h[3] &= 0x3ff_ffff;
    h[4] += c;
    c = h[4] >> 26;
    h[4] &= 0x3ff_ffff;
    h[0] += c * 5;
    c = h[0] >> 26;
    h[0] &= 0x3ff_ffff;
    h[1] += c;

    let mut g = [0u64; 5];
    g[0] = h[0].wrapping_add(5);
    c = g[0] >> 26;
    g[0] &= 0x3ff_ffff;
    g[1] = h[1] + c;
    c = g[1] >> 26;
    g[1] &= 0x3ff_ffff;
    g[2] = h[2] + c;
    c = g[2] >> 26;
    g[2] &= 0x3ff_ffff;
    g[3] = h[3] + c;
    c = g[3] >> 26;
    g[3] &= 0x3ff_ffff;
    g[4] = h[4].wrapping_add(c).wrapping_sub(1 << 26);

    let mask = (g[4] >> 63).wrapping_sub(1);
    for i in 0..5 {
        h[i] = (h[i] & !mask) | (g[i] & mask);
    }

    let h_lo = u128::from(h[0])
        | (u128::from(h[1]) << 26)
        | (u128::from(h[2]) << 52)
        | (u128::from(h[3]) << 78)
        | (u128::from(h[4]) << 104);
    let pad = u128::from_le_bytes(key[16..32].try_into().unwrap());
    h_lo.wrapping_add(pad).to_le_bytes()
}

fn poly1305_aead_input(aad: &[u8], ciphertext: &[u8]) -> Vec<u8> {
    let mut mac_data = Vec::with_capacity(aad.len() + ciphertext.len() + 48);
    mac_data.extend_from_slice(aad);
    let aad_pad = (16 - (aad.len() % 16)) % 16;
    mac_data.resize(mac_data.len() + aad_pad, 0);
    mac_data.extend_from_slice(ciphertext);
    let ct_pad = (16 - (ciphertext.len() % 16)) % 16;
    mac_data.resize(mac_data.len() + ct_pad, 0);
    mac_data.extend_from_slice(&(aad.len() as u64).to_le_bytes());
    mac_data.extend_from_slice(&(ciphertext.len() as u64).to_le_bytes());
    mac_data
}

/// Encrypts `plaintext` with ChaCha20-Poly1305 (RFC 8439), returning `ciphertext || tag(16)`.
#[must_use]
pub fn chacha20_poly1305_seal(
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
    plaintext: &[u8],
) -> Vec<u8> {
    let otk: [u8; 32] = chacha20_block(key, 0, nonce)[..32].try_into().unwrap();
    let mut out = chacha20_xor(key, 1, nonce, plaintext);
    let mac_input = poly1305_aead_input(aad, &out);
    let tag = poly1305_mac(&otk, &mac_input);
    out.extend_from_slice(&tag);
    out
}

/// Decrypts and authenticates `ciphertext_and_tag` with ChaCha20-Poly1305 (RFC 8439).
pub fn chacha20_poly1305_open(
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
    ciphertext_and_tag: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    if ciphertext_and_tag.len() < 16 {
        return Err(CryptoError::AuthenticationFailed);
    }
    let (ct, tag) = ciphertext_and_tag.split_at(ciphertext_and_tag.len() - 16);
    let otk: [u8; 32] = chacha20_block(key, 0, nonce)[..32].try_into().unwrap();
    let mac_input = poly1305_aead_input(aad, ct);
    let expected = poly1305_mac(&otk, &mac_input);
    if !ct_eq(&expected, tag) {
        return Err(CryptoError::AuthenticationFailed);
    }
    Ok(chacha20_xor(key, 1, nonce, ct))
}

// ============================================================================
// AES-128-GCM (NIST SP 800-38D)
// ============================================================================

/// Constant-time bitsliced AES S-box (Boyar-Peralta pure combinational bit logic, zero table lookup).
#[must_use]
pub fn aes_sbox_bitslice(input: u8) -> u8 {
    let x0 = (input >> 7) & 1;
    let x1 = (input >> 6) & 1;
    let x2 = (input >> 5) & 1;
    let x3 = (input >> 4) & 1;
    let x4 = (input >> 3) & 1;
    let x5 = (input >> 2) & 1;
    let x6 = (input >> 1) & 1;
    let x7 = input & 1;

    // Top linear transformation
    let y14 = x3 ^ x5;
    let y13 = x0 ^ x6;
    let y9 = x0 ^ x3;
    let y8 = x0 ^ x5;
    let t0 = x1 ^ x2;
    let y1 = t0 ^ x7;
    let y4 = y1 ^ x3;
    let y12 = y13 ^ y14;
    let y2 = y1 ^ x0;
    let y5 = y1 ^ x6;
    let y3 = y5 ^ y8;
    let t1 = x4 ^ y12;
    let y15 = t1 ^ x5;
    let y20 = t1 ^ x1;
    let y6 = y15 ^ x7;
    let y10 = y15 ^ t0;
    let y11 = y20 ^ y9;
    let y7 = x7 ^ y11;
    let y17 = y10 ^ y11;
    let y19 = y10 ^ y8;
    let y16 = t0 ^ y11;
    let y21 = y13 ^ y16;
    let y18 = x0 ^ y16;

    // Non-linear middle layer
    let t2 = y12 & y15;
    let t3 = y3 & y6;
    let t4 = t3 ^ t2;
    let t5 = y4 & x7;
    let t6 = t5 ^ t2;
    let t7 = y13 & y16;
    let t8 = y5 & y1;
    let t9 = t8 ^ t7;
    let t10 = y2 & y7;
    let t11 = t10 ^ t7;
    let t12 = y9 & y11;
    let t13 = y14 & y17;
    let t14 = t13 ^ t12;
    let t15 = y8 & y10;
    let t16 = t15 ^ t12;
    let t17 = t4 ^ t14;
    let t18 = t6 ^ t16;
    let t19 = t9 ^ t14;
    let t20 = t11 ^ t16;
    let t21 = t17 ^ y20;
    let t22 = t18 ^ y19;
    let t23 = t19 ^ y21;
    let t24 = t20 ^ y18;
    let t25 = t21 ^ t22;
    let t26 = t21 & t23;
    let t27 = t24 ^ t26;
    let t28 = t25 & t27;
    let t29 = t28 ^ t22;
    let t30 = t23 ^ t24;
    let t31 = t22 ^ t26;
    let t32 = t31 & t30;
    let t33 = t32 ^ t24;
    let t34 = t23 ^ t33;
    let t35 = t27 ^ t33;
    let t36 = t24 & t35;
    let t37 = t36 ^ t34;
    let t38 = t27 ^ t36;
    let t39 = t29 & t38;
    let t40 = t25 ^ t39;
    let t41 = t40 ^ t37;
    let t42 = t29 ^ t33;
    let t43 = t29 ^ t40;
    let t44 = t33 ^ t37;
    let t45 = t42 ^ t41;
    let z0 = t44 & y15;
    let z1 = t37 & y6;
    let z2 = t33 & x7;
    let z3 = t43 & y16;
    let z4 = t40 & y1;
    let z5 = t29 & y7;
    let z6 = t42 & y11;
    let z7 = t45 & y17;
    let z8 = t41 & y10;
    let z9 = t44 & y12;
    let z10 = t37 & y3;
    let z11 = t33 & y4;
    let z12 = t43 & y13;
    let z13 = t40 & y5;
    let z14 = t29 & y2;
    let z15 = t42 & y9;
    let z16 = t45 & y14;
    let z17 = t41 & y8;

    // Bottom linear transformation (with ^ 1 for affine constant 0x63)
    let t46 = z15 ^ z16;
    let t47 = z10 ^ z11;
    let t48 = z5 ^ z13;
    let t49 = z9 ^ z10;
    let t50 = z2 ^ z12;
    let t51 = z2 ^ z5;
    let t52 = z7 ^ z8;
    let t53 = z0 ^ z3;
    let t54 = z6 ^ z7;
    let t55 = z16 ^ z17;
    let t56 = z12 ^ t48;
    let t57 = t50 ^ t53;
    let t58 = z4 ^ t46;
    let t59 = z3 ^ t54;
    let t60 = t46 ^ t57;
    let t61 = z14 ^ t57;
    let t62 = t52 ^ t58;
    let t63 = t49 ^ t58;
    let t64 = z4 ^ t59;
    let t65 = t61 ^ t62;
    let t66 = z1 ^ t63;
    let s0 = t59 ^ t63;
    let s6 = t56 ^ t62 ^ 1;
    let s7 = t48 ^ t60 ^ 1;
    let t67 = t64 ^ t65;
    let s3 = t53 ^ t66;
    let s4 = t51 ^ t66;
    let s5 = t47 ^ t65;
    let s1 = t64 ^ s3 ^ 1;
    let s2 = t55 ^ t67 ^ 1;

    (s0 << 7) | (s1 << 6) | (s2 << 5) | (s3 << 4) | (s4 << 3) | (s5 << 2) | (s6 << 1) | s7
}

const RCON: [u8; 11] = [
    0x00, 0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0x1b, 0x36,
];

#[inline]
fn xtime(x: u8) -> u8 {
    (x << 1) ^ (0x1b & (((x >> 7) as i8).wrapping_neg() as u8))
}

fn aes128_expand_key(key: &[u8; 16]) -> [[u8; 16]; 11] {
    let mut rk = [[0u8; 16]; 11];
    rk[0] = *key;
    for round in 1..=10 {
        let prev = rk[round - 1];
        let mut next = [0u8; 16];
        let temp = [
            aes_sbox_bitslice(prev[13]) ^ RCON[round],
            aes_sbox_bitslice(prev[14]),
            aes_sbox_bitslice(prev[15]),
            aes_sbox_bitslice(prev[12]),
        ];
        for i in 0..4 {
            next[i] = prev[i] ^ temp[i];
        }
        for i in 4..16 {
            next[i] = prev[i] ^ next[i - 4];
        }
        rk[round] = next;
    }
    rk
}

fn aes128_encrypt_block(rk: &[[u8; 16]; 11], input: &[u8; 16]) -> [u8; 16] {
    let mut s = *input;
    for i in 0..16 {
        s[i] ^= rk[0][i];
    }
    for (round, round_key) in rk.iter().enumerate().skip(1) {
        for b in &mut s {
            *b = aes_sbox_bitslice(*b);
        }
        // ShiftRows
        let tmp = [
            s[0], s[5], s[10], s[15], s[4], s[9], s[14], s[3], s[8], s[13], s[2], s[7], s[12],
            s[1], s[6], s[11],
        ];
        s = tmp;
        if round < 10 {
            for col in 0..4 {
                let c = col * 4;
                let (a0, a1, a2, a3) = (s[c], s[c + 1], s[c + 2], s[c + 3]);
                let t = a0 ^ a1 ^ a2 ^ a3;
                s[c] ^= t ^ xtime(a0 ^ a1);
                s[c + 1] ^= t ^ xtime(a1 ^ a2);
                s[c + 2] ^= t ^ xtime(a2 ^ a3);
                s[c + 3] ^= t ^ xtime(a3 ^ a0);
            }
        }
        for i in 0..16 {
            s[i] ^= round_key[i];
        }
    }
    s
}

/// Constant-time GF(2^128) multiplication used by GHASH (NIST SP 800-38D).
#[must_use]
pub fn gf128_mul(x: u128, y: u128) -> u128 {
    const R: u128 = 0xe100_0000_0000_0000_0000_0000_0000_0000;
    let mut z = 0u128;
    let mut v = y;
    for i in (0..128).rev() {
        let x_bit = (x >> i) & 1;
        let x_mask = 0u128.wrapping_sub(x_bit);
        z ^= v & x_mask;

        let lsb = v & 1;
        let lsb_mask = 0u128.wrapping_sub(lsb);
        v = (v >> 1) ^ (R & lsb_mask);
    }
    z
}

fn ghash(h: u128, aad: &[u8], ct: &[u8]) -> [u8; 16] {
    let mut acc = 0u128;
    for chunk in aad.chunks(16) {
        let mut blk = [0u8; 16];
        blk[..chunk.len()].copy_from_slice(chunk);
        acc = gf128_mul(acc ^ u128::from_be_bytes(blk), h);
    }
    for chunk in ct.chunks(16) {
        let mut blk = [0u8; 16];
        blk[..chunk.len()].copy_from_slice(chunk);
        acc = gf128_mul(acc ^ u128::from_be_bytes(blk), h);
    }
    let mut len_blk = [0u8; 16];
    len_blk[0..8].copy_from_slice(&((aad.len() as u64) * 8).to_be_bytes());
    len_blk[8..16].copy_from_slice(&((ct.len() as u64) * 8).to_be_bytes());
    acc = gf128_mul(acc ^ u128::from_be_bytes(len_blk), h);
    acc.to_be_bytes()
}

fn aes128_ctr_xor(rk: &[[u8; 16]; 11], j0: &[u8; 16], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut ctr = u32::from_be_bytes(j0[12..16].try_into().unwrap());
    let mut block_in = *j0;
    for chunk in data.chunks(16) {
        ctr = ctr.wrapping_add(1);
        block_in[12..16].copy_from_slice(&ctr.to_be_bytes());
        let ks = aes128_encrypt_block(rk, &block_in);
        for (b, k) in chunk.iter().zip(ks.iter()) {
            out.push(b ^ k);
        }
    }
    out
}

/// Encrypts `plaintext` with AES-128-GCM (NIST SP 800-38D), returning `ciphertext || tag(16)`.
#[must_use]
pub fn aes128_gcm_seal(key: &[u8; 16], nonce: &[u8; 12], aad: &[u8], plaintext: &[u8]) -> Vec<u8> {
    let rk = aes128_expand_key(key);
    let h = u128::from_be_bytes(aes128_encrypt_block(&rk, &[0u8; 16]));
    let mut j0 = [0u8; 16];
    j0[..12].copy_from_slice(nonce);
    j0[15] = 1;

    let mut out = aes128_ctr_xor(&rk, &j0, plaintext);
    let s = ghash(h, aad, &out);
    let e0 = aes128_encrypt_block(&rk, &j0);
    let mut tag = [0u8; 16];
    for i in 0..16 {
        tag[i] = s[i] ^ e0[i];
    }
    out.extend_from_slice(&tag);
    out
}

/// Decrypts and authenticates `ciphertext_and_tag` with AES-128-GCM.
pub fn aes128_gcm_open(
    key: &[u8; 16],
    nonce: &[u8; 12],
    aad: &[u8],
    ciphertext_and_tag: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    if ciphertext_and_tag.len() < 16 {
        return Err(CryptoError::AuthenticationFailed);
    }
    let (ct, tag) = ciphertext_and_tag.split_at(ciphertext_and_tag.len() - 16);
    let rk = aes128_expand_key(key);
    let h = u128::from_be_bytes(aes128_encrypt_block(&rk, &[0u8; 16]));
    let mut j0 = [0u8; 16];
    j0[..12].copy_from_slice(nonce);
    j0[15] = 1;

    let s = ghash(h, aad, ct);
    let e0 = aes128_encrypt_block(&rk, &j0);
    let mut expected = [0u8; 16];
    for i in 0..16 {
        expected[i] = s[i] ^ e0[i];
    }
    if !ct_eq(&expected, tag) {
        return Err(CryptoError::AuthenticationFailed);
    }
    Ok(aes128_ctr_xor(&rk, &j0, ct))
}

// ============================================================================
// Pure-Rust 256-bit / Arbitrary-Precision Modular Arithmetic, ECDSA P-256 & RSA
// ============================================================================

/// Big-endian 256-bit unsigned integer represented as 4 `u64` limbs (`limbs[0]` = MSW).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct U256([u64; 4]);

#[inline]
fn ct_is_zero_u64(x: u64) -> u64 {
    let nz = (x | x.wrapping_neg()) >> 63;
    1 ^ nz
}

#[inline]
fn ct_eq_u64(a: u64, b: u64) -> u64 {
    ct_is_zero_u64(a ^ b)
}

fn ct_add_raw(a: U256, b: U256) -> (U256, u64) {
    let mut out = [0u64; 4];
    let mut carry = 0u128;
    for i in (0..4).rev() {
        let sum = u128::from(a.0[i]) + u128::from(b.0[i]) + carry;
        out[i] = sum as u64;
        carry = sum >> 64;
    }
    (U256(out), carry as u64)
}

fn ct_sub_raw(a: U256, b: U256) -> (U256, u64) {
    let mut out = [0u64; 4];
    let mut borrow = 0u64;
    for i in (0..4).rev() {
        let diff = (1u128 << 64) + u128::from(a.0[i]) - u128::from(b.0[i]) - u128::from(borrow);
        out[i] = diff as u64;
        borrow = 1 - ((diff >> 64) as u64);
    }
    (U256(out), borrow)
}

impl U256 {
    const ZERO: Self = Self([0, 0, 0, 0]);
    const ONE: Self = Self([0, 0, 0, 1]);

    fn from_be_bytes(b: &[u8; 32]) -> Self {
        Self([
            u64::from_be_bytes(b[0..8].try_into().unwrap()),
            u64::from_be_bytes(b[8..16].try_into().unwrap()),
            u64::from_be_bytes(b[16..24].try_into().unwrap()),
            u64::from_be_bytes(b[24..32].try_into().unwrap()),
        ])
    }

    fn from_be_slice(slice: &[u8]) -> Result<Self, CryptoError> {
        if slice.len() > 32 {
            return Err(CryptoError::InvalidLength);
        }
        let mut buf = [0u8; 32];
        buf[32 - slice.len()..].copy_from_slice(slice);
        Ok(Self::from_be_bytes(&buf))
    }

    fn to_be_bytes(self) -> [u8; 32] {
        let mut out = [0u8; 32];
        for i in 0..4 {
            out[i * 8..(i + 1) * 8].copy_from_slice(&self.0[i].to_be_bytes());
        }
        out
    }

    #[cfg(test)]
    fn bit(&self, idx: usize) -> bool {
        self.bit_u64(idx) != 0
    }

    #[inline]
    fn bit_u64(&self, idx: usize) -> u64 {
        let limb = 3 - (idx / 64);
        let shift = idx % 64;
        (self.0[limb] >> shift) & 1
    }

    #[inline]
    fn ct_is_zero(self) -> u64 {
        ct_is_zero_u64(self.0[0] | self.0[1] | self.0[2] | self.0[3])
    }

    #[inline]
    fn ct_eq(self, other: Self) -> u64 {
        ct_is_zero_u64(
            (self.0[0] ^ other.0[0])
                | (self.0[1] ^ other.0[1])
                | (self.0[2] ^ other.0[2])
                | (self.0[3] ^ other.0[3]),
        )
    }

    #[inline]
    fn ct_select(when_false: Self, when_true: Self, take_true: u64) -> Self {
        let mask = 0u64.wrapping_sub(take_true & 1);
        Self([
            when_false.0[0] ^ (mask & (when_false.0[0] ^ when_true.0[0])),
            when_false.0[1] ^ (mask & (when_false.0[1] ^ when_true.0[1])),
            when_false.0[2] ^ (mask & (when_false.0[2] ^ when_true.0[2])),
            when_false.0[3] ^ (mask & (when_false.0[3] ^ when_true.0[3])),
        ])
    }

    fn add_mod(self, rhs: Self, m: Self) -> Self {
        let (s, carry) = ct_add_raw(self, rhs);
        let (subbed, borrow) = ct_sub_raw(s, m);
        Self::ct_select(s, subbed, carry | (1 ^ borrow))
    }

    fn sub_mod(self, rhs: Self, m: Self) -> Self {
        let (diff, borrow) = ct_sub_raw(self, rhs);
        let (wrapped, _) = ct_add_raw(diff, m);
        Self::ct_select(diff, wrapped, borrow)
    }

    fn mul_mod(self, rhs: Self, m: Self) -> Self {
        if m == P256_P {
            return mul_mod_p256_p(self, rhs);
        }
        let mut acc = Self::ZERO;
        for i in (0..256).rev() {
            acc = acc.add_mod(acc, m);
            let added = acc.add_mod(rhs, m);
            acc = Self::ct_select(acc, added, self.bit_u64(i));
        }
        acc
    }

    fn pow_mod(self, exp: Self, m: Self) -> Self {
        let mut base = self.mul_mod(Self::ONE, m);
        let mut res = Self::ONE;
        for i in 0..256 {
            let prod = res.mul_mod(base, m);
            res = Self::ct_select(res, prod, exp.bit_u64(i));
            base = base.mul_mod(base, m);
        }
        res
    }

    fn inv_mod_prime(self, p: Self) -> Self {
        // p - 2
        let (p_minus_2, _) = ct_sub_raw(p, Self([0, 0, 0, 2]));
        self.pow_mod(p_minus_2, p)
    }
}

fn mul_mod_p256_p(a: U256, b: U256) -> U256 {
    // 4x4 schoolbook multiplication into little-endian u64 limbs p[0..8].
    let mut p = [0u64; 8];
    for i in 0..4 {
        let ai = u128::from(a.0[3 - i]);
        let mut carry = 0u128;
        for j in 0..4 {
            let bj = u128::from(b.0[3 - j]);
            let prod = ai * bj + u128::from(p[i + j]) + carry;
            p[i + j] = prod as u64;
            carry = prod >> 64;
        }
        p[i + 4] = carry as u64;
    }

    // NIST FIPS 186-4 D.2.3 constant-time reduction for p = 2^256 - 2^224 + 2^192 + 2^96 - 1.
    let mut w = [0i128; 16];
    for i in 0..8 {
        w[2 * i] = i128::from(p[i] & 0xffff_ffff);
        w[2 * i + 1] = i128::from(p[i] >> 32);
    }

    // Unconditionally fold 32-bit words w[15..8] down using 2^256 ≡ 2^224 - 2^192 - 2^96 + 1 (mod P256_P).
    for k in (8..16).rev() {
        let v = w[k];
        w[k] = 0;
        let t = k - 8;
        w[t] += v;
        w[t + 3] -= v;
        w[t + 6] -= v;
        w[t + 7] += v;
    }

    // Four fixed carry-propagation and folding passes are guaranteed to settle carry to 0.
    for _ in 0..4 {
        let mut carry = 0i128;
        for limb in &mut w[..8] {
            let cur = *limb + carry;
            *limb = cur & 0xffff_ffff;
            carry = cur >> 32;
        }
        w[0] += carry;
        w[3] -= carry;
        w[6] -= carry;
        w[7] += carry;
    }

    let res = U256([
        ((w[7] as u64) << 32) | (w[6] as u64),
        ((w[5] as u64) << 32) | (w[4] as u64),
        ((w[3] as u64) << 32) | (w[2] as u64),
        ((w[1] as u64) << 32) | (w[0] as u64),
    ]);
    let (subbed, borrow) = ct_sub_raw(res, P256_P);
    U256::ct_select(subbed, res, borrow)
}

const P256_P: U256 = U256([
    0xffff_ffff_0000_0001,
    0x0000_0000_0000_0000,
    0x0000_0000_ffff_ffff,
    0xffff_ffff_ffff_ffff,
]);

const P256_N: U256 = U256([
    0xffff_ffff_0000_0000,
    0xffff_ffff_ffff_ffff,
    0xbce6_faad_a717_9e84,
    0xf3b9_cac2_fc63_2551,
]);

const P256_B: U256 = U256([
    0x5ac6_35d8_aa3a_93e7,
    0xb3eb_bd55_7698_86bc,
    0x651d_06b0_cc53_b0f6,
    0x3bce_3c3e_27d2_604b,
]);

const P256_GX: U256 = U256([
    0x6b17_d1f2_e12c_4247,
    0xf8bc_e6e5_63a4_40f2,
    0x7703_7d81_2deb_33a0,
    0xf4a1_3945_d898_c296,
]);

const P256_GY: U256 = U256([
    0x4fe3_42e2_fe1a_7f9b,
    0x8ee7_eb4a_7c0f_9e16,
    0x2bce_3357_6b31_5ece,
    0xcbb6_4068_37bf_51f5,
]);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct P256Point {
    x: U256,
    y: U256,
    infinity: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct P256Jac {
    x: U256,
    y: U256,
    z: U256,
}

impl P256Jac {
    const INFINITY: Self = Self {
        x: U256::ONE,
        y: U256::ONE,
        z: U256::ZERO,
    };

    #[inline]
    fn ct_select(when_false: Self, when_true: Self, take_true: u64) -> Self {
        Self {
            x: U256::ct_select(when_false.x, when_true.x, take_true),
            y: U256::ct_select(when_false.y, when_true.y, take_true),
            z: U256::ct_select(when_false.z, when_true.z, take_true),
        }
    }

    fn from_affine(p: P256Point) -> Self {
        let finite = Self {
            x: p.x,
            y: p.y,
            z: U256::ONE,
        };
        Self::ct_select(finite, Self::INFINITY, u64::from(p.infinity))
    }

    fn to_affine(self) -> P256Point {
        let is_inf = self.z.ct_is_zero();
        let z_inv = self.z.inv_mod_prime(P256_P);
        let z_inv2 = z_inv.mul_mod(z_inv, P256_P);
        let z_inv3 = z_inv2.mul_mod(z_inv, P256_P);
        let finite = P256Point {
            x: self.x.mul_mod(z_inv2, P256_P),
            y: self.y.mul_mod(z_inv3, P256_P),
            infinity: false,
        };
        P256Point::ct_select(finite, P256Point::INFINITY, is_inf)
    }

    fn double(self) -> Self {
        let is_inf = self.z.ct_is_zero() | self.y.ct_is_zero();
        let delta = self.z.mul_mod(self.z, P256_P);
        let gamma = self.y.mul_mod(self.y, P256_P);
        let beta = self.x.mul_mod(gamma, P256_P);
        let x_minus_d = self.x.sub_mod(delta, P256_P);
        let x_plus_d = self.x.add_mod(delta, P256_P);
        let t = x_minus_d.mul_mod(x_plus_d, P256_P);
        let alpha = t.add_mod(t, P256_P).add_mod(t, P256_P);
        let beta2 = beta.add_mod(beta, P256_P);
        let beta4 = beta2.add_mod(beta2, P256_P);
        let beta8 = beta4.add_mod(beta4, P256_P);
        let x3 = alpha.mul_mod(alpha, P256_P).sub_mod(beta8, P256_P);
        let y_plus_z = self.y.add_mod(self.z, P256_P);
        let z3 = y_plus_z
            .mul_mod(y_plus_z, P256_P)
            .sub_mod(gamma, P256_P)
            .sub_mod(delta, P256_P);
        let gamma_sq = gamma.mul_mod(gamma, P256_P);
        let gamma_sq2 = gamma_sq.add_mod(gamma_sq, P256_P);
        let gamma_sq4 = gamma_sq2.add_mod(gamma_sq2, P256_P);
        let gamma_sq8 = gamma_sq4.add_mod(gamma_sq4, P256_P);
        let y3 = alpha
            .mul_mod(beta4.sub_mod(x3, P256_P), P256_P)
            .sub_mod(gamma_sq8, P256_P);
        let doubled = Self {
            x: x3,
            y: y3,
            z: z3,
        };
        Self::ct_select(doubled, Self::INFINITY, is_inf)
    }

    fn add(self, other: Self) -> Self {
        let self_inf = self.z.ct_is_zero();
        let other_inf = other.z.ct_is_zero();

        let z1z1 = self.z.mul_mod(self.z, P256_P);
        let z2z2 = other.z.mul_mod(other.z, P256_P);
        let u1 = self.x.mul_mod(z2z2, P256_P);
        let u2 = other.x.mul_mod(z1z1, P256_P);
        let s1 = self.y.mul_mod(other.z, P256_P).mul_mod(z2z2, P256_P);
        let s2 = other.y.mul_mod(self.z, P256_P).mul_mod(z1z1, P256_P);

        let u_eq = u1.ct_eq(u2);
        let s_eq = s1.ct_eq(s2);

        let h = u2.sub_mod(u1, P256_P);
        let h2 = h.add_mod(h, P256_P);
        let i = h2.mul_mod(h2, P256_P);
        let j = h.mul_mod(i, P256_P);
        let r_diff = s2.sub_mod(s1, P256_P);
        let r = r_diff.add_mod(r_diff, P256_P);
        let v = u1.mul_mod(i, P256_P);
        let v2 = v.add_mod(v, P256_P);
        let x3 = r.mul_mod(r, P256_P).sub_mod(j, P256_P).sub_mod(v2, P256_P);
        let s1j = s1.mul_mod(j, P256_P);
        let s1j2 = s1j.add_mod(s1j, P256_P);
        let y3 = r
            .mul_mod(v.sub_mod(x3, P256_P), P256_P)
            .sub_mod(s1j2, P256_P);
        let z1z2 = self.z.add_mod(other.z, P256_P);
        let z3 = z1z2
            .mul_mod(z1z2, P256_P)
            .sub_mod(z1z1, P256_P)
            .sub_mod(z2z2, P256_P)
            .mul_mod(h, P256_P);
        let added = Self {
            x: x3,
            y: y3,
            z: z3,
        };
        let doubled = self.double();

        let res = Self::ct_select(added, Self::INFINITY, u_eq & (1 ^ s_eq));
        let res = Self::ct_select(res, doubled, u_eq & s_eq);
        let res = Self::ct_select(res, self, other_inf);
        Self::ct_select(res, other, self_inf)
    }
}

impl P256Point {
    const INFINITY: Self = Self {
        x: U256::ZERO,
        y: U256::ZERO,
        infinity: true,
    };

    const G: Self = Self {
        x: P256_GX,
        y: P256_GY,
        infinity: false,
    };

    #[inline]
    fn ct_select(when_false: Self, when_true: Self, take_true: u64) -> Self {
        let mask = take_true & 1;
        Self {
            x: U256::ct_select(when_false.x, when_true.x, mask),
            y: U256::ct_select(when_false.y, when_true.y, mask),
            infinity: if mask != 0 {
                when_true.infinity
            } else {
                when_false.infinity
            },
        }
    }

    fn is_on_curve(self) -> bool {
        if self.infinity {
            return false;
        }
        if self.x >= P256_P || self.y >= P256_P {
            return false;
        }
        let y2 = self.y.mul_mod(self.y, P256_P);
        let x2 = self.x.mul_mod(self.x, P256_P);
        let x3 = x2.mul_mod(self.x, P256_P);
        let three_x = self.x.add_mod(self.x, P256_P).add_mod(self.x, P256_P);
        let rhs = x3.sub_mod(three_x, P256_P).add_mod(P256_B, P256_P);
        y2 == rhs
    }

    fn add(self, other: Self) -> Self {
        P256Jac::from_affine(self)
            .add(P256Jac::from_affine(other))
            .to_affine()
    }

    fn scalar_mul(self, k: U256) -> Self {
        let base = P256Jac::from_affine(self);
        let mut table = [P256Jac::INFINITY; 16];
        table[1] = base;
        for j in 2..16 {
            table[j] = table[j - 1].add(base);
        }
        let mut acc = P256Jac::INFINITY;
        for nibble_idx in (0..64).rev() {
            acc = acc.double().double().double().double();
            let word = k.0[3 - (nibble_idx / 16)];
            let shift = (nibble_idx % 16) * 4;
            let w = (word >> shift) & 0xf;
            let mut selected = P256Jac::INFINITY;
            for (j, &entry) in table.iter().enumerate() {
                selected = P256Jac::ct_select(selected, entry, ct_eq_u64(j as u64, w));
            }
            acc = acc.add(selected);
        }
        acc.to_affine()
    }
}

fn reduce_mod_n(z: U256) -> U256 {
    let (subbed, borrow) = ct_sub_raw(z, P256_N);
    U256::ct_select(subbed, z, borrow)
}

/// Derives the uncompressed SEC1 (`0x04 || X || Y`, 65 bytes) P-256 public key for a scalar.
pub fn p256_public_key_from_scalar(scalar: &[u8; 32]) -> Result<[u8; 65], CryptoError> {
    let k = reduce_mod_n(U256::from_be_bytes(scalar));
    if k == U256::ZERO {
        return Err(CryptoError::InvalidKey);
    }
    let pt = P256Point::G.scalar_mul(k);
    let mut out = [0u8; 65];
    out[0] = 0x04;
    out[1..33].copy_from_slice(&pt.x.to_be_bytes());
    out[33..65].copy_from_slice(&pt.y.to_be_bytes());
    Ok(out)
}

/// Signs `msg` with ECDSA P-256 SHA-256 using RFC 6979 deterministic `k`, returning DER-encoded `(r, s)`.
pub fn ecdsa_p256_sha256_sign(scalar: &[u8; 32], msg: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let d = reduce_mod_n(U256::from_be_bytes(scalar));
    if d == U256::ZERO {
        return Err(CryptoError::InvalidKey);
    }
    let hash = Sha256::digest(msg);
    let z = reduce_mod_n(U256::from_be_bytes(&hash));
    let x_octets = d.to_be_bytes();
    let z_octets = z.to_be_bytes();

    // RFC 6979 §3.2 HMAC-DRBG initialization with SHA-256 (hlen = qlen = 256 bits).
    let mut v = [0x01u8; 32];
    let mut k_hmac = [0x00u8; 32];

    let mut buf = Vec::with_capacity(32 + 1 + 32 + 32);
    buf.extend_from_slice(&v);
    buf.push(0x00);
    buf.extend_from_slice(&x_octets);
    buf.extend_from_slice(&z_octets);
    k_hmac = hmac_sha256(&k_hmac, &buf);
    v = hmac_sha256(&k_hmac, &v);

    buf.clear();
    buf.extend_from_slice(&v);
    buf.push(0x01);
    buf.extend_from_slice(&x_octets);
    buf.extend_from_slice(&z_octets);
    k_hmac = hmac_sha256(&k_hmac, &buf);
    v = hmac_sha256(&k_hmac, &v);

    for _ in 0..64 {
        v = hmac_sha256(&k_hmac, &v);
        let k = U256::from_be_bytes(&v);
        if k != U256::ZERO && k < P256_N {
            let r_pt = P256Point::G.scalar_mul(k);
            if !r_pt.infinity {
                let r = reduce_mod_n(r_pt.x);
                if r != U256::ZERO {
                    let s = k
                        .inv_mod_prime(P256_N)
                        .mul_mod(z.add_mod(r.mul_mod(d, P256_N), P256_N), P256_N);
                    if s != U256::ZERO {
                        return Ok(encode_der_ecdsa_sig(&r.to_be_bytes(), &s.to_be_bytes()));
                    }
                }
            }
        }
        let mut retry_buf = [0u8; 33];
        retry_buf[..32].copy_from_slice(&v);
        retry_buf[32] = 0x00;
        k_hmac = hmac_sha256(&k_hmac, &retry_buf);
        v = hmac_sha256(&k_hmac, &v);
    }
    Err(CryptoError::InvalidSignature)
}

/// Verifies a DER-encoded ECDSA P-256 SHA-256 signature against an uncompressed (`0x04 || X || Y`) public key.
pub fn ecdsa_p256_sha256_verify(
    pubkey_uncompressed: &[u8],
    msg: &[u8],
    der_sig: &[u8],
) -> Result<(), CryptoError> {
    if pubkey_uncompressed.len() != 65 || pubkey_uncompressed[0] != 0x04 {
        return Err(CryptoError::InvalidKey);
    }
    let q = P256Point {
        x: U256::from_be_bytes(pubkey_uncompressed[1..33].try_into().unwrap()),
        y: U256::from_be_bytes(pubkey_uncompressed[33..65].try_into().unwrap()),
        infinity: false,
    };
    if !q.is_on_curve() {
        return Err(CryptoError::InvalidKey);
    }

    let (r_bytes, s_bytes) = decode_der_ecdsa_sig(der_sig)?;
    let r = U256::from_be_slice(r_bytes)?;
    let s = U256::from_be_slice(s_bytes)?;
    if r == U256::ZERO || r >= P256_N || s == U256::ZERO || s >= P256_N {
        return Err(CryptoError::InvalidSignature);
    }

    let hash = Sha256::digest(msg);
    let z = reduce_mod_n(U256::from_be_bytes(&hash));
    let w = s.inv_mod_prime(P256_N);
    let u1 = z.mul_mod(w, P256_N);
    let u2 = r.mul_mod(w, P256_N);
    let pt = P256Point::G.scalar_mul(u1).add(q.scalar_mul(u2));
    if pt.infinity {
        return Err(CryptoError::InvalidSignature);
    }
    if reduce_mod_n(pt.x) == r {
        Ok(())
    } else {
        Err(CryptoError::InvalidSignature)
    }
}

fn encode_der_integer(raw: &[u8; 32]) -> Vec<u8> {
    let first_nz = raw.iter().position(|&b| b != 0).unwrap_or(31);
    let slice = &raw[first_nz..];
    let mut out = Vec::with_capacity(slice.len() + 3);
    out.push(0x02);
    if slice[0] & 0x80 != 0 {
        out.push((slice.len() + 1) as u8);
        out.push(0x00);
    } else {
        out.push(slice.len() as u8);
    }
    out.extend_from_slice(slice);
    out
}

fn encode_der_ecdsa_sig(r: &[u8; 32], s: &[u8; 32]) -> Vec<u8> {
    let r_der = encode_der_integer(r);
    let s_der = encode_der_integer(s);
    let mut out = Vec::with_capacity(2 + r_der.len() + s_der.len());
    out.push(0x30);
    out.push((r_der.len() + s_der.len()) as u8);
    out.extend_from_slice(&r_der);
    out.extend_from_slice(&s_der);
    out
}

fn decode_der_ecdsa_sig(der: &[u8]) -> Result<(&[u8], &[u8]), CryptoError> {
    if der.len() < 8 || der[0] != 0x30 || (der[1] & 0x80) != 0 {
        return Err(CryptoError::InvalidSignature);
    }
    let seq_len = usize::from(der[1]);
    if seq_len + 2 != der.len() {
        return Err(CryptoError::InvalidSignature);
    }
    let (r, rest) = parse_der_uint(&der[2..])?;
    let (s, tail) = parse_der_uint(rest)?;
    if !tail.is_empty() {
        return Err(CryptoError::InvalidSignature);
    }
    Ok((r, s))
}

/// Parses a strictly canonical non-negative DER `INTEGER` (rejecting redundant leading `0x00` bytes).
pub fn parse_der_uint(input: &[u8]) -> Result<(&[u8], &[u8]), CryptoError> {
    if input.len() < 3 || input[0] != 0x02 || (input[1] & 0x80) != 0 {
        return Err(CryptoError::InvalidSignature);
    }
    let len = usize::from(input[1]);
    if len == 0 || 2 + len > input.len() {
        return Err(CryptoError::InvalidSignature);
    }
    let bytes = &input[2..2 + len];
    if bytes[0] & 0x80 != 0 {
        return Err(CryptoError::InvalidSignature);
    }
    let trimmed = if bytes.len() > 1 && bytes[0] == 0 {
        if (bytes[1] & 0x80) == 0 {
            return Err(CryptoError::InvalidSignature);
        }
        &bytes[1..]
    } else {
        bytes
    };
    if trimmed.len() > 32 {
        return Err(CryptoError::InvalidSignature);
    }
    Ok((trimmed, &input[2 + len..]))
}

/// Verifies an RSA PKCS#1 v1.5 SHA-256 signature (`m = s^e mod n`) in pure Rust.
pub fn rsa_pkcs1v15_sha256_verify(
    modulus_be: &[u8],
    exponent_be: &[u8],
    msg: &[u8],
    sig: &[u8],
) -> Result<(), CryptoError> {
    let mod_trimmed = strip_leading_zeros(modulus_be);
    if mod_trimmed.len() < 128 || mod_trimmed.len() > 1024 || sig.len() != mod_trimmed.len() {
        return Err(CryptoError::InvalidKey);
    }
    let n = BigUInt::from_be_bytes(mod_trimmed);
    let e = BigUInt::from_be_bytes(strip_leading_zeros(exponent_be));
    let s = BigUInt::from_be_bytes(sig);
    if s >= n || e.is_zero() {
        return Err(CryptoError::InvalidSignature);
    }
    let m = s.pow_mod(&e, &n).to_be_bytes_padded(mod_trimmed.len());

    // PKCS#1 v1.5 DigestInfo prefix for SHA-256 (RFC 8017 §9.2): 19 bytes + 32-byte hash = 51 bytes.
    const SHA256_DIGEST_INFO: &[u8] = &[
        0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01,
        0x05, 0x00, 0x04, 0x20,
    ];
    let hash = Sha256::digest(msg);
    let t_len = SHA256_DIGEST_INFO.len() + 32;
    if m.len() < t_len + 11 || m[0] != 0x00 || m[1] != 0x01 {
        return Err(CryptoError::InvalidSignature);
    }
    let ps_end = m.len() - t_len - 1;
    if !m[2..ps_end].iter().all(|&b| b == 0xff) || m[ps_end] != 0x00 {
        return Err(CryptoError::InvalidSignature);
    }
    let di = &m[ps_end + 1..];
    if ct_eq(&di[..SHA256_DIGEST_INFO.len()], SHA256_DIGEST_INFO)
        && ct_eq(&di[SHA256_DIGEST_INFO.len()..], &hash)
    {
        Ok(())
    } else {
        Err(CryptoError::InvalidSignature)
    }
}

fn strip_leading_zeros(b: &[u8]) -> &[u8] {
    let first = b.iter().position(|&x| x != 0).unwrap_or(b.len());
    &b[first..]
}

#[derive(Clone, PartialEq, Eq)]
struct BigUInt {
    // Little-endian base-2^32 limbs
    limbs: Vec<u32>,
}

impl BigUInt {
    fn from_be_bytes(bytes: &[u8]) -> Self {
        let mut limbs = Vec::with_capacity(bytes.len().div_ceil(4));
        let mut i = bytes.len();
        while i > 0 {
            let start = i.saturating_sub(4);
            let mut buf = [0u8; 4];
            let slice = &bytes[start..i];
            buf[4 - slice.len()..].copy_from_slice(slice);
            limbs.push(u32::from_be_bytes(buf));
            i = start;
        }
        let mut res = Self { limbs };
        res.trim();
        res
    }

    fn to_be_bytes_padded(&self, len: usize) -> Vec<u8> {
        let mut out = vec![0u8; len];
        for (idx, &limb) in self.limbs.iter().enumerate() {
            let be = limb.to_be_bytes();
            for (j, &b) in be.iter().enumerate() {
                let pos_from_end = idx * 4 + (3 - j);
                if pos_from_end < len {
                    out[len - 1 - pos_from_end] = b;
                }
            }
        }
        out
    }

    fn trim(&mut self) {
        while self.limbs.last() == Some(&0) {
            self.limbs.pop();
        }
    }

    fn is_zero(&self) -> bool {
        self.limbs.is_empty()
    }

    fn bit_len(&self) -> usize {
        let Some(&top) = self.limbs.last() else {
            return 0;
        };
        (self.limbs.len() - 1) * 32 + (32 - top.leading_zeros() as usize)
    }

    fn bit(&self, idx: usize) -> bool {
        let limb_idx = idx / 32;
        if limb_idx >= self.limbs.len() {
            return false;
        }
        ((self.limbs[limb_idx] >> (idx % 32)) & 1) != 0
    }

    fn sub(&self, rhs: &Self) -> Self {
        let mut out = Vec::with_capacity(self.limbs.len());
        let mut borrow: i64 = 0;
        for (i, &limb) in self.limbs.iter().enumerate() {
            let a = i64::from(limb);
            let b = i64::from(rhs.limbs.get(i).copied().unwrap_or(0));
            let mut diff = a - b - borrow;
            if diff < 0 {
                diff += 1i64 << 32;
                borrow = 1;
            } else {
                borrow = 0;
            }
            out.push(diff as u32);
        }
        let mut r = Self { limbs: out };
        r.trim();
        r
    }

    fn mul(&self, rhs: &Self) -> Self {
        if self.is_zero() || rhs.is_zero() {
            return Self { limbs: Vec::new() };
        }
        let mut out = vec![0u32; self.limbs.len() + rhs.limbs.len()];
        for (i, &a) in self.limbs.iter().enumerate() {
            let mut carry = 0u64;
            for (j, &b) in rhs.limbs.iter().enumerate() {
                let prod = u64::from(a) * u64::from(b) + u64::from(out[i + j]) + carry;
                out[i + j] = prod as u32;
                carry = prod >> 32;
            }
            out[i + rhs.limbs.len()] = carry as u32;
        }
        let mut r = Self { limbs: out };
        r.trim();
        r
    }

    fn rem(&self, m: &Self) -> Self {
        if self < m {
            return self.clone();
        }
        let mut rem = Self { limbs: Vec::new() };
        for i in (0..self.bit_len()).rev() {
            // rem = (rem << 1) | bit(i)
            let mut carry = u32::from(self.bit(i));
            for limb in &mut rem.limbs {
                let next_carry = *limb >> 31;
                *limb = (*limb << 1) | carry;
                carry = next_carry;
            }
            if carry != 0 {
                rem.limbs.push(carry);
            }
            if &rem >= m {
                rem = rem.sub(m);
            }
        }
        rem
    }

    fn pow_mod(&self, exp: &Self, m: &Self) -> Self {
        let mut base = self.rem(m);
        let mut res = Self { limbs: vec![1] };
        for i in 0..exp.bit_len() {
            if exp.bit(i) {
                res = res.mul(&base).rem(m);
            }
            base = base.mul(&base).rem(m);
        }
        res
    }
}

impl Ord for BigUInt {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.limbs.len().cmp(&other.limbs.len()).then_with(|| {
            for i in (0..self.limbs.len()).rev() {
                let ord = self.limbs[i].cmp(&other.limbs[i]);
                if ord != std::cmp::Ordering::Equal {
                    return ord;
                }
            }
            std::cmp::Ordering::Equal
        })
    }
}

impl PartialOrd for BigUInt {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p256_mul_and_ecdsa_roundtrip() {
        assert!(P256Point::G.is_on_curve());
        let a = U256([
            0xffff_ffff_0000_0000,
            0xffff_ffff_ffff_fffe,
            0x1234_5678_9abc_def0,
            0xfedc_ba98_7654_3211,
        ]);
        let b = U256([
            0xdead_beef_cafe_babe,
            0xffff_ffff_0000_0000,
            0x0102_0304_0506_0708,
            0x8899_aabb_ccdd_eeff,
        ]);
        let mut slow = U256::ZERO;
        for i in (0..256).rev() {
            slow = slow.add_mod(slow, P256_P);
            if a.bit(i) {
                slow = slow.add_mod(b, P256_P);
            }
        }
        assert_eq!(mul_mod_p256_p(a, b), slow, "mul_mod_p256_p mismatch");
        let inv_check = a.mul_mod(a.inv_mod_prime(P256_P), P256_P);
        assert_eq!(inv_check, U256::ONE, "inv_mod_prime failed");

        let g2_jac = P256Jac::from_affine(P256Point::G).double();
        // Known NIST P-256 2*G affine coordinates:
        let expected_2g_x = U256([
            0x7cf2_7b18_8d03_4f7e,
            0x8a52_3803_04b5_1ac3,
            0xc089_69e2_77f2_1b35,
            0xa60b_48fc_4766_9978,
        ]);
        let expected_2g_y = U256([
            0x0777_5510_db8e_d040,
            0x293d_9ac6_9f74_30db,
            0xba7d_ade6_3ce9_8229,
            0x9e04_b79d_2278_73d1,
        ]);
        let g2 = g2_jac.to_affine();
        assert_eq!(g2.x, expected_2g_x, "2*G x mismatch");
        assert_eq!(g2.y, expected_2g_y, "2*G y mismatch");
        assert!(g2.is_on_curve(), "2*G not on curve");
        let g3 = P256Jac::from_affine(g2)
            .add(P256Jac::from_affine(P256Point::G))
            .to_affine();
        assert!(g3.is_on_curve(), "3*G not on curve");

        let scalar = [0x11u8; 32];
        let pubkey = p256_public_key_from_scalar(&scalar).expect("pubkey");
        let sig = ecdsa_p256_sha256_sign(&scalar, b"test-msg").expect("sign");
        ecdsa_p256_sha256_verify(&pubkey, b"test-msg", &sig).expect("verify");
    }
}
