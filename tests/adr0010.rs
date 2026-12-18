use std::fs;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use emet::eval::{HostEffectHandler, Value};
use emet::numeric::BigInt;
use emet::runtime::RuntimeHostHandler;
use emet::runtime::dns::{
    DnsConfig, DnsResolver, HostsTable, MAX_DNS_PACKET_SIZE, RecordType, decode_message,
};
use emet::runtime::os::{
    self, OsError, SigNote, checked_timespec_nanos, fill_random_with, parse_elf64_vdso_symbol,
    validate_linux_openat_args,
};
use emet::runtime::tls::{TlsClientConfig, TlsConnection, TlsServerConfig, TlsVersion};
use emet::runtime::x509::{
    CertBuilderParams, CertPool, ExtKeyUsage, VerifyError, VerifyOptions, build_test_cert_and_key,
    verify_certificate,
};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(1_700_000_000, |d| d.as_secs() as i64)
}

fn elf_hash(name: &[u8]) -> u32 {
    let mut h: u32 = 0;
    for &b in name {
        h = (h << 4).wrapping_add(u32::from(b));
        let g = h & 0xf000_0000;
        if g != 0 {
            h ^= g >> 24;
        }
        h &= !g;
    }
    h
}

fn gnu_hash(name: &[u8]) -> u32 {
    let mut h: u32 = 5381;
    for &b in name {
        h = h.wrapping_mul(33).wrapping_add(u32::from(b));
    }
    h
}

/// Builds a synthetic in-memory ELF64 LE shared object with `PT_LOAD` and `PT_DYNAMIC`
/// (without section headers `e_shoff = 0`), supporting either `DT_GNU_HASH` or `DT_HASH`,
/// plus `DT_VERSYM` / `DT_VERDEF`.
fn build_synthetic_pt_dynamic_vdso(
    use_gnu_hash: bool,
    sym_name: &str,
    sym_vaddr: u64,
    load_vaddr: u64,
    version_str: Option<&str>,
) -> Vec<u8> {
    let ver = version_str.unwrap_or("LINUX_2.6");
    let mut strtab = Vec::new();
    strtab.push(0);
    let sym_name_off = strtab.len() as u32;
    strtab.extend_from_slice(sym_name.as_bytes());
    strtab.push(0);
    let ver_name_off = strtab.len() as u32;
    strtab.extend_from_slice(ver.as_bytes());
    strtab.push(0);

    // Layout:
    // 0x000..0x040: Elf64_Ehdr (64 bytes)
    // 0x040..0x0b0: 2 * Elf64_Phdr (PT_LOAD, PT_DYNAMIC) = 112 bytes
    // 0x100..: dynamic entries (10 * 16 = 160 bytes)
    // 0x200..: strtab
    // 0x300..: symtab (2 entries * 24 = 48 bytes; idx 0 = UNDEF, idx 1 = target)
    // 0x380..: hash / gnu_hash table
    // 0x400..: versym (2 * u16)
    // 0x420..: verdef (20 bytes) + verdaux (8 bytes)
    let total_len = 0x500usize;
    let mut img = vec![0u8; total_len];

    let ehdr_phoff = 64u64;
    let dyn_off = 0x100u64;
    let strtab_off = 0x200u64;
    let symtab_off = 0x300u64;
    let hash_off = 0x380u64;
    let versym_off = 0x400u64;
    let verdef_off = 0x420u64;

    // Elf64_Ehdr
    img[0..4].copy_from_slice(b"\x7fELF");
    img[4] = 2; // ELFCLASS64
    img[5] = 1; // ELFDATA2LSB
    img[6] = 1; // EV_CURRENT
    img[16..18].copy_from_slice(&3u16.to_le_bytes()); // ET_DYN
    img[18..20].copy_from_slice(&62u16.to_le_bytes()); // EM_X86_64
    img[20..24].copy_from_slice(&1u32.to_le_bytes()); // EV_CURRENT
    img[32..40].copy_from_slice(&ehdr_phoff.to_le_bytes()); // e_phoff
    img[40..48].copy_from_slice(&0u64.to_le_bytes()); // e_shoff = 0 (kernel vDSO in memory)
    img[52..54].copy_from_slice(&64u16.to_le_bytes()); // e_ehsize
    img[54..56].copy_from_slice(&56u16.to_le_bytes()); // e_phentsize
    img[56..58].copy_from_slice(&2u16.to_le_bytes()); // e_phnum

    // Phdr[0]: PT_LOAD (p_type = 1)
    let p0 = 64usize;
    img[p0..p0 + 4].copy_from_slice(&1u32.to_le_bytes()); // PT_LOAD
    img[p0 + 4..p0 + 8].copy_from_slice(&5u32.to_le_bytes()); // PF_R | PF_X
    img[p0 + 8..p0 + 16].copy_from_slice(&0u64.to_le_bytes()); // p_offset = 0
    img[p0 + 16..p0 + 24].copy_from_slice(&load_vaddr.to_le_bytes()); // p_vaddr
    img[p0 + 24..p0 + 32].copy_from_slice(&load_vaddr.to_le_bytes()); // p_paddr
    img[p0 + 32..p0 + 40].copy_from_slice(&(total_len as u64).to_le_bytes()); // p_filesz
    img[p0 + 40..p0 + 48].copy_from_slice(&(total_len as u64).to_le_bytes()); // p_memsz
    img[p0 + 48..p0 + 56].copy_from_slice(&0x1000u64.to_le_bytes()); // p_align

    // Phdr[1]: PT_DYNAMIC (p_type = 2)
    let p1 = p0 + 56;
    let dyn_vaddr = load_vaddr + dyn_off;
    img[p1..p1 + 4].copy_from_slice(&2u32.to_le_bytes()); // PT_DYNAMIC
    img[p1 + 4..p1 + 8].copy_from_slice(&4u32.to_le_bytes()); // PF_R
    img[p1 + 8..p1 + 16].copy_from_slice(&dyn_off.to_le_bytes()); // p_offset
    img[p1 + 16..p1 + 24].copy_from_slice(&dyn_vaddr.to_le_bytes());
    img[p1 + 24..p1 + 32].copy_from_slice(&dyn_vaddr.to_le_bytes());
    img[p1 + 32..p1 + 40].copy_from_slice(&(10 * 16u64).to_le_bytes());
    img[p1 + 40..p1 + 48].copy_from_slice(&(10 * 16u64).to_le_bytes());
    img[p1 + 48..p1 + 56].copy_from_slice(&8u64.to_le_bytes());

    // strtab
    img[strtab_off as usize..strtab_off as usize + strtab.len()].copy_from_slice(&strtab);

    // symtab[1]: STT_FUNC (2) | STB_GLOBAL (1) => st_info = (1 << 4) | 2 = 0x12, st_shndx = 1
    let sym1 = symtab_off as usize + 24;
    img[sym1..sym1 + 4].copy_from_slice(&sym_name_off.to_le_bytes());
    img[sym1 + 4] = 0x12; // STB_GLOBAL | STT_FUNC
    img[sym1 + 6..sym1 + 8].copy_from_slice(&1u16.to_le_bytes()); // st_shndx != SHN_UNDEF
    img[sym1 + 8..sym1 + 16].copy_from_slice(&sym_vaddr.to_le_bytes()); // st_value

    // hash or gnu_hash
    if use_gnu_hash {
        let h = hash_off as usize;
        let gh = gnu_hash(sym_name.as_bytes());
        img[h..h + 4].copy_from_slice(&1u32.to_le_bytes()); // nbuckets = 1
        img[h + 4..h + 8].copy_from_slice(&1u32.to_le_bytes()); // symoffset = 1
        img[h + 8..h + 12].copy_from_slice(&1u32.to_le_bytes()); // bloom_size = 1
        img[h + 12..h + 16].copy_from_slice(&0u32.to_le_bytes()); // bloom_shift = 0
        img[h + 16..h + 24].copy_from_slice(&u64::MAX.to_le_bytes()); // bloom[0]
        img[h + 24..h + 28].copy_from_slice(&1u32.to_le_bytes()); // bucket[0] = sym 1
        img[h + 28..h + 32].copy_from_slice(&(gh | 1).to_le_bytes()); // chain[0] = hash | 1 (end)
    } else {
        let h = hash_off as usize;
        img[h..h + 4].copy_from_slice(&1u32.to_le_bytes()); // nbucket = 1
        img[h + 4..h + 8].copy_from_slice(&2u32.to_le_bytes()); // nchain = 2
        img[h + 8..h + 12].copy_from_slice(&1u32.to_le_bytes()); // bucket[0] = 1
        img[h + 12..h + 16].copy_from_slice(&0u32.to_le_bytes()); // chain[0] = 0
        img[h + 16..h + 20].copy_from_slice(&0u32.to_le_bytes()); // chain[1] = 0
    }

    // versym: [0] = 0, [1] = 2 (matching verdef vd_ndx = 2)
    let vs = versym_off as usize;
    img[vs + 2..vs + 4].copy_from_slice(&2u16.to_le_bytes());

    // verdef: vd_version=1, vd_flags=0, vd_ndx=2, vd_cnt=1, vd_hash, vd_aux=20, vd_next=0
    let vd = verdef_off as usize;
    let vhash = elf_hash(ver.as_bytes());
    img[vd..vd + 2].copy_from_slice(&1u16.to_le_bytes());
    img[vd + 2..vd + 4].copy_from_slice(&0u16.to_le_bytes());
    img[vd + 4..vd + 6].copy_from_slice(&2u16.to_le_bytes());
    img[vd + 6..vd + 8].copy_from_slice(&1u16.to_le_bytes());
    img[vd + 8..vd + 12].copy_from_slice(&vhash.to_le_bytes());
    img[vd + 12..vd + 16].copy_from_slice(&20u32.to_le_bytes());
    img[vd + 16..vd + 20].copy_from_slice(&0u32.to_le_bytes());
    // verdaux at vd + 20: vda_name = ver_name_off, vda_next = 0
    img[vd + 20..vd + 24].copy_from_slice(&ver_name_off.to_le_bytes());
    img[vd + 24..vd + 28].copy_from_slice(&0u32.to_le_bytes());

    // PT_DYNAMIC entries
    let hash_tag = if use_gnu_hash { 0x6fff_fef5u64 } else { 4u64 };
    let dyn_entries: [(u64, u64); 7] = [
        (5, load_vaddr + strtab_off),           // DT_STRTAB
        (6, load_vaddr + symtab_off),           // DT_SYMTAB
        (hash_tag, load_vaddr + hash_off),      // DT_HASH or DT_GNU_HASH
        (0x6fff_fff0, load_vaddr + versym_off), // DT_VERSYM
        (0x6fff_fffc, load_vaddr + verdef_off), // DT_VERDEF
        (0, 0),                                 // DT_NULL
        (0, 0),
    ];
    for (idx, (tag, val)) in dyn_entries.iter().enumerate() {
        let off = dyn_off as usize + idx * 16;
        img[off..off + 8].copy_from_slice(&tag.to_le_bytes());
        img[off + 8..off + 16].copy_from_slice(&val.to_le_bytes());
    }

    img
}

#[test]
fn adr0025_i1_adr0010_i1_linux_artifacts_have_no_dynamic_c_library_deps() {
    let root = repo_root();

    // 1. Only zero-dependency `mimoid` allowed in Cargo.toml / Cargo.lock.
    let cargo_toml = fs::read_to_string(root.join("Cargo.toml")).expect("read Cargo.toml");
    let deps_section = cargo_toml
        .split("[dependencies]")
        .nth(1)
        .unwrap_or("")
        .split('[')
        .next()
        .unwrap_or("");
    for line in deps_section.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let key = trimmed.split('=').next().unwrap_or("").trim();
        assert!(
            matches!(key, "mimoid" | "mimoid-hs"),
            "only zero-dep `mimoid` workspace crates are permitted in `[dependencies]`, got `{trimmed}`"
        );
    }

    // 2. Runtime modules (mod.rs, dns.rs, x509.rs) must gate out std::fs/std::net/std::process on Linux.
    for rel in [
        "src/runtime/mod.rs",
        "src/runtime/dns.rs",
        "src/runtime/x509.rs",
    ] {
        let src = fs::read_to_string(root.join(rel)).expect("read runtime file");
        for (line_idx, line) in src.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.starts_with("//") {
                continue;
            }
            for forbidden_import in ["use std::fs", "use std::net::", "use std::process::"] {
                if trimmed.contains(forbidden_import) {
                    // Must be explicitly cfg-gated away from Linux.
                    let prev_lines: Vec<&str> = src.lines().take(line_idx + 1).collect();
                    let window_start = prev_lines.len().saturating_sub(6);
                    let window = prev_lines[window_start..].join("\n");
                    assert!(
                        window.contains("not(target_os = \"linux\")"),
                        "{rel}:{} `{trimmed}` must be gated with #[cfg(not(target_os = \"linux\"))]",
                        line_idx + 1
                    );
                }
            }
        }
    }

    // 3. CI workflow and tests/adr0007.rs must enforce static musl + `libc` absence check.
    let ci_yml = fs::read_to_string(root.join(".github/workflows/ci.yml")).expect("read ci.yml");
    assert!(
        ci_yml.contains("x86_64-unknown-linux-musl"),
        ".github/workflows/ci.yml must build/test x86_64-unknown-linux-musl"
    );
    assert!(
        ci_yml.contains("crt-static"),
        ".github/workflows/ci.yml must enable +crt-static"
    );
    assert!(
        ci_yml.contains("ldd") && ci_yml.contains("libc"),
        ".github/workflows/ci.yml must check `ldd` for absence of `libc`"
    );

    let adr0007_test =
        fs::read_to_string(root.join("tests/adr0007.rs")).expect("read tests/adr0007.rs");
    assert!(
        adr0007_test.contains("\"libc\""),
        "tests/adr0007.rs ldd check must include \"libc\""
    );

    // 4. On Linux, inspect static musl artifact (if built) and current_exe() (if musl) via `ldd`.
    #[cfg(target_os = "linux")]
    {
        let static_bin = root.join("target/x86_64-unknown-linux-musl/debug/emet");
        if static_bin.exists() {
            let out = Command::new("ldd")
                .arg(&static_bin)
                .output()
                .expect("run ldd on static musl binary");
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            for lib in ["libc", "libssl", "libcrypto", "libresolv"] {
                assert!(
                    !text.contains(lib),
                    "static musl binary must not dynamically link `{lib}`, ldd:\n{text}"
                );
            }
        }
        if cfg!(target_env = "musl") {
            let exe = std::env::current_exe().expect("current_exe");
            let out = Command::new("ldd").arg(&exe).output().expect("run ldd");
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            for lib in ["libc", "libssl", "libcrypto", "libresolv"] {
                assert!(
                    !text.contains(lib),
                    "musl test binary must not dynamically link `{lib}`, ldd:\n{text}"
                );
            }
        }
    }
}

#[test]
fn adr0010_i2_in_memory_pt_dynamic_vdso_resolution_and_fallback() {
    // 1. Valid synthetic PT_LOAD + PT_DYNAMIC with DT_GNU_HASH and non-zero load_vaddr.
    let img_gnu = build_synthetic_pt_dynamic_vdso(
        true,
        "__vdso_clock_gettime",
        0x4000_0280,
        0x4000_0000,
        Some("LINUX_2.6"),
    );
    assert_eq!(
        parse_elf64_vdso_symbol(&img_gnu, "__vdso_clock_gettime", Some("LINUX_2.6")),
        Some(0x280)
    );
    assert_eq!(
        parse_elf64_vdso_symbol(&img_gnu, "__vdso_clock_gettime", Some("WRONG_VER")),
        None
    );

    // 2. Valid synthetic PT_LOAD + PT_DYNAMIC with classic DT_HASH.
    let img_sysv =
        build_synthetic_pt_dynamic_vdso(false, "__vdso_gettimeofday", 0x300, 0, Some("LINUX_2.6"));
    assert_eq!(
        parse_elf64_vdso_symbol(&img_sysv, "__vdso_gettimeofday", Some("LINUX_2.6")),
        Some(0x300)
    );
    assert_eq!(
        parse_elf64_vdso_symbol(&img_sysv, "__vdso_nonexistent", Some("LINUX_2.6")),
        None
    );

    // 3. Corrupted images and AT_SYSINFO_EHDR == 0 must return None / fall back cleanly without panic.
    assert_eq!(
        parse_elf64_vdso_symbol(&[], "__vdso_clock_gettime", None),
        None
    );
    assert_eq!(
        parse_elf64_vdso_symbol(b"not-an-elf-header", "__vdso_clock_gettime", None),
        None
    );
    let mut bad_dyn = img_gnu.clone();
    // Corrupt PT_DYNAMIC p_offset to out-of-bounds.
    bad_dyn[64 + 56 + 8..64 + 56 + 16].copy_from_slice(&0xdead_beefu64.to_le_bytes());
    assert_eq!(
        parse_elf64_vdso_symbol(&bad_dyn, "__vdso_clock_gettime", Some("LINUX_2.6")),
        None
    );
    assert!(os::resolve_vdso_from_ehdr_addr(0).is_none());

    // 4. OS wall_time_secs and monotonic_nanos must succeed (vDSO or fallback syscall).
    let secs = os::wall_time_secs().expect("wall_time_secs succeeds");
    assert!(secs > 1_600_000_000);
    let ns1 = os::monotonic_nanos().expect("monotonic_nanos 1");
    let ns2 = os::monotonic_nanos().expect("monotonic_nanos 2");
    assert!(ns2 >= ns1);
}

#[test]
fn adr0010_i3_getrandom_zero_return_stops_and_time_mul_no_overflow() {
    // 1. `getrandom` returning 0 bytes must return Err instead of looping forever.
    let mut buf = [0u8; 16];
    let err = fill_random_with(&mut buf, |_| Ok(0))
        .expect_err("zero-byte getrandom return must fail explicitly");
    assert_ne!(err.errno, 0);

    // Partial chunks followed by zero also fails.
    let mut calls = 0usize;
    let err2 = fill_random_with(&mut buf, |chunk| {
        calls += 1;
        if calls == 1 {
            chunk[0] = 0xAA;
            Ok(1)
        } else {
            Ok(0)
        }
    })
    .expect_err("subsequent zero-byte return must fail");
    assert_eq!(calls, 2);
    assert_ne!(err2.errno, 0);

    // 2. Checked timespec conversion prevents overflow & negative values.
    assert!(checked_timespec_nanos(i64::MAX, 0).is_err());
    assert!(checked_timespec_nanos(18_446_744_074, 0).is_err());
    assert!(checked_timespec_nanos(-1, 0).is_err());
    assert!(checked_timespec_nanos(1, 1_000_000_000).is_err());
    assert_eq!(checked_timespec_nanos(1, 500_000_000), Ok(1_500_000_000u64));

    // 3. RuntimeHostHandler Time.monotonicNanos must return non-negative BigInt (no i64 wrap).
    let host = RuntimeHostHandler::new();
    let val = host
        .handle_host_effect("Time", "monotonicNanos", &[Value::Unit])
        .expect("Time.monotonicNanos succeeds");
    match val {
        Value::Int(n) => assert!(!n.is_neg() && n > BigInt::zero()),
        other => panic!("expected Value::Int, got {other:?}"),
    }
}

#[test]
fn adr0010_i4_macos_security_framework_trust_integrated_with_x509() {
    let x509_src =
        fs::read_to_string(repo_root().join("src/runtime/x509.rs")).expect("read x509.rs");
    assert!(
        x509_src.contains("SecTrustCreateWithCertificates")
            && x509_src.contains("SecTrustEvaluateWithError"),
        "src/runtime/x509.rs must integrate Security.framework SecTrust APIs"
    );

    let now = now_unix_secs();
    let self_scalar = [0x31u8; 32];
    let untrusted_leaf = build_test_cert_and_key(&CertBuilderParams {
        subject_cn: "untrusted.local".to_owned(),
        issuer_cn: "untrusted.local".to_owned(),
        serial: 99,
        not_before: now - 3600,
        not_after: now + 86_400,
        is_ca: false,
        max_path_len: None,
        san_dns: vec!["untrusted.local".to_owned()],
        ekus: vec![ExtKeyUsage::ServerAuth],
        subject_scalar: self_scalar,
        issuer_scalar: self_scalar,
    });

    let sys_roots = CertPool::load_system_roots();
    #[cfg(target_os = "macos")]
    {
        assert!(
            sys_roots.is_system_trust(),
            "macOS CertPool::load_system_roots must mark system trust mode"
        );
        let err = verify_certificate(
            &untrusted_leaf,
            &VerifyOptions {
                roots: &sys_roots,
                intermediates: &[],
                dns_name: Some("untrusted.local"),
                current_time_secs: now,
                key_usages: &[ExtKeyUsage::ServerAuth],
                distrusted_spki_hashes: &[],
            },
        )
        .expect_err("macOS Security.framework must reject untrusted self-signed certificate");
        assert!(
            matches!(
                err,
                VerifyError::UnknownAuthority
                    | VerifyError::InvalidSignature
                    | VerifyError::HostnameMismatch
            ),
            "unexpected error variant: {err:?}"
        );
    }

    // Even when explicitly trusted in a custom CertPool (for loopback tests),
    // custom X.509 checks (SAN, distrusted SPKI, etc.) still enforce rejection.
    let mut custom_roots = CertPool::new();
    assert!(!custom_roots.is_system_trust());
    custom_roots.add_cert(untrusted_leaf.clone());
    assert_eq!(
        verify_certificate(
            &untrusted_leaf,
            &VerifyOptions {
                roots: &custom_roots,
                intermediates: &[],
                dns_name: Some("wrong.local"),
                current_time_secs: now,
                key_usages: &[ExtKeyUsage::ServerAuth],
                distrusted_spki_hashes: &[],
            },
        )
        .expect_err("SAN mismatch must fail"),
        VerifyError::HostnameMismatch
    );
    let _ = sys_roots;
}

fn build_mock_dns_response(query: &[u8], tc: bool, answers: &[(u16, Vec<u8>)]) -> Vec<u8> {
    let msg = decode_message(query).expect("decode dns query");
    let q = &msg.questions[0];
    let mut out = Vec::new();
    out.extend_from_slice(&msg.header.id.to_be_bytes());
    let mut flags: u16 = 0x8180;
    if tc {
        flags |= 0x0200;
    }
    out.extend_from_slice(&flags.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&(answers.len() as u16).to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    for label in q.name.split('.') {
        if !label.is_empty() {
            out.push(label.len() as u8);
            out.extend_from_slice(label.as_bytes());
        }
    }
    out.push(0);
    out.extend_from_slice(&q.qtype.to_be_bytes());
    out.extend_from_slice(&q.qclass.to_be_bytes());
    for (rtype, rdata) in answers {
        out.extend_from_slice(&[0xC0, 0x0C]);
        out.extend_from_slice(&rtype.to_be_bytes());
        out.extend_from_slice(&1u16.to_be_bytes());
        out.extend_from_slice(&60u32.to_be_bytes());
        out.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
        out.extend_from_slice(rdata);
    }
    out
}

#[test]
fn adr0010_a1_direct_syscall_runtime_host_and_network_work_on_linux() {
    let tmp = std::env::temp_dir().join(format!("emet_adr0010_a1_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).expect("create temp root");

    // 1. RuntimeHostHandler: File / Dir / Path / Env / Time / Process.
    let host = RuntimeHostHandler::with_sandbox_root(tmp.clone());
    host.handle_host_effect(
        "Dir",
        "createDir",
        &[Value::String("sub/nested".to_owned())],
    )
    .expect("Dir.createDir");
    host.handle_host_effect(
        "File",
        "write",
        &[
            Value::String("sub/nested/hello.txt".to_owned()),
            Value::String("syscall-ok".to_owned()),
        ],
    )
    .expect("File.write");
    assert_eq!(
        host.handle_host_effect(
            "File",
            "exists",
            &[Value::String("sub/nested/hello.txt".to_owned())],
        )
        .expect("File.exists"),
        Value::Bool(true)
    );
    assert_eq!(
        host.handle_host_effect(
            "File",
            "read",
            &[Value::String("sub/nested/hello.txt".to_owned())],
        )
        .expect("File.read"),
        Value::String("syscall-ok".to_owned())
    );
    let listed = host
        .handle_host_effect("Dir", "listDir", &[Value::String("sub/nested".to_owned())])
        .expect("Dir.listDir");
    assert_eq!(
        listed,
        Value::List(vec![Value::String("hello.txt".to_owned())])
    );

    let canon = host
        .handle_host_effect(
            "Path",
            "canonicalize",
            &[Value::String("sub/nested/hello.txt".to_owned())],
        )
        .expect("Path.canonicalize");
    match canon {
        Value::String(s) => assert!(s.ends_with("sub/nested/hello.txt")),
        other => panic!("expected String, got {other:?}"),
    }

    host.handle_host_effect(
        "File",
        "remove",
        &[Value::String("sub/nested/hello.txt".to_owned())],
    )
    .expect("File.remove");
    assert_eq!(
        host.handle_host_effect(
            "Path",
            "pathExists",
            &[Value::String("sub/nested/hello.txt".to_owned())],
        )
        .expect("Path.pathExists"),
        Value::Bool(false)
    );
    host.handle_host_effect("Dir", "removeDir", &[Value::String("sub".to_owned())])
        .expect("Dir.removeDir");

    // Unsandboxed host: Env.lookupEnv, Env.getArgs, Dir.currentDir, Process.run.
    let unsandboxed = RuntimeHostHandler::new();
    let cwd_val = unsandboxed
        .handle_host_effect("Dir", "currentDir", &[Value::Unit])
        .expect("Dir.currentDir");
    assert!(matches!(cwd_val, Value::String(s) if !s.is_empty()));
    let args_val = unsandboxed
        .handle_host_effect("Env", "getArgs", &[Value::Unit])
        .expect("Env.getArgs");
    assert!(matches!(args_val, Value::List(ref v) if !v.is_empty()));
    let path_env = unsandboxed
        .handle_host_effect("Env", "lookupEnv", &[Value::String("PATH".to_owned())])
        .expect("Env.lookupEnv");
    assert!(matches!(
        path_env,
        Value::Data { ref ctor_name, .. } if ctor_name == "Just"
    ));
    let proc_exit = unsandboxed
        .handle_host_effect(
            "Process",
            "run",
            &[
                Value::String("/bin/sh".to_owned()),
                Value::List(vec![
                    Value::String("-c".to_owned()),
                    Value::String("exit 0".to_owned()),
                ]),
            ],
        )
        .expect("Process.run");
    assert_eq!(proc_exit, Value::Int(BigInt::from_i64(0)));

    // 2. DnsResolver UDP + TCP fallback loopback.
    let tcp_listener = TcpListener::bind("127.0.0.1:0").expect("bind TCP");
    let addr = tcp_listener.local_addr().expect("tcp addr");
    let udp_sock = UdpSocket::bind(addr).expect("bind UDP");
    udp_sock
        .set_read_timeout(Some(Duration::from_secs(3)))
        .expect("udp timeout");
    let h_udp = thread::spawn(move || {
        let mut buf = [0u8; MAX_DNS_PACKET_SIZE];
        let (n, peer) = udp_sock.recv_from(&mut buf).expect("recv udp");
        let resp = build_mock_dns_response(&buf[..n], true, &[]);
        udp_sock.send_to(&resp, peer).expect("send tc=1");
    });
    let h_tcp = thread::spawn(move || {
        let (mut stream, _) = tcp_listener.accept().expect("accept tcp");
        let mut len_buf = [0u8; 2];
        stream.read_exact(&mut len_buf).expect("read len");
        let len = usize::from(u16::from_be_bytes(len_buf));
        let mut qbuf = vec![0u8; len];
        stream.read_exact(&mut qbuf).expect("read query");
        let resp = build_mock_dns_response(&qbuf, false, &[(1, vec![127, 0, 0, 9])]);
        stream
            .write_all(&(resp.len() as u16).to_be_bytes())
            .expect("write len");
        stream.write_all(&resp).expect("write resp");
    });

    let mut cfg = DnsConfig::parse_resolv_conf(&format!(
        "nameserver {addr}\noptions timeout:2 attempts:1\n"
    ));
    cfg.single_request = true;
    let resolver = DnsResolver::with_config(cfg, HostsTable::default());
    let msg = resolver
        .query("adr0010.local", RecordType::A)
        .expect("DNS query over direct syscall / OS sockets");
    assert_eq!(msg.ipv4_addrs(), vec![Ipv4Addr::new(127, 0, 0, 9)]);
    h_udp.join().expect("udp join");
    h_tcp.join().expect("tcp join");

    // 3. CertPool::load_linux_roots_from_paths and TlsConnection loopback.
    let now = now_unix_secs();
    let root_scalar = [0x41u8; 32];
    let leaf_scalar = [0x42u8; 32];
    let root = build_test_cert_and_key(&CertBuilderParams {
        subject_cn: "ADR0010 Root".to_owned(),
        issuer_cn: "ADR0010 Root".to_owned(),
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
        subject_cn: "adr0010.tls".to_owned(),
        issuer_cn: "ADR0010 Root".to_owned(),
        serial: 2,
        not_before: now - 3600,
        not_after: now + 86_400,
        is_ca: false,
        max_path_len: None,
        san_dns: vec!["adr0010.tls".to_owned()],
        ekus: vec![ExtKeyUsage::ServerAuth],
        subject_scalar: leaf_scalar,
        issuer_scalar: root_scalar,
    });
    let mut roots = CertPool::new();
    roots.add_cert(root);
    let _loaded = CertPool::load_linux_roots_from_paths(&[], std::slice::from_ref(&tmp));

    let tls_listener = TcpListener::bind("127.0.0.1:0").expect("bind tls");
    let tls_addr = tls_listener.local_addr().expect("tls addr");
    let srv_leaf = leaf.clone();
    let srv_h = thread::spawn(move || {
        let (stream, _) = tls_listener.accept().expect("accept tls");
        let mut conn = TlsConnection::accept(
            stream,
            TlsServerConfig {
                cert_chain: vec![srv_leaf],
                signing_key_p256_scalar: leaf_scalar,
                version: TlsVersion::Tls13,
            },
        )
        .expect("server tls accept");
        let mut b = [0u8; 16];
        let n = conn.read(&mut b).expect("srv read");
        assert_eq!(&b[..n], b"hi");
        conn.write_all(b"ok").expect("srv write");
    });
    let client_stream = std::net::TcpStream::connect(tls_addr).expect("connect tls");
    let mut cli = TlsConnection::connect(
        client_stream,
        TlsClientConfig {
            server_name: "adr0010.tls".to_owned(),
            roots: &roots,
            min_version: TlsVersion::Tls13,
            max_version: TlsVersion::Tls13,
            current_time_secs: now,
        },
    )
    .expect("client tls handshake");
    cli.write_all(b"hi").expect("cli write");
    let mut reply = [0u8; 16];
    let n = cli.read(&mut reply).expect("cli read");
    assert_eq!(&reply[..n], b"ok");
    srv_h.join().expect("srv join");

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn adr0010_a2_macos_blocking_signote_and_linux_openat_fcntl_verified() {
    // 1. Cross-platform SigNote blocking wait (`sigNoteSleep`) + non-blocking wake.
    let note = Arc::new(SigNote::new().expect("SigNote::new"));
    assert!(!note.try_wait().expect("initially empty"));

    #[cfg(target_os = "macos")]
    {
        assert!(
            !note.read_is_nonblocking(),
            "macOS SigNote read_fd must be blocking (Go os_darwin.go:118)"
        );
        assert!(
            note.write_is_nonblocking(),
            "macOS SigNote write_fd must be O_NONBLOCK (Go os_darwin.go:120)"
        );
    }

    let woken_done = Arc::new(AtomicBool::new(false));
    let note_bg = Arc::clone(&note);
    let done_bg = Arc::clone(&woken_done);
    let sleeper = thread::spawn(move || {
        note_bg.wait().expect("SigNote::wait unblocks on wake");
        done_bg.store(true, Ordering::SeqCst);
    });
    thread::sleep(Duration::from_millis(25));
    assert!(
        !woken_done.load(Ordering::SeqCst),
        "SigNote::wait must remain blocked before wake()"
    );
    note.wake().expect("SigNote::wake");
    sleeper.join().expect("sleeper join");
    assert!(woken_done.load(Ordering::SeqCst));

    // 2. Boundary validation for linux::openat arguments (runs on both macOS and Linux).
    assert_eq!(validate_linux_openat_args(b""), Err(OsError { errno: 22 }));
    assert_eq!(
        validate_linux_openat_args(b"/etc/hosts"),
        Err(OsError { errno: 22 })
    );
    assert_eq!(
        validate_linux_openat_args(b"/etc/\0hosts\0"),
        Err(OsError { errno: 22 })
    );
    assert_eq!(validate_linux_openat_args(b"/etc/hosts\0"), Ok(()));

    // 3. Direct linux::openat and linux::fcntl verification on Linux.
    #[cfg(target_os = "linux")]
    {
        use emet::runtime::os::linux;
        let p = format!("/tmp/emet_adr0010_openat_{}.txt\0", std::process::id());
        let fd = linux::openat(
            linux::AT_FDCWD,
            p.as_bytes(),
            linux::O_CREAT | linux::O_WRONLY | linux::O_TRUNC | linux::O_CLOEXEC,
            0o600,
        )
        .expect("linux::openat create");
        let fd_flags = linux::fcntl(fd, linux::F_GETFD, 0).expect("F_GETFD");
        assert_ne!(fd_flags & linux::FD_CLOEXEC, 0);
        let fl_flags = linux::fcntl(fd, linux::F_GETFL, 0).expect("F_GETFL");
        linux::fcntl(fd, linux::F_SETFL, fl_flags | linux::O_NONBLOCK).expect("F_SETFL");
        let fl_after = linux::fcntl(fd, linux::F_GETFL, 0).expect("F_GETFL after");
        assert_ne!(fl_after & linux::O_NONBLOCK, 0);
        assert_eq!(linux::write_fd(fd, b"openat-ok").expect("write_fd"), 9);
        linux::close_fd(fd).expect("close_fd");

        let rfd = linux::openat(
            linux::AT_FDCWD,
            p.as_bytes(),
            linux::O_RDONLY | linux::O_CLOEXEC,
            0,
        )
        .expect("linux::openat read");
        let mut buf = [0u8; 16];
        let n = linux::read_fd(rfd, &mut buf).expect("read_fd");
        assert_eq!(&buf[..n], b"openat-ok");
        linux::close_fd(rfd).expect("close rfd");
        linux::unlinkat(linux::AT_FDCWD, p.as_bytes(), 0).expect("unlinkat");
    }
}

#[test]
fn adr0010_a3_lean4_vdso_and_syscall_model_verified_without_sorry() {
    let lean_path = repo_root().join("formal/VdsoAndSyscall.lean");
    assert!(
        lean_path.exists(),
        "formal/VdsoAndSyscall.lean must exist: {}",
        lean_path.display()
    );
    let lean_src = fs::read_to_string(&lean_path).expect("read formal/VdsoAndSyscall.lean");
    for forbidden in ["sorry", "admit"] {
        assert!(
            !lean_src
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .any(|tok| tok == forbidden),
            "forbidden token `{forbidden}` found in formal/VdsoAndSyscall.lean"
        );
    }
    for required in ["vaddrToOffset", "checkedTimespecNanos"] {
        assert!(
            lean_src.contains(required),
            "formal/VdsoAndSyscall.lean must define `{required}`"
        );
    }

    if let Ok(out) = Command::new("lean").arg(&lean_path).output() {
        assert!(
            out.status.success(),
            "lean {} failed:\nstdout: {}\nstderr: {}",
            lean_path.display(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    } else if std::env::var("EMET_REQUIRE_LEAN").ok().as_deref() == Some("1") {
        panic!("lean binary required by EMET_REQUIRE_LEAN=1 but not found in PATH");
    }
    let _ = Path::new("formal/VdsoAndSyscall.lean");
}
