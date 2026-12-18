//! Binary `test-timings.bin` persistence, EMA estimation, and formatters
//! for `emet test` and `emet test timings` (ADR 0008, Option T2).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticCode, Span};

/// Default relative path for the binary test-timings cache.
pub const TIMINGS_DEFAULT_PATH: &str = "target/emet/test-timings.bin";

/// Conservative default duration estimate (10 ms in microseconds) for unknown tests
/// when no module siblings exist in the history.
pub const DEFAULT_UNKNOWN_DURATION_US: u64 = 10_000;

/// Exponential moving average smoothing factor numerator (`alpha = 0.3`).
pub const EMA_ALPHA_NUM: u64 = 3;
/// Exponential moving average smoothing factor denominator (`alpha = 0.3`).
pub const EMA_ALPHA_DEN: u64 = 10;
/// Maximum multiplier over previous EMA before clamping an outlier spike.
pub const SPIKE_CLAMP_FACTOR: u64 = 4;

const MAGIC: &[u8; 8] = b"EMETTIM1";
const SCHEMA_VERSION: u32 = 1;
const CODE_TIMINGS_CORRUPT: DiagnosticCode = DiagnosticCode::from_static("E08005");

/// Outcome recorded for the most recent test execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestOutcome {
    Pass = 0,
    Fail = 1,
    Timeout = 2,
}

impl TestOutcome {
    /// Returns the canonical lowercase name used in human tables and JSON.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::Timeout => "timeout",
        }
    }

    const fn from_byte(b: u8) -> Option<Self> {
        match b {
            0 => Some(Self::Pass),
            1 => Some(Self::Fail),
            2 => Some(Self::Timeout),
            _ => None,
        }
    }
}

/// Persistent timing statistics for a single `test_id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimingRecord {
    pub test_id: String,
    pub last_duration_us: u64,
    pub ema_duration_us: u64,
    pub sample_count: u32,
    pub last_outcome: TestOutcome,
    pub updated_at_epoch_s: u64,
}

/// In-memory view of `target/emet/test-timings.bin` keyed deterministically by `test_id`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TimingsStore {
    records: BTreeMap<String, TimingRecord>,
}

impl TimingsStore {
    /// Creates an empty timing store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Loads `test-timings.bin` from `path`.
    ///
    /// Missing or empty files succeed with an empty [`TimingsStore`] (ADR 0008 I3).
    pub fn load(path: &Path) -> Result<Self, Box<Diagnostic>> {
        let bytes = match fs::read(path) {
            Ok(b) => b,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Self::new()),
            Err(err) => {
                return Err(timings_err(
                    path,
                    format!("failed to read timings file `{}`: {err}", path.display()),
                ));
            }
        };
        if bytes.is_empty() {
            return Ok(Self::new());
        }
        Self::decode_binary(&bytes).map_err(|msg| timings_err(path, msg))
    }

    /// Encodes and persists the timing store to `path`, creating parent directories as needed.
    pub fn save(&self, path: &Path) -> Result<(), Box<Diagnostic>> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|err| {
                timings_err(
                    path,
                    format!(
                        "failed to create timings directory `{}`: {err}",
                        parent.display()
                    ),
                )
            })?;
        }
        let encoded = self.encode_binary();
        let tmp_name = format!(
            ".{}.tmp.{}.{:?}",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("test-timings.bin"),
            std::process::id(),
            std::thread::current().id()
        );
        let tmp_path = path.with_file_name(tmp_name);
        fs::write(&tmp_path, &encoded).map_err(|err| {
            timings_err(
                path,
                format!("failed to write timings cache `{}`: {err}", path.display()),
            )
        })?;
        fs::rename(&tmp_path, path).map_err(|err| {
            let _ = fs::remove_file(&tmp_path);
            timings_err(
                path,
                format!(
                    "failed to finalize timings cache `{}`: {err}",
                    path.display()
                ),
            )
        })?;
        Ok(())
    }

    /// Encodes this store into the compact binary format (`EMETTIM1`).
    #[must_use]
    pub fn encode_binary(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(32 + self.records.len() * 48);
        buf.extend_from_slice(MAGIC);
        buf.extend_from_slice(&SCHEMA_VERSION.to_le_bytes());
        buf.extend_from_slice(&(EMA_ALPHA_NUM as u32).to_le_bytes());
        buf.extend_from_slice(&(EMA_ALPHA_DEN as u32).to_le_bytes());
        let count = u32::try_from(self.records.len()).unwrap_or(u32::MAX);
        buf.extend_from_slice(&count.to_le_bytes());

        for rec in self.records.values().take(count as usize) {
            let id_bytes = rec.test_id.as_bytes();
            let id_len = u32::try_from(id_bytes.len()).unwrap_or(u32::MAX);
            buf.extend_from_slice(&id_len.to_le_bytes());
            buf.extend_from_slice(&id_bytes[..id_len as usize]);
            buf.extend_from_slice(&rec.last_duration_us.to_le_bytes());
            buf.extend_from_slice(&rec.ema_duration_us.to_le_bytes());
            buf.extend_from_slice(&rec.sample_count.to_le_bytes());
            buf.push(rec.last_outcome as u8);
            buf.extend_from_slice(&rec.updated_at_epoch_s.to_le_bytes());
        }

        let checksum = fnv1a_64(&buf);
        buf.extend_from_slice(&checksum.to_le_bytes());
        buf
    }

    /// Decodes a binary payload previously written by [`Self::encode_binary`].
    pub fn decode_binary(bytes: &[u8]) -> Result<Self, String> {
        // Minimum size: 8 magic + 4 version + 4 alpha_num + 4 alpha_den + 4 count + 8 checksum = 32
        if bytes.len() < 32 {
            return Err("test-timings binary file is truncated".to_owned());
        }
        let payload_len = bytes.len() - 8;
        let expected_sum = read_u64_le(&bytes[payload_len..])?;
        let actual_sum = fnv1a_64(&bytes[..payload_len]);
        if expected_sum != actual_sum {
            return Err("test-timings binary checksum mismatch".to_owned());
        }

        let payload = &bytes[..payload_len];
        if &payload[..8] != MAGIC {
            return Err("invalid test-timings binary magic header".to_owned());
        }
        let version = read_u32_le(&payload[8..12])?;
        if version != SCHEMA_VERSION {
            return Err(format!("unsupported test-timings schema version {version}"));
        }
        let _alpha_num = read_u32_le(&payload[12..16])?;
        let _alpha_den = read_u32_le(&payload[16..20])?;
        let count = read_u32_le(&payload[20..24])? as usize;

        let mut pos = 24usize;
        let mut records = BTreeMap::new();
        for _ in 0..count {
            let id_len = read_u32_le(slice_at(payload, pos, 4)?)? as usize;
            pos += 4;
            let id_raw = slice_at(payload, pos, id_len)?;
            let test_id = std::str::from_utf8(id_raw)
                .map_err(|_| "invalid UTF-8 test_id in timings binary".to_owned())?
                .to_owned();
            pos += id_len;

            let last_duration_us = read_u64_le(slice_at(payload, pos, 8)?)?;
            pos += 8;
            let ema_duration_us = read_u64_le(slice_at(payload, pos, 8)?)?;
            pos += 8;
            let sample_count = read_u32_le(slice_at(payload, pos, 4)?)?;
            pos += 4;
            let outcome_byte = *slice_at(payload, pos, 1)?
                .first()
                .ok_or_else(|| "missing outcome byte".to_owned())?;
            let last_outcome = TestOutcome::from_byte(outcome_byte)
                .ok_or_else(|| format!("invalid test outcome tag {outcome_byte}"))?;
            pos += 1;
            let updated_at_epoch_s = read_u64_le(slice_at(payload, pos, 8)?)?;
            pos += 8;

            records.insert(
                test_id.clone(),
                TimingRecord {
                    test_id,
                    last_duration_us,
                    ema_duration_us,
                    sample_count,
                    last_outcome,
                    updated_at_epoch_s,
                },
            );
        }

        if pos != payload.len() {
            return Err("trailing bytes in test-timings binary payload".to_owned());
        }

        Ok(Self { records })
    }

    /// Updates or inserts a timing record according to ADR 0008 EMA & outlier rules.
    ///
    /// - `Pass`: updates `ema_duration_us` (`alpha = 0.3`, clamped to `4x` previous EMA) and increments `sample_count`.
    /// - `Fail` / `Timeout`: preserves `ema_duration_us` and `sample_count` so early failures or timeouts do not skew LPT scheduling.
    pub fn record_outcome(
        &mut self,
        test_id: &str,
        duration_us: u64,
        outcome: TestOutcome,
        now_epoch_s: u64,
    ) {
        let entry = self
            .records
            .entry(test_id.to_owned())
            .or_insert_with(|| TimingRecord {
                test_id: test_id.to_owned(),
                last_duration_us: duration_us,
                ema_duration_us: 0,
                sample_count: 0,
                last_outcome: outcome,
                updated_at_epoch_s: now_epoch_s,
            });

        entry.last_duration_us = duration_us;
        entry.last_outcome = outcome;
        entry.updated_at_epoch_s = now_epoch_s;

        if outcome == TestOutcome::Pass {
            if entry.sample_count == 0 {
                entry.ema_duration_us = duration_us;
            } else {
                let cap = entry
                    .ema_duration_us
                    .saturating_mul(SPIKE_CLAMP_FACTOR)
                    .max(1);
                let clamped = duration_us.min(cap);
                let prev_weight = EMA_ALPHA_DEN - EMA_ALPHA_NUM;
                let weighted = u128::from(EMA_ALPHA_NUM) * u128::from(clamped)
                    + u128::from(prev_weight) * u128::from(entry.ema_duration_us);
                entry.ema_duration_us =
                    ((weighted + u128::from(EMA_ALPHA_DEN / 2)) / u128::from(EMA_ALPHA_DEN)) as u64;
            }
            entry.sample_count = entry.sample_count.saturating_add(1);
        }
    }

    /// Returns the estimated duration in microseconds for `test_id`.
    ///
    /// Uses recorded `ema_duration_us` if available, else the median EMA of known
    /// tests sharing the same top-level module prefix, else [`DEFAULT_UNKNOWN_DURATION_US`].
    #[must_use]
    pub fn estimate_duration_us(&self, test_id: &str) -> u64 {
        if let Some(rec) = self.records.get(test_id)
            && rec.sample_count > 0
        {
            return rec.ema_duration_us;
        }
        let prefix = module_prefix(test_id);
        let mut sibling_emas: Vec<u64> = self
            .records
            .values()
            .filter(|r| r.sample_count > 0 && module_prefix(&r.test_id) == prefix)
            .map(|r| r.ema_duration_us)
            .collect();
        if sibling_emas.is_empty() {
            return DEFAULT_UNKNOWN_DURATION_US;
        }
        sibling_emas.sort_unstable();
        let mid = sibling_emas.len() / 2;
        if sibling_emas.len().is_multiple_of(2) {
            (sibling_emas[mid - 1] + sibling_emas[mid]) / 2
        } else {
            sibling_emas[mid]
        }
    }

    /// Returns all records in deterministic `test_id` order.
    #[must_use]
    pub fn records(&self) -> Vec<&TimingRecord> {
        self.records.values().collect()
    }

    /// Looks up a single timing record by `test_id`.
    #[must_use]
    pub fn get(&self, test_id: &str) -> Option<&TimingRecord> {
        self.records.get(test_id)
    }

    /// Renders all timing records as a human-readable aligned table.
    #[must_use]
    pub fn format_human(&self) -> String {
        if self.records.is_empty() {
            return "No test timing records found.\n".to_owned();
        }
        let id_width = self
            .records
            .keys()
            .map(String::len)
            .max()
            .unwrap_or(7)
            .max("TEST_ID".len());

        let mut out = String::new();
        let _ = writeln!(
            out,
            "{:<id_width$}  {:>10}  {:>10}  {:>7}  {:<7}  {:>12}",
            "TEST_ID", "LAST(us)", "EMA(us)", "SAMPLES", "OUTCOME", "UPDATED_AT"
        );
        let _ = writeln!(
            out,
            "{}  {}  {}  {}  {}  {}",
            "-".repeat(id_width),
            "-".repeat(10),
            "-".repeat(10),
            "-".repeat(7),
            "-".repeat(7),
            "-".repeat(12)
        );
        for rec in self.records.values() {
            let _ = writeln!(
                out,
                "{:<id_width$}  {:>10}  {:>10}  {:>7}  {:<7}  {:>12}",
                rec.test_id,
                rec.last_duration_us,
                rec.ema_duration_us,
                rec.sample_count,
                rec.last_outcome.as_str(),
                rec.updated_at_epoch_s
            );
        }
        out
    }

    /// Renders all timing records as a deterministic JSON array.
    #[must_use]
    pub fn format_json(&self) -> String {
        let mut out = String::from("[\n");
        for (idx, rec) in self.records.values().enumerate() {
            if idx > 0 {
                out.push_str(",\n");
            }
            out.push_str("  {\"test_id\":");
            push_json_str(&mut out, &rec.test_id);
            let _ = write!(
                out,
                ",\"last_duration_us\":{},\"ema_duration_us\":{},\"sample_count\":{},\"last_outcome\":",
                rec.last_duration_us, rec.ema_duration_us, rec.sample_count
            );
            push_json_str(&mut out, rec.last_outcome.as_str());
            let _ = write!(out, ",\"updated_at_epoch_s\":{}}}", rec.updated_at_epoch_s);
        }
        if !self.records.is_empty() {
            out.push('\n');
        }
        out.push_str("]\n");
        out
    }
}

/// Returns current UNIX epoch timestamp in seconds.
#[must_use]
pub fn current_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn module_prefix(test_id: &str) -> &str {
    test_id
        .split_once('/')
        .map_or(test_id, |(prefix, _)| prefix)
}

fn timings_err(path: &Path, message: String) -> Box<Diagnostic> {
    Box::new(Diagnostic::error(
        CODE_TIMINGS_CORRUPT,
        Span::new(
            crate::vfs::display_path_slashes(path),
            1,
            1,
            ByteRange::new(0, 0),
        ),
        message,
    ))
}

fn slice_at(bytes: &[u8], start: usize, len: usize) -> Result<&[u8], String> {
    let end = start
        .checked_add(len)
        .ok_or_else(|| "integer overflow in timings binary offset".to_owned())?;
    bytes
        .get(start..end)
        .ok_or_else(|| "unexpected end of test-timings binary file".to_owned())
}

fn read_u32_le(bytes: &[u8]) -> Result<u32, String> {
    let arr: [u8; 4] = bytes
        .try_into()
        .map_err(|_| "truncated u32 in timings binary".to_owned())?;
    Ok(u32::from_le_bytes(arr))
}

fn read_u64_le(bytes: &[u8]) -> Result<u64, String> {
    let arr: [u8; 8] = bytes
        .try_into()
        .map_err(|_| "truncated u64 in timings binary".to_owned())?;
    Ok(u64::from_le_bytes(arr))
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn push_json_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}
