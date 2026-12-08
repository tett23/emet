//! BoGo-compatible TLS 1.2 / 1.3 test shim for `emet` (`ADR 0007`, `ADR 0013`).

use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::process;
use std::time::{SystemTime, UNIX_EPOCH};

use emet::runtime::tls::{
    ServerSigningKey, TlsClientConfig, TlsConnection, TlsServerOptions, TlsVersion,
};
use emet::runtime::x509::{CertPool, Certificate};

const EXIT_UNIMPLEMENTED: i32 = 89;

#[derive(Default)]
struct ShimArgs {
    is_handshaker_supported: bool,
    port: Option<u16>,
    server: bool,
    ipv6: bool,
    key_file: Option<String>,
    cert_file: Option<String>,
    trust_cert: Option<String>,
    host_name: Option<String>,
    min_version: Option<u16>,
    max_version: Option<u16>,
    expect_version: Option<u16>,
    no_tls1: bool,
    no_tls11: bool,
    no_tls12: bool,
    no_tls13: bool,
    shim_writes_first: bool,
}

fn take_val<'a>(args: &'a [String], i: &mut usize, flag: &str) -> Result<&'a str, String> {
    if *i + 1 >= args.len() {
        return Err(format!("missing value for {flag}"));
    }
    *i += 1;
    Ok(&args[*i])
}

fn parse_args(args: &[String]) -> Result<ShimArgs, (i32, String)> {
    let mut cfg = ShimArgs::default();
    let mut i = 1usize;
    while i < args.len() {
        let arg = args[i].as_str();
        let (flag, inline_val) = match arg.split_once('=') {
            Some((k, v)) => (k, Some(v)),
            None => (arg, None),
        };
        let mut next_val = |name: &str| -> Result<String, (i32, String)> {
            if let Some(v) = inline_val {
                Ok(v.to_owned())
            } else {
                take_val(args, &mut i, name)
                    .map(str::to_owned)
                    .map_err(|e| (2, e))
            }
        };
        match flag {
            "-is-handshaker-supported" => cfg.is_handshaker_supported = true,
            "-server" => cfg.server = true,
            "-ipv6" => cfg.ipv6 = true,
            "-no-tls1" => cfg.no_tls1 = true,
            "-no-tls11" => cfg.no_tls11 = true,
            "-no-tls12" => cfg.no_tls12 = true,
            "-no-tls13" => cfg.no_tls13 = true,
            "-shim-writes-first" => cfg.shim_writes_first = true,
            "-verify-peer" => {}
            "-port" => {
                let v = next_val(flag)?;
                let p = v
                    .parse::<u16>()
                    .map_err(|_| (2, format!("invalid -port: {v}")))?;
                cfg.port = Some(p);
            }
            "-shim-id" => {
                let _ = next_val(flag)?;
            }
            "-key-file" => cfg.key_file = Some(next_val(flag)?),
            "-cert-file" => cfg.cert_file = Some(next_val(flag)?),
            "-trust-cert" => cfg.trust_cert = Some(next_val(flag)?),
            "-host-name" => cfg.host_name = Some(next_val(flag)?),
            "-min-version" => {
                let v = next_val(flag)?;
                cfg.min_version = Some(parse_u16_arg(&v).map_err(|e| (2, e))?);
            }
            "-max-version" => {
                let v = next_val(flag)?;
                cfg.max_version = Some(parse_u16_arg(&v).map_err(|e| (2, e))?);
            }
            "-expect-version" => {
                let v = next_val(flag)?;
                cfg.expect_version = Some(parse_u16_arg(&v).map_err(|e| (2, e))?);
            }
            other => {
                return Err((
                    EXIT_UNIMPLEMENTED,
                    format!("unimplemented BoGo flag: {other}"),
                ));
            }
        }
        i += 1;
    }
    Ok(cfg)
}

fn parse_u16_arg(s: &str) -> Result<u16, String> {
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u16::from_str_radix(hex, 16).map_err(|_| format!("invalid hex version `{s}`"))
    } else {
        s.parse::<u16>()
            .map_err(|_| format!("invalid version `{s}`"))
    }
}

fn map_version_range(cfg: &ShimArgs) -> Result<(TlsVersion, TlsVersion), String> {
    let min_wire = cfg.min_version.unwrap_or(0x0303);
    let max_wire = cfg.max_version.unwrap_or(0x0304);
    let allow_12 = !cfg.no_tls12 && min_wire <= 0x0303 && max_wire >= 0x0303;
    let allow_13 = !cfg.no_tls13 && min_wire <= 0x0304 && max_wire >= 0x0304;
    match (allow_12, allow_13) {
        (true, true) => Ok((TlsVersion::Tls12, TlsVersion::Tls13)),
        (true, false) => Ok((TlsVersion::Tls12, TlsVersion::Tls12)),
        (false, true) => Ok((TlsVersion::Tls13, TlsVersion::Tls13)),
        (false, false) => Err("no supported TLS version in requested range".to_owned()),
    }
}

fn version_to_wire(v: TlsVersion) -> u16 {
    match v {
        TlsVersion::Tls12 => 0x0303,
        TlsVersion::Tls13 => 0x0304,
    }
}

fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    let mut vals = Vec::new();
    let mut pad = 0usize;
    for b in input.bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            pad += 1;
            vals.push(0u8);
            continue;
        }
        if pad > 0 {
            return Err("invalid base64 padding".to_owned());
        }
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return Err("invalid base64 character".to_owned()),
        };
        vals.push(v);
    }
    if !vals.len().is_multiple_of(4) {
        return Err("unaligned base64 length".to_owned());
    }
    let mut out = Vec::with_capacity(vals.len() * 3 / 4);
    for (idx, chunk) in vals.as_chunks::<4>().0.iter().enumerate() {
        let is_last = (idx + 1) * 4 == vals.len();
        out.push((chunk[0] << 2) | (chunk[1] >> 4));
        if !(is_last && pad >= 2) {
            out.push((chunk[1] << 4) | (chunk[2] >> 2));
        }
        if !(is_last && pad >= 1) {
            out.push((chunk[2] << 6) | chunk[3]);
        }
    }
    Ok(out)
}

fn read_pem_block(pem: &str) -> Result<(String, Vec<u8>), String> {
    let mut label = None;
    let mut b64 = String::new();
    for line in pem.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("-----BEGIN ")
            && let Some(lbl) = rest.strip_suffix("-----")
        {
            label = Some(lbl.to_owned());
            continue;
        }
        if t.starts_with("-----END ") {
            break;
        }
        if label.is_some() {
            b64.push_str(t);
        }
    }
    let Some(lbl) = label else {
        return Err("missing PEM BEGIN header".to_owned());
    };
    let der = base64_decode(&b64)?;
    Ok((lbl, der))
}

fn parse_tlv(input: &[u8]) -> Result<(u8, &[u8], &[u8]), String> {
    if input.len() < 2 {
        return Err("truncated DER TLV".to_owned());
    }
    let tag = input[0];
    let len_byte = input[1];
    let (len, hdr) = if len_byte < 0x80 {
        (usize::from(len_byte), 2usize)
    } else {
        let n = usize::from(len_byte & 0x7f);
        if n == 0 || n > 4 || input.len() < 2 + n {
            return Err("invalid DER length".to_owned());
        }
        let mut v = 0usize;
        for &b in &input[2..2 + n] {
            v = (v << 8) | usize::from(b);
        }
        (v, 2 + n)
    };
    if input.len() < hdr + len {
        return Err("truncated DER value".to_owned());
    }
    Ok((tag, &input[hdr..hdr + len], &input[hdr + len..]))
}

fn pad_fixed<const N: usize>(bytes: &[u8]) -> Result<[u8; N], String> {
    let trimmed = bytes.strip_prefix(&[0]).unwrap_or(bytes);
    if trimmed.len() > N {
        return Err(format!("scalar exceeds {N} bytes"));
    }
    let mut out = [0u8; N];
    out[N - trimmed.len()..].copy_from_slice(trimmed);
    Ok(out)
}

fn parse_rsa_pkcs1(der: &[u8]) -> Result<ServerSigningKey, String> {
    let (tag, seq, _) = parse_tlv(der)?;
    if tag != 0x30 {
        return Err("RSA key not SEQUENCE".to_owned());
    }
    let (t_ver, _, rest) = parse_tlv(seq)?;
    if t_ver != 0x02 {
        return Err("missing RSA version".to_owned());
    }
    let (t_n, n_bytes, rest) = parse_tlv(rest)?;
    let (t_e, e_bytes, rest) = parse_tlv(rest)?;
    let (t_d, d_bytes, _) = parse_tlv(rest)?;
    if t_n != 0x02 || t_e != 0x02 || t_d != 0x02 {
        return Err("invalid RSA private key integers".to_owned());
    }
    Ok(ServerSigningKey::Rsa {
        modulus: n_bytes.strip_prefix(&[0]).unwrap_or(n_bytes).to_vec(),
        exponent: e_bytes.strip_prefix(&[0]).unwrap_or(e_bytes).to_vec(),
        private_exponent: d_bytes.strip_prefix(&[0]).unwrap_or(d_bytes).to_vec(),
    })
}

fn parse_sec1_ec(
    der: &[u8],
    expected_curve_oid: Option<&[u8]>,
) -> Result<ServerSigningKey, String> {
    let (tag, seq, _) = parse_tlv(der)?;
    if tag != 0x30 {
        return Err("EC key not SEQUENCE".to_owned());
    }
    let (_, _, rest) = parse_tlv(seq)?;
    let (t_oct, scalar, rest) = parse_tlv(rest)?;
    if t_oct != 0x04 {
        return Err("EC private key missing OCTET STRING".to_owned());
    }
    let mut curve_oid = expected_curve_oid;
    if !rest.is_empty()
        && let Ok((0xa0, inner, _)) = parse_tlv(rest)
        && let Ok((0x06, oid, _)) = parse_tlv(inner)
    {
        curve_oid = Some(oid);
    }
    const OID_P256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
    const OID_P384: &[u8] = &[0x2b, 0x81, 0x04, 0x00, 0x22];
    match curve_oid {
        Some(OID_P256) => Ok(ServerSigningKey::EcP256(pad_fixed::<32>(scalar)?)),
        Some(OID_P384) => Ok(ServerSigningKey::EcP384(pad_fixed::<48>(scalar)?)),
        _ if scalar.len() <= 32 => Ok(ServerSigningKey::EcP256(pad_fixed::<32>(scalar)?)),
        _ if scalar.len() <= 48 => Ok(ServerSigningKey::EcP384(pad_fixed::<48>(scalar)?)),
        _ => Err("unsupported EC curve in private key".to_owned()),
    }
}

fn load_signing_key(path: &str) -> Result<ServerSigningKey, String> {
    let pem = fs::read_to_string(path).map_err(|e| format!("read {path}: {e}"))?;
    let (lbl, der) = read_pem_block(&pem)?;
    match lbl.as_str() {
        "RSA PRIVATE KEY" => parse_rsa_pkcs1(&der),
        "EC PRIVATE KEY" => parse_sec1_ec(&der, None),
        "PRIVATE KEY" => {
            let (tag, seq, _) = parse_tlv(&der)?;
            if tag != 0x30 {
                return Err("PKCS#8 not SEQUENCE".to_owned());
            }
            let (_, _, rest) = parse_tlv(seq)?;
            let (t_alg, alg, rest) = parse_tlv(rest)?;
            if t_alg != 0x30 {
                return Err("PKCS#8 invalid AlgorithmIdentifier".to_owned());
            }
            let (t_oid, oid, alg_rest) = parse_tlv(alg)?;
            if t_oid != 0x06 {
                return Err("PKCS#8 missing OID".to_owned());
            }
            let (t_pk, pk, _) = parse_tlv(rest)?;
            if t_pk != 0x04 {
                return Err("PKCS#8 missing privateKey OCTET STRING".to_owned());
            }
            const OID_RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
            const OID_EC: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
            const OID_ED25519: &[u8] = &[0x2b, 0x65, 0x70];
            if oid == OID_RSA {
                parse_rsa_pkcs1(pk)
            } else if oid == OID_EC {
                let param_oid = parse_tlv(alg_rest)
                    .ok()
                    .and_then(|(t, v, _)| if t == 0x06 { Some(v) } else { None });
                parse_sec1_ec(pk, param_oid)
            } else if oid == OID_ED25519 {
                let (t_seed, seed, _) = parse_tlv(pk)?;
                if t_seed != 0x04 || seed.len() != 32 {
                    return Err("invalid Ed25519 PKCS#8 seed".to_owned());
                }
                Ok(ServerSigningKey::Ed25519(seed.try_into().unwrap()))
            } else {
                Err("unsupported PKCS#8 algorithm OID".to_owned())
            }
        }
        other => Err(format!("unsupported PEM key type: {other}")),
    }
}

fn exchange_bogo_echo<S: Read + Write>(
    conn: &mut TlsConnection<S>,
    shim_writes_first: bool,
) -> Result<(), String> {
    if shim_writes_first {
        conn.write_all(b"hello")
            .map_err(|e| format!("write failed: {e}"))?;
        conn.flush().map_err(|e| format!("flush failed: {e}"))?;
    }
    let mut buf = [0u8; 4096];
    loop {
        match conn.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                for b in &mut buf[..n] {
                    *b ^= 0xff;
                }
                conn.write_all(&buf[..n])
                    .map_err(|e| format!("write echo failed: {e}"))?;
                conn.flush().map_err(|e| format!("flush failed: {e}"))?;
            }
            Err(e) => return Err(format!("read failed: {e}")),
        }
    }
    let _ = conn.send_close_notify();
    Ok(())
}

fn run() -> Result<(), (i32, String)> {
    let raw_args: Vec<String> = std::env::args().collect();
    let cfg = parse_args(&raw_args)?;
    if cfg.is_handshaker_supported {
        println!("No");
        return Ok(());
    }
    let Some(port) = cfg.port else {
        return Err((2, "missing -port".to_owned()));
    };
    let (min_version, max_version) = map_version_range(&cfg).map_err(|e| (1, e))?;
    let host = if cfg.ipv6 { "[::1]" } else { "127.0.0.1" };
    let stream = TcpStream::connect(format!("{host}:{port}"))
        .map_err(|e| (1, format!("connect {host}:{port}: {e}")))?;

    let mut conn = if cfg.server {
        let cert_path = cfg
            .cert_file
            .as_deref()
            .ok_or_else(|| (2, "server requires -cert-file".to_owned()))?;
        let key_path = cfg
            .key_file
            .as_deref()
            .ok_or_else(|| (2, "server requires -key-file".to_owned()))?;
        let cert_pem =
            fs::read_to_string(cert_path).map_err(|e| (1, format!("{cert_path}: {e}")))?;
        let cert_chain = Certificate::from_pem(&cert_pem).map_err(|e| (1, format!("{e:?}")))?;
        let signing_key = load_signing_key(key_path).map_err(|e| (1, e))?;
        TlsConnection::accept_with_options(
            stream,
            TlsServerOptions {
                cert_chain,
                signing_key,
                min_version,
                max_version,
            },
        )
        .map_err(|e| (1, format!("server handshake failed: {e}")))?
    } else {
        let mut roots = CertPool::new();
        if let Some(trust_path) = &cfg.trust_cert {
            let pem =
                fs::read_to_string(trust_path).map_err(|e| (1, format!("{trust_path}: {e}")))?;
            if roots.add_pem(&pem) == 0 {
                return Err((1, format!("no trusted certs found in {trust_path}")));
            }
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let server_name = cfg
            .host_name
            .clone()
            .unwrap_or_else(|| "localhost".to_owned());
        TlsConnection::connect(
            stream,
            TlsClientConfig {
                server_name,
                roots: &roots,
                min_version,
                max_version,
                current_time_secs: now,
            },
        )
        .map_err(|e| (1, format!("client handshake failed: {e}")))?
    };

    if let Some(expected) = cfg.expect_version {
        let actual = version_to_wire(conn.negotiated_version());
        if actual != expected {
            return Err((
                1,
                format!("unexpected version: got 0x{actual:04x}, expected 0x{expected:04x}"),
            ));
        }
    }

    exchange_bogo_echo(&mut conn, cfg.shim_writes_first).map_err(|e| (1, e))
}

fn main() {
    if let Err((code, msg)) = run() {
        eprintln!("{msg}");
        process::exit(code);
    }
}
