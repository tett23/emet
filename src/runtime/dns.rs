//! Pure-Rust DNS resolver independent of `libc` `getaddrinfo` (ADR 0007).
//!
//! Directly parses `/etc/hosts` and `/etc/resolv.conf`, sends RFC 1035 queries
//! with EDNS0 `1232`-byte UDP payload advertisements, falls back to TCP when the
//! `Truncated` (`TC`) flag is set, and runs parallel `A`/`AAAA` lookups.

use std::collections::BTreeMap;
use std::fmt;
#[cfg(not(target_os = "linux"))]
use std::fs;
#[cfg(not(target_os = "linux"))]
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
#[cfg(not(target_os = "linux"))]
use std::net::{TcpStream, UdpSocket};
#[cfg(target_os = "linux")]
use std::path::Path;
use std::time::Duration;

/// Maximum EDNS0 UDP payload size (aligned with Go `maxDNSPacketSize = 1232`).
pub const MAX_DNS_PACKET_SIZE: usize = 1232;
/// Default `ndots` option in `/etc/resolv.conf`.
pub const DEFAULT_NDOTS: u8 = 1;
/// Default query timeout in seconds.
pub const DEFAULT_TIMEOUT_SECS: u64 = 5;
/// Default query attempts per nameserver.
pub const DEFAULT_ATTEMPTS: u8 = 2;

/// Errors returned by DNS parsing, wire decoding, or network queries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DnsError {
    InvalidName(String),
    MalformedPacket(&'static str),
    Io(String),
    ServerError(u8),
    NoNameservers,
}

impl fmt::Display for DnsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidName(n) => write!(f, "invalid DNS name: {n}"),
            Self::MalformedPacket(msg) => write!(f, "malformed DNS packet: {msg}"),
            Self::Io(msg) => write!(f, "DNS I/O error: {msg}"),
            Self::ServerError(rcode) => write!(f, "DNS server error rcode={rcode}"),
            Self::NoNameservers => f.write_str("no DNS nameservers configured"),
        }
    }
}

impl std::error::Error for DnsError {}

/// Parsed `/etc/hosts` lookup table.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostsTable {
    entries: BTreeMap<String, Vec<IpAddr>>,
}

impl HostsTable {
    /// Reads `/etc/hosts` from disk, returning an empty table if unavailable.
    #[must_use]
    pub fn load_system() -> Self {
        #[cfg(target_os = "linux")]
        {
            crate::runtime::os::linux::read_to_string(Path::new("/etc/hosts"))
                .map(|raw| Self::parse(&raw))
                .unwrap_or_default()
        }
        #[cfg(not(target_os = "linux"))]
        {
            fs::read_to_string("/etc/hosts")
                .map(|raw| Self::parse(&raw))
                .unwrap_or_default()
        }
    }

    /// Parses `/etc/hosts` content (`#` comments, IP + hostnames).
    #[must_use]
    pub fn parse(content: &str) -> Self {
        let mut entries: BTreeMap<String, Vec<IpAddr>> = BTreeMap::new();
        for raw_line in content.lines() {
            let line = raw_line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let mut parts = line.split_whitespace();
            let Some(ip_str) = parts.next() else {
                continue;
            };
            let ip_clean = ip_str.split('%').next().unwrap_or(ip_str);
            let Ok(ip) = ip_clean.parse::<IpAddr>() else {
                continue;
            };
            for host in parts {
                let key = host.trim_end_matches('.').to_ascii_lowercase();
                if !key.is_empty() {
                    let list = entries.entry(key).or_default();
                    if !list.contains(&ip) {
                        list.push(ip);
                    }
                }
            }
        }
        Self { entries }
    }

    /// Looks up `host` (case-insensitive) in the hosts table.
    #[must_use]
    pub fn lookup(&self, host: &str) -> Vec<IpAddr> {
        let key = host.trim_end_matches('.').to_ascii_lowercase();
        self.entries.get(&key).cloned().unwrap_or_default()
    }
}

/// Configuration parsed from `/etc/resolv.conf`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsConfig {
    pub nameservers: Vec<SocketAddr>,
    pub search: Vec<String>,
    pub ndots: u8,
    pub timeout: Duration,
    pub attempts: u8,
    pub rotate: bool,
    pub single_request: bool,
    pub use_vc: bool,
    pub trust_ad: bool,
}

impl Default for DnsConfig {
    fn default() -> Self {
        Self {
            nameservers: vec![
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 53),
                SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 53),
            ],
            search: Vec::new(),
            ndots: DEFAULT_NDOTS,
            timeout: Duration::from_secs(DEFAULT_TIMEOUT_SECS),
            attempts: DEFAULT_ATTEMPTS,
            rotate: false,
            single_request: false,
            use_vc: false,
            trust_ad: false,
        }
    }
}

impl DnsConfig {
    /// Reads `/etc/resolv.conf`, falling back to Go-compatible defaults on error.
    #[must_use]
    pub fn load_system() -> Self {
        #[cfg(target_os = "linux")]
        {
            crate::runtime::os::linux::read_to_string(Path::new("/etc/resolv.conf"))
                .map(|raw| Self::parse_resolv_conf(&raw))
                .unwrap_or_default()
        }
        #[cfg(not(target_os = "linux"))]
        {
            fs::read_to_string("/etc/resolv.conf")
                .map(|raw| Self::parse_resolv_conf(&raw))
                .unwrap_or_default()
        }
    }

    /// Parses `/etc/resolv.conf` text into a [`DnsConfig`].
    #[must_use]
    pub fn parse_resolv_conf(content: &str) -> Self {
        let mut cfg = Self {
            nameservers: Vec::new(),
            ..Self::default()
        };

        for raw_line in content.lines() {
            let line = raw_line.split(['#', ';']).next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let mut fields = line.split_whitespace();
            let Some(kw) = fields.next() else {
                continue;
            };
            match kw {
                "nameserver" => {
                    if cfg.nameservers.len() < 3
                        && let Some(addr_str) = fields.next()
                    {
                        if let Ok(sock) = addr_str.parse::<SocketAddr>() {
                            cfg.nameservers.push(sock);
                        } else if let Ok(ip) = addr_str.parse::<IpAddr>() {
                            cfg.nameservers.push(SocketAddr::new(ip, 53));
                        }
                    }
                }
                "domain" => {
                    if let Some(dom) = fields.next() {
                        cfg.search = vec![dom.to_owned()];
                    }
                }
                "search" => {
                    cfg.search = fields.map(str::to_owned).collect();
                }
                "options" => {
                    for opt in fields {
                        if let Some(val) = opt.strip_prefix("ndots:") {
                            if let Ok(n) = val.parse::<u8>() {
                                cfg.ndots = n.min(15);
                            }
                        } else if let Some(val) = opt.strip_prefix("timeout:") {
                            if let Ok(secs) = val.parse::<u64>() {
                                cfg.timeout = Duration::from_secs(secs.clamp(1, 30));
                            }
                        } else if let Some(val) = opt.strip_prefix("attempts:") {
                            if let Ok(a) = val.parse::<u8>() {
                                cfg.attempts = a.clamp(1, 5);
                            }
                        } else {
                            match opt {
                                "rotate" => cfg.rotate = true,
                                "single-request" | "single-request-reopen" => {
                                    cfg.single_request = true;
                                }
                                "use-vc" | "tcp" => cfg.use_vc = true,
                                "trust-ad" => cfg.trust_ad = true,
                                _ => {}
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        if cfg.nameservers.is_empty() {
            cfg.nameservers = Self::default().nameservers;
        }
        cfg
    }
}

/// DNS resource record type codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub enum RecordType {
    A = 1,
    Cname = 5,
    Txt = 16,
    Aaaa = 28,
}

impl RecordType {
    fn from_u16(v: u16) -> Option<Self> {
        match v {
            1 => Some(Self::A),
            5 => Some(Self::Cname),
            16 => Some(Self::Txt),
            28 => Some(Self::Aaaa),
            _ => None,
        }
    }
}

/// Decoded DNS message header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsHeader {
    pub id: u16,
    pub qr: bool,
    pub opcode: u8,
    pub aa: bool,
    pub tc: bool,
    pub rd: bool,
    pub ra: bool,
    pub rcode: u8,
    pub qdcount: u16,
    pub ancount: u16,
    pub nscount: u16,
    pub arcount: u16,
}

/// Decoded DNS question section entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsQuestion {
    pub name: String,
    pub qtype: u16,
    pub qclass: u16,
}

/// Decoded DNS answer RDATA.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DnsRdata {
    A(Ipv4Addr),
    Aaaa(Ipv6Addr),
    Cname(String),
    Txt(Vec<String>),
    Other(Vec<u8>),
}

/// Decoded DNS resource record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsRecord {
    pub name: String,
    pub rtype: u16,
    pub rclass: u16,
    pub ttl: u32,
    pub rdata: DnsRdata,
}

/// Decoded DNS packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsMessage {
    pub header: DnsHeader,
    pub questions: Vec<DnsQuestion>,
    pub answers: Vec<DnsRecord>,
    pub edns_udp_size: Option<u16>,
}

impl DnsMessage {
    /// Extracts all IPv4 `A` addresses from answer records.
    #[must_use]
    pub fn ipv4_addrs(&self) -> Vec<Ipv4Addr> {
        self.answers
            .iter()
            .filter_map(|r| match r.rdata {
                DnsRdata::A(ip) => Some(ip),
                _ => None,
            })
            .collect()
    }

    /// Extracts all IPv6 `AAAA` addresses from answer records.
    #[must_use]
    pub fn ipv6_addrs(&self) -> Vec<Ipv6Addr> {
        self.answers
            .iter()
            .filter_map(|r| match r.rdata {
                DnsRdata::Aaaa(ip) => Some(ip),
                _ => None,
            })
            .collect()
    }
}

/// Encodes an RFC 1035 DNS query packet with an EDNS0 OPT record (`edns_udp_size`).
pub fn encode_query(
    id: u16,
    name: &str,
    qtype: RecordType,
    edns_udp_size: u16,
) -> Result<Vec<u8>, DnsError> {
    let trimmed = name.trim_end_matches('.');
    if trimmed.is_empty() || trimmed.len() > 253 {
        return Err(DnsError::InvalidName(name.to_owned()));
    }

    let mut out = Vec::with_capacity(64);
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(&0x0100u16.to_be_bytes()); // RD=1
    out.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT=1
    out.extend_from_slice(&0u16.to_be_bytes()); // ANCOUNT=0
    out.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT=0
    out.extend_from_slice(&1u16.to_be_bytes()); // ARCOUNT=1 (OPT)

    for label in trimmed.split('.') {
        if label.is_empty() || label.len() > 63 || !label.is_ascii() {
            return Err(DnsError::InvalidName(name.to_owned()));
        }
        out.push(label.len() as u8);
        out.extend_from_slice(label.as_bytes());
    }
    out.push(0); // root label
    out.extend_from_slice(&(qtype as u16).to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes()); // IN

    // EDNS0 OPT RR (RFC 6891): NAME=0, TYPE=41, CLASS=edns_udp_size, TTL=0, RDLEN=0.
    out.push(0);
    out.extend_from_slice(&41u16.to_be_bytes());
    out.extend_from_slice(&edns_udp_size.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());

    Ok(out)
}

/// Decodes an RFC 1035 DNS packet (including name compression and EDNS0 OPT records).
pub fn decode_message(bytes: &[u8]) -> Result<DnsMessage, DnsError> {
    if bytes.len() < 12 {
        return Err(DnsError::MalformedPacket("truncated header"));
    }
    let id = u16::from_be_bytes([bytes[0], bytes[1]]);
    let flags = u16::from_be_bytes([bytes[2], bytes[3]]);
    let qdcount = u16::from_be_bytes([bytes[4], bytes[5]]);
    let ancount = u16::from_be_bytes([bytes[6], bytes[7]]);
    let nscount = u16::from_be_bytes([bytes[8], bytes[9]]);
    let arcount = u16::from_be_bytes([bytes[10], bytes[11]]);

    let header = DnsHeader {
        id,
        qr: (flags & 0x8000) != 0,
        opcode: ((flags >> 11) & 0x0F) as u8,
        aa: (flags & 0x0400) != 0,
        tc: (flags & 0x0200) != 0,
        rd: (flags & 0x0100) != 0,
        ra: (flags & 0x0080) != 0,
        rcode: (flags & 0x000F) as u8,
        qdcount,
        ancount,
        nscount,
        arcount,
    };

    let mut pos = 12usize;
    let mut questions = Vec::with_capacity(usize::from(qdcount));
    for _ in 0..qdcount {
        let name = read_name(bytes, &mut pos)?;
        let qtype = read_u16_be(bytes, &mut pos)?;
        let qclass = read_u16_be(bytes, &mut pos)?;
        questions.push(DnsQuestion {
            name,
            qtype,
            qclass,
        });
    }

    let mut answers = Vec::with_capacity(usize::from(ancount));
    for _ in 0..ancount {
        answers.push(read_rr(bytes, &mut pos)?);
    }

    for _ in 0..nscount {
        let _ = read_rr(bytes, &mut pos)?;
    }

    let mut edns_udp_size = None;
    for _ in 0..arcount {
        let rr = read_rr(bytes, &mut pos)?;
        if rr.rtype == 41 {
            edns_udp_size = Some(rr.rclass);
        }
    }

    Ok(DnsMessage {
        header,
        questions,
        answers,
        edns_udp_size,
    })
}

fn read_u16_be(bytes: &[u8], pos: &mut usize) -> Result<u16, DnsError> {
    if *pos + 2 > bytes.len() {
        return Err(DnsError::MalformedPacket("unexpected EOF reading u16"));
    }
    let val = u16::from_be_bytes([bytes[*pos], bytes[*pos + 1]]);
    *pos += 2;
    Ok(val)
}

fn read_u32_be(bytes: &[u8], pos: &mut usize) -> Result<u32, DnsError> {
    if *pos + 4 > bytes.len() {
        return Err(DnsError::MalformedPacket("unexpected EOF reading u32"));
    }
    let val = u32::from_be_bytes([
        bytes[*pos],
        bytes[*pos + 1],
        bytes[*pos + 2],
        bytes[*pos + 3],
    ]);
    *pos += 4;
    Ok(val)
}

fn read_name(bytes: &[u8], pos: &mut usize) -> Result<String, DnsError> {
    let mut labels = Vec::new();
    let mut cur = *pos;
    let mut jumped = false;
    let mut jumps = 0usize;

    loop {
        if cur >= bytes.len() {
            return Err(DnsError::MalformedPacket("name out of bounds"));
        }
        let len = bytes[cur];
        if len == 0 {
            if !jumped {
                *pos = cur + 1;
            }
            break;
        }
        if (len & 0xC0) == 0xC0 {
            if cur + 1 >= bytes.len() {
                return Err(DnsError::MalformedPacket("truncated compression pointer"));
            }
            let offset = (usize::from(len & 0x3F) << 8) | usize::from(bytes[cur + 1]);
            if offset >= bytes.len() {
                return Err(DnsError::MalformedPacket("invalid compression pointer"));
            }
            if !jumped {
                *pos = cur + 2;
                jumped = true;
            }
            jumps += 1;
            if jumps > 64 {
                return Err(DnsError::MalformedPacket("compression pointer loop"));
            }
            cur = offset;
            continue;
        }
        if (len & 0xC0) != 0 {
            return Err(DnsError::MalformedPacket("invalid label tag"));
        }
        let llen = usize::from(len);
        cur += 1;
        if cur + llen > bytes.len() {
            return Err(DnsError::MalformedPacket("truncated label"));
        }
        let label = std::str::from_utf8(&bytes[cur..cur + llen])
            .map_err(|_| DnsError::MalformedPacket("non-UTF-8 DNS label"))?;
        labels.push(label.to_owned());
        cur += llen;
    }

    Ok(labels.join("."))
}

fn read_rr(bytes: &[u8], pos: &mut usize) -> Result<DnsRecord, DnsError> {
    let name = read_name(bytes, pos)?;
    let rtype = read_u16_be(bytes, pos)?;
    let rclass = read_u16_be(bytes, pos)?;
    let ttl = read_u32_be(bytes, pos)?;
    let rdlen = usize::from(read_u16_be(bytes, pos)?);
    if *pos + rdlen > bytes.len() {
        return Err(DnsError::MalformedPacket("truncated RDATA"));
    }
    let rdata_start = *pos;
    let rdata_end = *pos + rdlen;
    *pos = rdata_end;

    let rdata = match RecordType::from_u16(rtype) {
        Some(RecordType::A) if rdlen == 4 => DnsRdata::A(Ipv4Addr::new(
            bytes[rdata_start],
            bytes[rdata_start + 1],
            bytes[rdata_start + 2],
            bytes[rdata_start + 3],
        )),
        Some(RecordType::Aaaa) if rdlen == 16 => {
            let octets: [u8; 16] = bytes[rdata_start..rdata_end]
                .try_into()
                .map_err(|_| DnsError::MalformedPacket("invalid AAAA"))?;
            DnsRdata::Aaaa(Ipv6Addr::from(octets))
        }
        Some(RecordType::Cname) => {
            let mut cpos = rdata_start;
            let cname = read_name(bytes, &mut cpos)?;
            DnsRdata::Cname(cname)
        }
        Some(RecordType::Txt) => {
            let mut txts = Vec::new();
            let mut p = rdata_start;
            while p < rdata_end {
                let l = usize::from(bytes[p]);
                p += 1;
                if p + l > rdata_end {
                    return Err(DnsError::MalformedPacket("truncated TXT string"));
                }
                txts.push(String::from_utf8_lossy(&bytes[p..p + l]).into_owned());
                p += l;
            }
            DnsRdata::Txt(txts)
        }
        _ => DnsRdata::Other(bytes[rdata_start..rdata_end].to_vec()),
    };

    Ok(DnsRecord {
        name,
        rtype,
        rclass,
        ttl,
        rdata,
    })
}

/// Pure-Rust DNS resolver using `/etc/hosts`, `/etc/resolv.conf`, UDP+EDNS0 `1232`,
/// and automatic TCP fallback when `TC=1`.
#[derive(Debug, Clone)]
pub struct DnsResolver {
    config: DnsConfig,
    hosts: HostsTable,
}

impl DnsResolver {
    /// Constructs a resolver from system `/etc/resolv.conf` and `/etc/hosts`.
    #[must_use]
    pub fn system() -> Self {
        Self {
            config: DnsConfig::load_system(),
            hosts: HostsTable::load_system(),
        }
    }

    /// Constructs a resolver with explicit configuration and hosts table.
    #[must_use]
    pub const fn with_config(config: DnsConfig, hosts: HostsTable) -> Self {
        Self { config, hosts }
    }

    /// Resolves `host` to IP addresses via `/etc/hosts` first, then `A` and `AAAA` DNS queries.
    pub fn resolve(&self, host: &str) -> Result<Vec<IpAddr>, DnsError> {
        if let Ok(ip) = host.parse::<IpAddr>() {
            return Ok(vec![ip]);
        }
        let host_ips = self.hosts.lookup(host);
        if !host_ips.is_empty() {
            return Ok(host_ips);
        }

        let candidates = self.expand_search_names(host);
        let mut last_err = None;
        for name in candidates {
            let (res_a, res_aaaa) = if self.config.single_request {
                (
                    self.query(&name, RecordType::A),
                    self.query(&name, RecordType::Aaaa),
                )
            } else {
                std::thread::scope(|s| {
                    let h_a = s.spawn(|| self.query(&name, RecordType::A));
                    let h_aaaa = s.spawn(|| self.query(&name, RecordType::Aaaa));
                    (
                        h_a.join().unwrap_or_else(|_| {
                            Err(DnsError::Io("A query thread panicked".into()))
                        }),
                        h_aaaa.join().unwrap_or_else(|_| {
                            Err(DnsError::Io("AAAA query thread panicked".into()))
                        }),
                    )
                })
            };

            let mut addrs = Vec::new();
            if let Ok(m) = res_a {
                addrs.extend(m.ipv4_addrs().into_iter().map(IpAddr::V4));
            } else if let Err(e) = res_a {
                last_err = Some(e);
            }
            if let Ok(m) = res_aaaa {
                addrs.extend(m.ipv6_addrs().into_iter().map(IpAddr::V6));
            } else if let Err(e) = res_aaaa {
                last_err = Some(e);
            }
            if !addrs.is_empty() {
                return Ok(addrs);
            }
        }
        Err(last_err.unwrap_or(DnsError::NoNameservers))
    }

    /// Executes a single DNS query for `(name, qtype)` across configured nameservers,
    /// falling back from UDP (EDNS0 `1232`) to TCP whenever `TC=1` is received.
    pub fn query(&self, name: &str, qtype: RecordType) -> Result<DnsMessage, DnsError> {
        if self.config.nameservers.is_empty() {
            return Err(DnsError::NoNameservers);
        }
        let mut rnd = [0u8; 2];
        let _ = crate::runtime::os::random_bytes(&mut rnd);
        let query_id = u16::from_be_bytes(rnd);
        let packet = encode_query(query_id, name, qtype, MAX_DNS_PACKET_SIZE as u16)?;

        let mut last_err = DnsError::NoNameservers;
        let ns_count = self.config.nameservers.len();
        let start_idx = if self.config.rotate {
            usize::from(query_id) % ns_count
        } else {
            0
        };

        for _attempt in 0..self.config.attempts.max(1) {
            for offset in 0..ns_count {
                let ns = self.config.nameservers[(start_idx + offset) % ns_count];
                let res = if self.config.use_vc {
                    self.exchange_tcp(ns, query_id, &packet)
                } else {
                    match self.exchange_udp(ns, query_id, &packet) {
                        Ok(msg) if msg.header.tc => self.exchange_tcp(ns, query_id, &packet),
                        other => other,
                    }
                };
                match res {
                    Ok(msg) => {
                        if msg.header.rcode != 0 {
                            last_err = DnsError::ServerError(msg.header.rcode);
                            continue;
                        }
                        return Ok(msg);
                    }
                    Err(e) => last_err = e,
                }
            }
        }
        Err(last_err)
    }

    fn exchange_udp(
        &self,
        ns: SocketAddr,
        expected_id: u16,
        packet: &[u8],
    ) -> Result<DnsMessage, DnsError> {
        let mut buf = [0u8; MAX_DNS_PACKET_SIZE];
        #[cfg(target_os = "linux")]
        let n = crate::runtime::os::linux::udp_exchange(ns, self.config.timeout, packet, &mut buf)
            .map_err(|e| DnsError::Io(e.to_string()))?;

        #[cfg(not(target_os = "linux"))]
        let n = {
            let bind_addr = if ns.is_ipv6() { "[::]:0" } else { "0.0.0.0:0" };
            let sock = UdpSocket::bind(bind_addr).map_err(|e| DnsError::Io(e.to_string()))?;
            sock.set_read_timeout(Some(self.config.timeout))
                .map_err(|e| DnsError::Io(e.to_string()))?;
            sock.set_write_timeout(Some(self.config.timeout))
                .map_err(|e| DnsError::Io(e.to_string()))?;
            sock.connect(ns).map_err(|e| DnsError::Io(e.to_string()))?;
            sock.send(packet).map_err(|e| DnsError::Io(e.to_string()))?;
            sock.recv(&mut buf)
                .map_err(|e| DnsError::Io(e.to_string()))?
        };
        let msg = decode_message(&buf[..n])?;
        if msg.header.id != expected_id {
            return Err(DnsError::MalformedPacket("DNS transaction ID mismatch"));
        }
        Ok(msg)
    }

    fn exchange_tcp(
        &self,
        ns: SocketAddr,
        expected_id: u16,
        packet: &[u8],
    ) -> Result<DnsMessage, DnsError> {
        #[cfg(target_os = "linux")]
        let resp_buf = crate::runtime::os::linux::tcp_dns_exchange(ns, self.config.timeout, packet)
            .map_err(|e| DnsError::Io(e.to_string()))?;

        #[cfg(not(target_os = "linux"))]
        let resp_buf = {
            let mut stream = TcpStream::connect_timeout(&ns, self.config.timeout)
                .map_err(|e| DnsError::Io(e.to_string()))?;
            stream
                .set_read_timeout(Some(self.config.timeout))
                .map_err(|e| DnsError::Io(e.to_string()))?;
            stream
                .set_write_timeout(Some(self.config.timeout))
                .map_err(|e| DnsError::Io(e.to_string()))?;

            let len_prefix = (packet.len() as u16).to_be_bytes();
            stream
                .write_all(&len_prefix)
                .and_then(|()| stream.write_all(packet))
                .and_then(|()| stream.flush())
                .map_err(|e| DnsError::Io(e.to_string()))?;

            let mut resp_len_buf = [0u8; 2];
            stream
                .read_exact(&mut resp_len_buf)
                .map_err(|e| DnsError::Io(e.to_string()))?;
            let resp_len = usize::from(u16::from_be_bytes(resp_len_buf));
            let mut resp_buf = vec![0u8; resp_len];
            stream
                .read_exact(&mut resp_buf)
                .map_err(|e| DnsError::Io(e.to_string()))?;
            resp_buf
        };
        let msg = decode_message(&resp_buf)?;
        if msg.header.id != expected_id {
            return Err(DnsError::MalformedPacket("DNS transaction ID mismatch"));
        }
        Ok(msg)
    }

    fn expand_search_names(&self, host: &str) -> Vec<String> {
        let trimmed = host.trim_end_matches('.');
        if host.ends_with('.') || self.config.search.is_empty() {
            return vec![trimmed.to_owned()];
        }
        let dots = trimmed.bytes().filter(|&b| b == b'.').count();
        let mut out = Vec::new();
        if dots >= usize::from(self.config.ndots) {
            out.push(trimmed.to_owned());
        }
        for dom in &self.config.search {
            let d = dom.trim_end_matches('.');
            if !d.is_empty() {
                out.push(format!("{trimmed}.{d}"));
            }
        }
        if dots < usize::from(self.config.ndots) {
            out.push(trimmed.to_owned());
        }
        out
    }
}
