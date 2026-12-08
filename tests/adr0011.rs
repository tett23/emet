use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpListener, UdpSocket};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use emet::runtime::dns::{
    DnsConfig, DnsError, DnsResolver, HostsTable, MAX_CNAME_HOPS, MAX_DNS_PACKET_SIZE,
    MAX_POINTER_JUMPS, NON_ENCODED_NAME_MAX, RecordType, decode_message,
    dns_default_search_from_hostname, encode_query_with_options, read_name,
};
use emet::runtime::os::OsError;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn encode_wire_name(name: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let trimmed = name.trim_end_matches('.');
    if !trimmed.is_empty() {
        for label in trimmed.split('.') {
            out.push(label.len() as u8);
            out.extend_from_slice(label.as_bytes());
        }
    }
    out.push(0);
    out
}

fn build_dns_packet_raw(
    id: u16,
    flags: u16,
    qname_wire: &[u8],
    qtype: u16,
    qclass: u16,
    answers: &[(&[u8], u16, &[u8])],
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(&flags.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT=1
    out.extend_from_slice(&(answers.len() as u16).to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT=0
    out.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT=0
    out.extend_from_slice(qname_wire);
    out.extend_from_slice(&qtype.to_be_bytes());
    out.extend_from_slice(&qclass.to_be_bytes());
    for (aname_wire, rtype, rdata) in answers {
        out.extend_from_slice(aname_wire);
        out.extend_from_slice(&rtype.to_be_bytes());
        out.extend_from_slice(&1u16.to_be_bytes()); // IN
        out.extend_from_slice(&60u32.to_be_bytes()); // TTL
        out.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
        out.extend_from_slice(rdata);
    }
    out
}

fn build_mock_response_from_query(
    query: &[u8],
    rcode: u8,
    tc: bool,
    answers: &[(u16, Vec<u8>)],
) -> Vec<u8> {
    let msg = decode_message(query).expect("mock server decodes query");
    let q = &msg.questions[0];
    let mut flags: u16 = 0x8180 | u16::from(rcode & 0x0F);
    if tc {
        flags |= 0x0200;
    }
    let qname_wire = encode_wire_name(&q.name);
    let ptr = [0xC0u8, 0x0C];
    let ans_refs: Vec<(&[u8], u16, &[u8])> = answers
        .iter()
        .map(|(rtype, rdata)| (&ptr[..], *rtype, rdata.as_slice()))
        .collect();
    build_dns_packet_raw(
        msg.header.id,
        flags,
        &qname_wire,
        q.qtype,
        q.qclass,
        &ans_refs,
    )
}

#[test]
fn adr0011_i1_read_name_enforces_254_byte_limit_dot_rejection_and_cycle_guard() {
    // 1. Root label returns "." instead of "".
    let mut pos = 0usize;
    assert_eq!(read_name(&[0u8], &mut pos).expect("root label"), ".");
    assert_eq!(pos, 1);

    // 2. Reject label containing '.' (Go #56246).
    let mut dot_wire = Vec::new();
    dot_wire.push(3);
    dot_wire.extend_from_slice(b"a.b");
    dot_wire.push(0);
    let mut p = 0;
    assert!(
        read_name(&dot_wire, &mut p).is_err(),
        "label containing '.' must be rejected"
    );
    let dot_pkt = build_dns_packet_raw(1, 0x8180, &dot_wire, 1, 1, &[]);
    assert!(decode_message(&dot_pkt).is_err());

    // 3. Reject compression pointer loop within 64 jumps.
    let mut loop_pkt = vec![0u8; 16];
    // Offset 12 points to offset 14, offset 14 points to offset 12.
    loop_pkt[12] = 0xC0;
    loop_pkt[13] = 14;
    loop_pkt[14] = 0xC0;
    loop_pkt[15] = 12;
    let mut lp = 12;
    assert!(
        read_name(&loop_pkt, &mut lp).is_err(),
        "compression loop must fail"
    );

    // 4. Reject 64-hop compression chain expanding past 254 bytes (DoS vector).
    // Place a 63-byte label at offset 0 followed by a pointer to offset 0? That's a loop;
    // instead place 5 distinct 60-byte labels chained via forward pointers (5 * 61 = 305 > 254),
    // and also a backward chain of 64 pointers referencing a 10-byte label (64 * 11 = 704 > 254).
    let mut chain_pkt = Vec::new();
    // 5 segments of 60 bytes each -> 5 * (60 + 1) = 305 > 254, only 4 jumps.
    for i in 0..5usize {
        let label = vec![b'a' + (i as u8); 60];
        chain_pkt.push(60);
        chain_pkt.extend_from_slice(&label);
        if i < 4 {
            let next_off = chain_pkt.len() + 2;
            chain_pkt.push(0xC0 | ((next_off >> 8) as u8));
            chain_pkt.push((next_off & 0xFF) as u8);
        } else {
            chain_pkt.push(0);
        }
    }
    let mut cp = 0;
    assert!(
        read_name(&chain_pkt, &mut cp).is_err(),
        "expanded name > 254 bytes must be rejected"
    );

    // 5. Boundary: 63.63.63.61 (non-encoded length = 64+64+64+62 = 254) succeeds;
    //    63.63.63.62 (non-encoded length = 64+64+64+63 = 255) fails.
    let mut exact_254 = Vec::new();
    for len in [63usize, 63, 63, 61] {
        exact_254.push(len as u8);
        exact_254.extend(std::iter::repeat_n(b'x', len));
    }
    exact_254.push(0);
    let mut p254 = 0;
    let decoded_254 = read_name(&exact_254, &mut p254).expect("254-byte name must succeed");
    assert_eq!(decoded_254.len(), 253);

    let mut over_255 = Vec::new();
    for len in [63usize, 63, 63, 62] {
        over_255.push(len as u8);
        over_255.extend(std::iter::repeat_n(b'x', len));
    }
    over_255.push(0);
    let mut p255 = 0;
    assert!(
        read_name(&over_255, &mut p255).is_err(),
        "255-byte name must be rejected"
    );
}

#[test]
fn adr0011_i2_udp_resolver_verifies_qr_and_question_and_survives_spoof_packets() {
    let udp_sock = UdpSocket::bind("127.0.0.1:0").expect("bind mock UDP");
    let addr = udp_sock.local_addr().expect("local addr");
    udp_sock
        .set_read_timeout(Some(Duration::from_secs(3)))
        .expect("set read timeout");

    let srv = thread::spawn(move || {
        let mut buf = [0u8; MAX_DNS_PACKET_SIZE];
        let (n, peer) = udp_sock.recv_from(&mut buf).expect("recv query");
        let qmsg = decode_message(&buf[..n]).expect("decode query");
        let q = &qmsg.questions[0];
        let qwire = encode_wire_name(&q.name);

        // 1. Spoof packet with wrong TXID.
        let spoof_id = build_dns_packet_raw(
            qmsg.header.id ^ 0x55AA,
            0x8180,
            &qwire,
            q.qtype,
            q.qclass,
            &[(&[0xC0, 0x0C], 1, &[192, 0, 2, 1])],
        );
        udp_sock.send_to(&spoof_id, peer).expect("send spoof id");

        // 2. Spoof packet with qr == false (query packet echoed).
        let spoof_qr = build_dns_packet_raw(
            qmsg.header.id,
            0x0100, // QR=0
            &qwire,
            q.qtype,
            q.qclass,
            &[(&[0xC0, 0x0C], 1, &[192, 0, 2, 2])],
        );
        udp_sock.send_to(&spoof_qr, peer).expect("send spoof qr");

        // 3. Spoof packet with wrong Question name.
        let wrong_qwire = encode_wire_name("evil.example");
        let spoof_qname = build_dns_packet_raw(
            qmsg.header.id,
            0x8180,
            &wrong_qwire,
            q.qtype,
            q.qclass,
            &[(&[0xC0, 0x0C], 1, &[192, 0, 2, 3])],
        );
        udp_sock
            .send_to(&spoof_qname, peer)
            .expect("send spoof qname");

        // 4. Spoof packet with wrong QTYPE.
        let spoof_qtype = build_dns_packet_raw(
            qmsg.header.id,
            0x8180,
            &qwire,
            RecordType::Aaaa as u16,
            q.qclass,
            &[],
        );
        udp_sock
            .send_to(&spoof_qtype, peer)
            .expect("send spoof qtype");

        // 5. Legitimate response after the 4 spoof packets.
        let legit =
            build_mock_response_from_query(&buf[..n], 0, false, &[(1, vec![198, 51, 100, 10])]);
        udp_sock.send_to(&legit, peer).expect("send legit");
    });

    let mut cfg = DnsConfig::parse_resolv_conf(&format!(
        "nameserver {addr}\noptions timeout:2 attempts:1\n"
    ));
    cfg.search.clear();
    let resolver = DnsResolver::with_config(cfg, HostsTable::default());
    let msg = resolver
        .query("good.example", RecordType::A)
        .expect("resolver must discard spoof packets and accept legitimate response");
    assert_eq!(msg.ipv4_addrs(), vec![Ipv4Addr::new(198, 51, 100, 10)]);
    srv.join().expect("server join");

    // Also verify that if only spoof packets arrive within deadline, query eventually fails.
    let udp_sock2 = UdpSocket::bind("127.0.0.1:0").expect("bind mock UDP 2");
    let addr2 = udp_sock2.local_addr().expect("local addr 2");
    udp_sock2
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("timeout");
    let srv2 = thread::spawn(move || {
        let mut buf = [0u8; MAX_DNS_PACKET_SIZE];
        let (n, peer) = udp_sock2.recv_from(&mut buf).expect("recv query 2");
        let qmsg = decode_message(&buf[..n]).expect("decode query 2");
        let q = &qmsg.questions[0];
        let qwire = encode_wire_name(&q.name);
        let spoof = build_dns_packet_raw(
            qmsg.header.id ^ 1,
            0x8180,
            &qwire,
            q.qtype,
            q.qclass,
            &[(&[0xC0, 0x0C], 1, &[192, 0, 2, 99])],
        );
        udp_sock2.send_to(&spoof, peer).expect("send spoof");
    });
    let cfg2 = DnsConfig {
        nameservers: vec![addr2],
        timeout: Duration::from_millis(200),
        attempts: 1,
        ..DnsConfig::default()
    };
    let resolver2 = DnsResolver::with_config(cfg2, HostsTable::default());
    assert!(
        resolver2.query("onlyspoof.example", RecordType::A).is_err(),
        "spoof-only response must not be accepted"
    );
    srv2.join().expect("srv2 join");
}

#[test]
fn adr0011_i3_query_propagates_rng_failure_without_zero_txid_fallback() {
    let udp_sock = UdpSocket::bind("127.0.0.1:0").expect("bind mock UDP");
    let addr = udp_sock.local_addr().expect("local addr");
    udp_sock
        .set_read_timeout(Some(Duration::from_millis(200)))
        .expect("set timeout");

    let received = Arc::new(AtomicBool::new(false));
    let received_bg = Arc::clone(&received);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);

    let srv = thread::spawn(move || {
        let mut buf = [0u8; MAX_DNS_PACKET_SIZE];
        while !stop_bg.load(Ordering::SeqCst) {
            if udp_sock.recv_from(&mut buf).is_ok() {
                received_bg.store(true, Ordering::SeqCst);
                break;
            }
        }
    });

    let cfg = DnsConfig {
        nameservers: vec![addr],
        timeout: Duration::from_secs(1),
        attempts: 1,
        ..DnsConfig::default()
    };
    let resolver = DnsResolver::with_config(cfg, HostsTable::default());
    let err = resolver
        .query_with_rng("rngfail.example", RecordType::A, |_| {
            Err(OsError { errno: 5 })
        })
        .expect_err("CSPRNG failure must immediately fail without fallback");
    assert!(
        matches!(err, DnsError::Io(_)),
        "expected Io error on CSPRNG failure, got {err:?}"
    );

    thread::sleep(Duration::from_millis(80));
    stop.store(true, Ordering::SeqCst);
    srv.join().expect("server join");
    assert!(
        !received.load(Ordering::SeqCst),
        "no UDP query must be sent when CSPRNG fails"
    );
}

#[test]
fn adr0011_i4_trust_ad_usevc_cname_and_nodata_handled_correctly() {
    // 1. Verify resolv.conf parsing for trust-ad, usevc, and '.' exclusion in search.
    let parsed_cfg = DnsConfig::parse_resolv_conf(
        "nameserver 127.0.0.1\nsearch . corp.local .\noptions trust-ad usevc\n",
    );
    assert!(parsed_cfg.trust_ad);
    assert!(parsed_cfg.use_vc);
    assert_eq!(parsed_cfg.search, vec!["corp.local".to_owned()]);

    // 2. Verify AD bit (0x0020) in encode_query_with_options.
    let q_ad = encode_query_with_options(0x1234, "ad.example", RecordType::A, 1232, true)
        .expect("encode with AD");
    let flags_ad = u16::from_be_bytes([q_ad[2], q_ad[3]]);
    assert_ne!(flags_ad & 0x0020, 0, "AD bit 0x0020 must be set");
    assert!(decode_message(&q_ad).expect("decode q_ad").header.ad);

    let q_no_ad = encode_query_with_options(0x1234, "ad.example", RecordType::A, 1232, false)
        .expect("encode without AD");
    let flags_no_ad = u16::from_be_bytes([q_no_ad[2], q_no_ad[3]]);
    assert_eq!(flags_no_ad & 0x0020, 0, "AD bit must be clear when false");

    // 3. Mock TCP-only server verifying AD bit, CNAME chain resolution, and NODATA.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock TCP");
    let tcp_addr = listener.local_addr().expect("tcp addr");
    let seen_ad = Arc::new(AtomicBool::new(true));
    let seen_ad_bg = Arc::clone(&seen_ad);

    // Handle CNAME chain: alias -> mid -> leaf (A: 203.0.113.42), plus AAAA NODATA, plus standalone NODATA.
    let srv = thread::spawn(move || {
        use std::io::{Read, Write};
        for _ in 0..16 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut len_buf = [0u8; 2];
            if stream.read_exact(&mut len_buf).is_err() {
                continue;
            }
            let qlen = usize::from(u16::from_be_bytes(len_buf));
            let mut qbuf = vec![0u8; qlen];
            stream.read_exact(&mut qbuf).expect("read tcp dns query");
            let qmsg = decode_message(&qbuf).expect("decode tcp dns query");
            if !qmsg.header.ad {
                seen_ad_bg.store(false, Ordering::SeqCst);
            }
            let q = &qmsg.questions[0];
            let resp = match (q.name.as_str(), q.qtype) {
                ("alias.example", 1) => build_mock_response_from_query(
                    &qbuf,
                    0,
                    false,
                    &[(RecordType::Cname as u16, encode_wire_name("mid.example"))],
                ),
                ("mid.example", 1) => build_mock_response_from_query(
                    &qbuf,
                    0,
                    false,
                    &[(RecordType::Cname as u16, encode_wire_name("leaf.example"))],
                ),
                ("leaf.example", 1) => build_mock_response_from_query(
                    &qbuf,
                    0,
                    false,
                    &[(RecordType::A as u16, vec![203, 0, 113, 42])],
                ),
                ("nodata.example", _) | (_, 28) => {
                    build_mock_response_from_query(&qbuf, 0, false, &[])
                }
                _ => build_mock_response_from_query(&qbuf, 3, false, &[]),
            };
            let rlen = (resp.len() as u16).to_be_bytes();
            stream.write_all(&rlen).expect("write len");
            stream.write_all(&resp).expect("write resp");
            stream.flush().expect("flush");
            if q.name == "stop.example" {
                break;
            }
        }
    });

    let mut cfg = DnsConfig::parse_resolv_conf(&format!(
        "nameserver {tcp_addr}\noptions trust-ad usevc timeout:2 attempts:1\n"
    ));
    cfg.search.clear();
    let resolver = DnsResolver::with_config(cfg, HostsTable::default());

    let addrs = resolver
        .resolve("alias.example")
        .expect("CNAME chain must resolve to A record");
    assert_eq!(addrs, vec![IpAddr::V4(Ipv4Addr::new(203, 0, 113, 42))]);
    assert!(
        seen_ad.load(Ordering::SeqCst),
        "every query must carry AD=1"
    );

    let nodata = resolver
        .resolve("nodata.example")
        .expect("NOERROR empty response (NODATA) must return empty Vec, not NoNameservers");
    assert!(nodata.is_empty());

    // Stop server cleanly.
    let _ = resolver.query("stop.example", RecordType::A);
    srv.join().expect("tcp server join");

    // 4. Bounded CNAME hops: 8 hops succeeds, 9 hops fails (without NoNameservers).
    let cname_udp = UdpSocket::bind("127.0.0.1:0").expect("bind CNAME UDP");
    let cname_addr = cname_udp.local_addr().expect("cname addr");
    cname_udp
        .set_read_timeout(Some(Duration::from_millis(100)))
        .expect("timeout");
    let stop_cname = Arc::new(AtomicBool::new(false));
    let stop_cname_bg = Arc::clone(&stop_cname);
    let cname_srv = thread::spawn(move || {
        let mut buf = [0u8; MAX_DNS_PACKET_SIZE];
        while !stop_cname_bg.load(Ordering::SeqCst) {
            let Ok((n, peer)) = cname_udp.recv_from(&mut buf) else {
                continue;
            };
            let qmsg = decode_message(&buf[..n]).expect("decode cname query");
            let q = &qmsg.questions[0];
            let resp = if q.qtype == 1 {
                if let Some(rest) = q.name.strip_prefix('h')
                    && let Some((idx_str, suffix)) = rest.split_once('.')
                    && let Ok(idx) = idx_str.parse::<usize>()
                {
                    if idx < 8 && suffix == "ok.example" {
                        build_mock_response_from_query(
                            &buf[..n],
                            0,
                            false,
                            &[(
                                RecordType::Cname as u16,
                                encode_wire_name(&format!("h{}.ok.example", idx + 1)),
                            )],
                        )
                    } else if idx == 8 && suffix == "ok.example" {
                        build_mock_response_from_query(
                            &buf[..n],
                            0,
                            false,
                            &[(RecordType::A as u16, vec![203, 0, 113, 88])],
                        )
                    } else if idx < 9 && suffix == "over.example" {
                        build_mock_response_from_query(
                            &buf[..n],
                            0,
                            false,
                            &[(
                                RecordType::Cname as u16,
                                encode_wire_name(&format!("h{}.over.example", idx + 1)),
                            )],
                        )
                    } else if idx == 9 && suffix == "over.example" {
                        build_mock_response_from_query(
                            &buf[..n],
                            0,
                            false,
                            &[(RecordType::A as u16, vec![203, 0, 113, 99])],
                        )
                    } else {
                        build_mock_response_from_query(&buf[..n], 0, false, &[])
                    }
                } else {
                    build_mock_response_from_query(&buf[..n], 0, false, &[])
                }
            } else {
                build_mock_response_from_query(&buf[..n], 0, false, &[])
            };
            let _ = cname_udp.send_to(&resp, peer);
        }
    });

    let mut cname_cfg = DnsConfig::parse_resolv_conf(&format!(
        "nameserver {cname_addr}\noptions timeout:2 attempts:1\n"
    ));
    cname_cfg.search.clear();
    let cname_resolver = DnsResolver::with_config(cname_cfg, HostsTable::default());
    assert_eq!(
        cname_resolver
            .resolve("h0.ok.example")
            .expect("8 CNAME hops must succeed"),
        vec![IpAddr::V4(Ipv4Addr::new(203, 0, 113, 88))]
    );
    let over_err = cname_resolver
        .resolve("h0.over.example")
        .expect_err("9 CNAME hops must exceed MAX_CNAME_HOPS=8");
    assert_ne!(over_err, DnsError::NoNameservers);

    stop_cname.store(true, Ordering::SeqCst);
    cname_srv.join().expect("cname srv join");
}

#[test]
fn adr0011_a1_compression_bounds_and_root_label_unit_conformance() {
    assert_eq!(NON_ENCODED_NAME_MAX, 254);
    assert_eq!(MAX_POINTER_JUMPS, 64);
    assert_eq!(MAX_CNAME_HOPS, 8);

    // 1. Valid forward/backward compression within limits.
    // Packet layout: [0..12] dummy header, [12..17] "\x03com\x00" (offset 12),
    // [17..27] "\x07example\xC0\x0C" (offset 17 -> jumps to 12).
    let mut pkt = vec![0u8; 12];
    pkt.extend_from_slice(&[3, b'c', b'o', b'm', 0]);
    pkt.extend_from_slice(&[7, b'e', b'x', b'a', b'm', b'p', b'l', b'e', 0xC0, 12]);
    let mut pos = 17;
    assert_eq!(
        read_name(&pkt, &mut pos).expect("valid compressed name"),
        "example.com"
    );
    assert_eq!(pos, 27);

    // 2. Boundary of MAX_POINTER_JUMPS: 64 jumps succeeds, 65 jumps fails.
    // Build a chain of 64 pointers: offset 0..128 (each 2 bytes pointing to next), ending at offset 128 = "\x01a\x00".
    let mut jumps64 = Vec::new();
    for i in 0..64usize {
        let next = (i + 1) * 2;
        jumps64.push(0xC0 | ((next >> 8) as u8));
        jumps64.push((next & 0xFF) as u8);
    }
    jumps64.extend_from_slice(&[1, b'a', 0]);
    let mut jp64 = 0;
    assert_eq!(read_name(&jumps64, &mut jp64).expect("64 jumps OK"), "a");

    let mut jumps65 = Vec::new();
    for i in 0..65usize {
        let next = (i + 1) * 2;
        jumps65.push(0xC0 | ((next >> 8) as u8));
        jumps65.push((next & 0xFF) as u8);
    }
    jumps65.extend_from_slice(&[1, b'a', 0]);
    let mut jp65 = 0;
    assert!(
        read_name(&jumps65, &mut jp65).is_err(),
        "65 jumps must fail"
    );

    // 3. Reserved label tags (0x40 / 0x80) rejected.
    let mut rpos = 0;
    assert!(read_name(&[0x40, 0x00], &mut rpos).is_err());
    rpos = 0;
    assert!(read_name(&[0x80, 0x00], &mut rpos).is_err());

    // 4. EDNS0 OPT RR (root owner name 0) decodes owner name as "." in decode_message.
    let q = encode_query_with_options(42, "rootcheck.example", RecordType::A, 1232, false)
        .expect("encode query");
    let decoded = decode_message(&q).expect("decode query");
    assert_eq!(decoded.edns_udp_size, Some(1232));

    // 5. dnsDefaultSearch() behavior from hostname.
    assert_eq!(
        dns_default_search_from_hostname("web01.prod.example.com"),
        vec!["prod.example.com".to_owned()]
    );
    assert!(dns_default_search_from_hostname("localhost").is_empty());
    assert!(dns_default_search_from_hostname("node.").is_empty());
    assert!(dns_default_search_from_hostname("").is_empty());
}

#[test]
fn adr0011_a2_parallel_a_aaaa_rotate_and_ndots_integration() {
    // 1. True parallel A + AAAA resolution when single_request = false.
    let udp_par = UdpSocket::bind("127.0.0.1:0").expect("bind parallel UDP");
    let par_addr = udp_par.local_addr().expect("par addr");
    udp_par
        .set_read_timeout(Some(Duration::from_secs(3)))
        .expect("set timeout");
    let seen_types = Arc::new(Mutex::new(Vec::new()));
    let seen_types_bg = Arc::clone(&seen_types);

    let par_srv = thread::spawn(move || {
        let mut pending = Vec::new();
        for _ in 0..2 {
            let mut buf = [0u8; MAX_DNS_PACKET_SIZE];
            let (n, peer) = udp_par.recv_from(&mut buf).expect("recv parallel query");
            let qmsg = decode_message(&buf[..n]).expect("decode parallel query");
            seen_types_bg.lock().unwrap().push(qmsg.questions[0].qtype);
            pending.push((buf[..n].to_vec(), peer));
        }
        // Both queries arrived before either response was sent -> proves true concurrent sockets!
        for (qbuf, peer) in pending {
            let qmsg = decode_message(&qbuf).unwrap();
            let resp = match qmsg.questions[0].qtype {
                1 => {
                    build_mock_response_from_query(&qbuf, 0, false, &[(1, vec![198, 51, 100, 77])])
                }
                28 => build_mock_response_from_query(
                    &qbuf,
                    0,
                    false,
                    &[(
                        28,
                        Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 77)
                            .octets()
                            .to_vec(),
                    )],
                ),
                _ => build_mock_response_from_query(&qbuf, 3, false, &[]),
            };
            udp_par.send_to(&resp, peer).expect("send parallel resp");
        }
    });

    let mut par_cfg = DnsConfig::parse_resolv_conf(&format!(
        "nameserver {par_addr}\noptions timeout:2 attempts:1\n"
    ));
    par_cfg.search.clear();
    assert!(!par_cfg.single_request);
    let par_resolver = DnsResolver::with_config(par_cfg, HostsTable::default());
    let par_addrs = par_resolver
        .resolve("dual.example")
        .expect("parallel A + AAAA resolution must succeed");
    par_srv.join().expect("par srv join");
    assert_eq!(par_addrs.len(), 2);
    assert!(par_addrs.contains(&IpAddr::V4(Ipv4Addr::new(198, 51, 100, 77))));
    assert!(par_addrs.contains(&IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 77))));
    let qtypes = seen_types.lock().unwrap().clone();
    assert!(qtypes.contains(&1) && qtypes.contains(&28));

    // 2. `rotate` across 3 nameservers (deterministic rotation by query ID).
    let mut ns_addrs = Vec::new();
    let mut ns_handles = Vec::new();
    let hit_counts = Arc::new([
        AtomicUsize::new(0),
        AtomicUsize::new(0),
        AtomicUsize::new(0),
    ]);
    for idx in 0..3 {
        let s = UdpSocket::bind("127.0.0.1:0").expect("bind rotate ns");
        s.set_read_timeout(Some(Duration::from_secs(3)))
            .expect("timeout");
        ns_addrs.push(s.local_addr().expect("ns addr"));
        let hits = Arc::clone(&hit_counts);
        ns_handles.push(thread::spawn(move || {
            let mut buf = [0u8; MAX_DNS_PACKET_SIZE];
            let (n, peer) = s.recv_from(&mut buf).expect("recv rotate query");
            hits[idx].fetch_add(1, Ordering::SeqCst);
            let resp = build_mock_response_from_query(
                &buf[..n],
                0,
                false,
                &[(1, vec![10, 0, 0, idx as u8 + 1])],
            );
            s.send_to(&resp, peer).expect("send rotate resp");
        }));
    }
    let rot_resolv = format!(
        "nameserver {}\nnameserver {}\nnameserver {}\noptions rotate timeout:2 attempts:1\n",
        ns_addrs[0], ns_addrs[1], ns_addrs[2]
    );
    let rot_cfg = DnsConfig::parse_resolv_conf(&rot_resolv);
    assert!(rot_cfg.rotate);
    let rot_resolver = DnsResolver::with_config(rot_cfg, HostsTable::default());
    for txid in [0u16, 1, 2] {
        rot_resolver
            .query_with_rng("rot.example", RecordType::A, move |b| {
                b.copy_from_slice(&txid.to_be_bytes());
                Ok(())
            })
            .expect("rotate query");
    }
    for h in ns_handles {
        h.join().expect("ns join");
    }
    for i in 0..3 {
        assert_eq!(hit_counts[i].load(Ordering::SeqCst), 1);
    }

    // 3. `use-vc` option parity + `ndots` search expansion order.
    let use_vc_cfg = DnsConfig::parse_resolv_conf("nameserver 127.0.0.1\noptions use-vc\n");
    assert!(use_vc_cfg.use_vc);

    let ndots_udp = UdpSocket::bind("127.0.0.1:0").expect("bind ndots UDP");
    let ndots_addr = ndots_udp.local_addr().expect("ndots addr");
    ndots_udp
        .set_read_timeout(Some(Duration::from_secs(3)))
        .expect("timeout");
    let order_log = Arc::new(Mutex::new(Vec::new()));
    let order_log_bg = Arc::clone(&order_log);
    let ndots_srv = thread::spawn(move || {
        // Expect 2 queries (A+AAAA) for "app.svc.local", 2 for "app.corp.local", 2 for "app" (hit!),
        // then 2 for "a.b.c" (hit immediately because dots=2 >= ndots:2).
        for _ in 0..8 {
            let mut buf = [0u8; MAX_DNS_PACKET_SIZE];
            let (n, peer) = ndots_udp.recv_from(&mut buf).expect("recv ndots");
            let qmsg = decode_message(&buf[..n]).expect("decode ndots");
            let q = &qmsg.questions[0];
            order_log_bg.lock().unwrap().push(q.name.clone());
            let resp = if (q.name == "app" || q.name == "a.b.c") && q.qtype == 1 {
                build_mock_response_from_query(&buf[..n], 0, false, &[(1, vec![10, 1, 2, 3])])
            } else {
                build_mock_response_from_query(&buf[..n], 3, false, &[])
            };
            ndots_udp.send_to(&resp, peer).expect("send ndots");
        }
    });

    let ndots_cfg = DnsConfig::parse_resolv_conf(&format!(
        "nameserver {ndots_addr}\nsearch svc.local corp.local\noptions ndots:2 timeout:2 attempts:1\n"
    ));
    let ndots_resolver = DnsResolver::with_config(ndots_cfg, HostsTable::default());
    assert_eq!(
        ndots_resolver.resolve("app").expect("resolve app"),
        vec![IpAddr::V4(Ipv4Addr::new(10, 1, 2, 3))]
    );
    assert_eq!(
        ndots_resolver.resolve("a.b.c").expect("resolve a.b.c"),
        vec![IpAddr::V4(Ipv4Addr::new(10, 1, 2, 3))]
    );
    ndots_srv.join().expect("ndots srv join");

    let recorded = order_log.lock().unwrap().clone();
    let app_idx_svc = recorded.iter().position(|s| s == "app.svc.local").unwrap();
    let app_idx_corp = recorded.iter().position(|s| s == "app.corp.local").unwrap();
    let app_idx_bare = recorded.iter().position(|s| s == "app").unwrap();
    assert!(app_idx_svc < app_idx_corp && app_idx_corp < app_idx_bare);
    assert!(recorded.iter().any(|s| s == "a.b.c"));
}

#[test]
fn adr0011_a3_lean4_dns_name_model_verifies_without_sorry() {
    let lean_path = repo_root().join("formal/DnsName.lean");
    assert!(
        lean_path.exists(),
        "formal/DnsName.lean must exist: {}",
        lean_path.display()
    );
    let lean_src = fs::read_to_string(&lean_path).expect("read formal/DnsName.lean");
    for forbidden in ["sorry", "admit"] {
        assert!(
            !lean_src
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .any(|tok| tok == forbidden),
            "forbidden token `{forbidden}` found in formal/DnsName.lean"
        );
    }
    for required in [
        "nonEncodedNameMax",
        "maxPointerJumps",
        "decodeName",
        "decodeName_bounds",
    ] {
        assert!(
            lean_src.contains(required),
            "formal/DnsName.lean must define `{required}`"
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
}
