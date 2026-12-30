//! Pure-Rust RFC 8949 Section 4.1 preferred-serialization CBOR decoder
//! for the `tett23/peg-hs` rc8 subset (`tett23/peg-hs ADR 0107`).
//!
//! Accepts only:
//! - Major type 0 (`u64` unsigned integers)
//! - Major type 1 (`-1 - n`, checked to fit `i64`)
//! - Major type 3 (definite-length valid UTF-8 text strings)
//! - Major type 4 (definite-length arrays)
//! - Major type 5 (definite-length maps with UTF-8 text keys, preserving member order)
//! - Simple values `0xf4` (`false`), `0xf5` (`true`), and `0xf6` (`null`)
//!
//! Strictly rejects non-shortest encodings, indefinite lengths, byte strings,
//! tags, floats, other simple values, reserved additional info, non-string
//! map keys, invalid UTF-8, truncated EOF, trailing bytes, and nesting deeper
//! than `max_depth`.

use std::fmt;
use std::io::{self, BufRead};

use crate::json::JsonValue;

/// Default maximum nesting depth for CBOR arrays and maps, matching `DEFAULT_MAX_JSON_DEPTH`.
pub const DEFAULT_MAX_CBOR_DEPTH: usize = 256;

/// Error returned when decoding an RFC 8949 CBOR payload fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CborError {
    pub offset: usize,
    pub message: String,
}

impl fmt::Display for CborError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (byte {})", self.message, self.offset)
    }
}

impl std::error::Error for CborError {}

/// Decodes a single RFC 8949 CBOR data item using [`DEFAULT_MAX_CBOR_DEPTH`].
pub fn parse_cbor(bytes: &[u8]) -> Result<JsonValue, CborError> {
    parse_cbor_with_depth(bytes, DEFAULT_MAX_CBOR_DEPTH)
}

/// Decodes a single RFC 8949 CBOR data item enforcing nesting limit `max_depth`.
pub fn parse_cbor_with_depth(bytes: &[u8], max_depth: usize) -> Result<JsonValue, CborError> {
    CborDecoder {
        reader: bytes,
        input_len: Some(bytes.len()),
        pos: 0,
        max_depth,
    }
    .decode()
}

/// Decodes one CBOR data item from a buffered reader and requires EOF after the item.
#[cfg(test)]
pub(crate) fn parse_cbor_reader(reader: &mut impl BufRead) -> Result<JsonValue, CborError> {
    CborDecoder {
        reader,
        input_len: None,
        pos: 0,
        max_depth: DEFAULT_MAX_CBOR_DEPTH,
    }
    .decode()
}

struct CborDecoder<R> {
    reader: R,
    input_len: Option<usize>,
    pos: usize,
    max_depth: usize,
}

impl<R: BufRead> CborDecoder<R> {
    fn decode(&mut self) -> Result<JsonValue, CborError> {
        let value = self.parse_item(0)?;
        match self.reader.read_exact(&mut [0]) {
            Ok(()) => Err(self.err_here("unexpected trailing bytes after CBOR data item")),
            Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => Ok(value),
            Err(err) => Err(self.err_here(format!("failed to read CBOR input: {err}"))),
        }
    }

    fn err_at(&self, offset: usize, message: impl Into<String>) -> CborError {
        CborError {
            offset,
            message: message.into(),
        }
    }

    fn err_here(&self, message: impl Into<String>) -> CborError {
        self.err_at(self.pos, message)
    }

    fn read_byte(&mut self) -> Result<u8, CborError> {
        Ok(self.read_exact::<1>(self.pos)?[0])
    }

    fn read_exact<const N: usize>(&mut self, start: usize) -> Result<[u8; N], CborError> {
        let mut buf = [0; N];
        self.reader.read_exact(&mut buf).map_err(|err| {
            if err.kind() == io::ErrorKind::UnexpectedEof {
                self.err_at(start, "unexpected end of CBOR input")
            } else {
                self.err_at(start, format!("failed to read CBOR input: {err}"))
            }
        })?;
        self.pos = self.pos.saturating_add(N);
        Ok(buf)
    }

    fn read_uint_arg(&mut self, start: usize, info: u8) -> Result<u64, CborError> {
        match info {
            0..=23 => Ok(u64::from(info)),
            24 => {
                let b = self.read_exact::<1>(start)?[0];
                if b <= 23 {
                    return Err(self.err_at(
                        start,
                        format!("non-shortest CBOR encoding: {b} encoded with additional info 24"),
                    ));
                }
                Ok(u64::from(b))
            }
            25 => {
                let val = u16::from_be_bytes(self.read_exact::<2>(start)?);
                if val <= 0xff {
                    return Err(self.err_at(
                        start,
                        format!(
                            "non-shortest CBOR encoding: {val} encoded with additional info 25"
                        ),
                    ));
                }
                Ok(u64::from(val))
            }
            26 => {
                let val = u32::from_be_bytes(self.read_exact::<4>(start)?);
                if val <= 0xffff {
                    return Err(self.err_at(
                        start,
                        format!(
                            "non-shortest CBOR encoding: {val} encoded with additional info 26"
                        ),
                    ));
                }
                Ok(u64::from(val))
            }
            27 => {
                let val = u64::from_be_bytes(self.read_exact::<8>(start)?);
                if val <= 0xffff_ffff {
                    return Err(self.err_at(
                        start,
                        format!(
                            "non-shortest CBOR encoding: {val} encoded with additional info 27"
                        ),
                    ));
                }
                Ok(val)
            }
            28..=30 => Err(self.err_at(start, format!("reserved CBOR additional info {info}"))),
            31 => Err(self.err_at(start, "indefinite-length CBOR encoding is not supported")),
            _ => unreachable!("5-bit additional info is always <= 31"),
        }
    }

    fn read_len(
        &mut self,
        start: usize,
        info: u8,
        min_bytes_per_elem: usize,
    ) -> Result<usize, CborError> {
        let len_u64 = self.read_uint_arg(start, info)?;
        let len = usize::try_from(len_u64)
            .map_err(|_| self.err_at(start, "CBOR length exceeds platform address space"))?;
        if let Some(input_len) = self.input_len
            && len.saturating_mul(min_bytes_per_elem) > input_len - self.pos
        {
            return Err(self.err_at(start, "unexpected end of CBOR input"));
        }
        Ok(len)
    }

    fn read_text_body(&mut self, start: usize, info: u8) -> Result<String, CborError> {
        let len = self.read_len(start, info, 1)?;
        let body_start = self.pos;
        let mut bytes = Vec::new();
        while bytes.len() < len {
            let chunk = match self.reader.fill_buf() {
                Ok([]) => return Err(self.err_at(start, "unexpected end of CBOR input")),
                Ok(chunk) => chunk,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => {
                    return Err(self.err_here(format!("failed to read CBOR input: {err}")));
                }
            };
            let count = chunk.len().min(len - bytes.len());
            bytes.extend_from_slice(&chunk[..count]);
            self.reader.consume(count);
            self.pos = self.pos.saturating_add(count);
        }
        String::from_utf8(bytes)
            .map_err(|_| self.err_at(body_start, "invalid UTF-8 in CBOR text string"))
    }

    fn parse_item(&mut self, depth: usize) -> Result<JsonValue, CborError> {
        let start = self.pos;
        let ib = self.read_byte()?;
        let major = ib >> 5;
        let info = ib & 0x1f;

        match major {
            0 => {
                let n = self.read_uint_arg(start, info)?;
                Ok(JsonValue::Number(n.to_string()))
            }
            1 => {
                let n = self.read_uint_arg(start, info)?;
                let signed = -1_i128 - i128::from(n);
                let val = i64::try_from(signed).map_err(|_| {
                    self.err_at(
                        start,
                        format!("negative CBOR integer {signed} overflows signed 64-bit range"),
                    )
                })?;
                Ok(JsonValue::Number(val.to_string()))
            }
            2 => Err(self.err_at(start, "CBOR byte strings (major type 2) are not supported")),
            3 => self.read_text_body(start, info).map(JsonValue::String),
            4 => self.parse_array(start, info, depth),
            5 => self.parse_map(start, info, depth),
            6 => Err(self.err_at(start, "CBOR semantic tags (major type 6) are not supported")),
            7 => self.parse_simple_or_float(start, info),
            _ => unreachable!("3-bit major type is always <= 7"),
        }
    }

    fn parse_array(
        &mut self,
        start: usize,
        info: u8,
        depth: usize,
    ) -> Result<JsonValue, CborError> {
        let next_depth = depth + 1;
        if next_depth > self.max_depth {
            return Err(self.err_at(
                start,
                format!("CBOR nesting depth exceeds maximum of {}", self.max_depth),
            ));
        }
        let len = self.read_len(start, info, 1)?;
        let mut items = Vec::with_capacity(self.input_len.map_or(0, |_| len));
        for _ in 0..len {
            items.push(self.parse_item(next_depth)?);
        }
        Ok(JsonValue::Array(items))
    }

    fn parse_map(&mut self, start: usize, info: u8, depth: usize) -> Result<JsonValue, CborError> {
        let next_depth = depth + 1;
        if next_depth > self.max_depth {
            return Err(self.err_at(
                start,
                format!("CBOR nesting depth exceeds maximum of {}", self.max_depth),
            ));
        }
        let len = self.read_len(start, info, 2)?;
        let mut members = Vec::with_capacity(self.input_len.map_or(0, |_| len));
        for _ in 0..len {
            let key_start = self.pos;
            let key_ib = self.read_byte()?;
            let key_major = key_ib >> 5;
            let key_info = key_ib & 0x1f;
            if key_major != 3 {
                return Err(self.err_at(
                    key_start,
                    format!(
                        "CBOR map key must be a UTF-8 text string (major type 3), found major type {key_major}"
                    ),
                ));
            }
            let key = self.read_text_body(key_start, key_info)?;
            let val = self.parse_item(next_depth)?;
            members.push((key, val));
        }
        Ok(JsonValue::Object(members))
    }

    fn parse_simple_or_float(&mut self, start: usize, info: u8) -> Result<JsonValue, CborError> {
        match info {
            20 => Ok(JsonValue::Bool(false)),
            21 => Ok(JsonValue::Bool(true)),
            22 => Ok(JsonValue::Null),
            25 => Err(self.err_at(start, "CBOR half-precision floats (0xf9) are not supported")),
            26 => Err(self.err_at(
                start,
                "CBOR single-precision floats (0xfa) are not supported",
            )),
            27 => Err(self.err_at(
                start,
                "CBOR double-precision floats (0xfb) are not supported",
            )),
            28..=30 => Err(self.err_at(start, format!("reserved CBOR additional info {info}"))),
            31 => Err(self.err_at(
                start,
                "unexpected CBOR indefinite-length break stop code (0xff)",
            )),
            other => Err(self.err_at(
                start,
                format!("unsupported CBOR simple value (additional info {other})"),
            )),
        }
    }
}

/// Decodes the `{cst, ast, errors}` CBOR of a peg-hs parse without recursion and without
/// a nesting limit (Emet ADR 0068).
///
/// It accepts and rejects the same forms as [`parse_cbor`], with the same [`CborError`],
/// except that it accepts nesting deeper than [`DEFAULT_MAX_CBOR_DEPTH`]. The arrays and
/// maps being read are kept on a stack on the heap. Every item takes at least one byte,
/// so the stack is never longer than the input.
pub(crate) fn parse_unbounded_cbor(bytes: &[u8]) -> Result<JsonValue, CborError> {
    CborDecoder {
        reader: bytes,
        input_len: Some(bytes.len()),
        pos: 0,
        max_depth: usize::MAX,
    }
    .decode_unbounded()
}

/// [`parse_unbounded_cbor`] on a buffered reader; requires EOF after the item.
pub(crate) fn parse_unbounded_cbor_reader<R: BufRead>(
    reader: &mut R,
) -> Result<JsonValue, CborError> {
    CborDecoder {
        reader,
        input_len: None,
        pos: 0,
        max_depth: usize::MAX,
    }
    .decode_unbounded()
}

/// Drops a [`JsonValue`] of any depth without recursion.
pub(crate) fn drop_json_iteratively(value: JsonValue) {
    let mut stack = vec![value];
    while let Some(value) = stack.pop() {
        match value {
            JsonValue::Array(items) => stack.extend(items),
            JsonValue::Object(members) => stack.extend(members.into_iter().map(|(_, v)| v)),
            _ => {}
        }
    }
}

/// An array or map whose items are being read by [`CborDecoder::decode_unbounded`].
enum Open {
    Array {
        items: Vec<JsonValue>,
        remaining: usize,
    },
    Map {
        members: Vec<(String, JsonValue)>,
        key: Option<String>,
        remaining: usize,
    },
}

impl Open {
    fn into_items(self) -> Vec<JsonValue> {
        match self {
            Self::Array { items, .. } => items,
            Self::Map { members, .. } => members.into_iter().map(|(_, v)| v).collect(),
        }
    }
}

/// The next step of [`CborDecoder::decode_unbounded`]: a whole item, or an array or map
/// whose items follow.
enum Head {
    Item(JsonValue),
    Open(Open),
}

impl<R: BufRead> CborDecoder<R> {
    fn decode_unbounded(&mut self) -> Result<JsonValue, CborError> {
        let mut open = Vec::new();
        let result = self.unbounded_item(&mut open);
        // Items read before an error may be deep; nothing here drops them recursively.
        open.into_iter()
            .flat_map(Open::into_items)
            .for_each(drop_json_iteratively);
        let value = result?;
        match self.reader.read_exact(&mut [0]) {
            Ok(()) => {
                drop_json_iteratively(value);
                Err(self.err_here("unexpected trailing bytes after CBOR data item"))
            }
            Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => Ok(value),
            Err(err) => {
                drop_json_iteratively(value);
                Err(self.err_here(format!("failed to read CBOR input: {err}")))
            }
        }
    }

    /// Reads one item into `open` until the outermost item is complete.
    fn unbounded_item(&mut self, open: &mut Vec<Open>) -> Result<JsonValue, CborError> {
        loop {
            if let Some(Open::Map {
                key: key @ None, ..
            }) = open.last_mut()
            {
                *key = Some(self.read_map_key()?);
            }
            let mut done = match self.read_head()? {
                Head::Open(o) => {
                    open.push(o);
                    continue;
                }
                Head::Item(v) => v,
            };
            loop {
                match open.last_mut() {
                    None => return Ok(done),
                    Some(Open::Array { items, remaining }) => {
                        items.push(done);
                        *remaining -= 1;
                        if *remaining > 0 {
                            break;
                        }
                    }
                    Some(Open::Map {
                        members,
                        key,
                        remaining,
                    }) => {
                        members.push((key.take().unwrap_or_default(), done));
                        *remaining -= 1;
                        if *remaining > 0 {
                            break;
                        }
                    }
                }
                done = match open.pop() {
                    Some(Open::Array { items, .. }) => JsonValue::Array(items),
                    Some(Open::Map { members, .. }) => JsonValue::Object(members),
                    None => unreachable!("the stack was not empty"),
                };
            }
        }
    }

    fn read_map_key(&mut self) -> Result<String, CborError> {
        let key_start = self.pos;
        let key_ib = self.read_byte()?;
        let key_major = key_ib >> 5;
        if key_major != 3 {
            return Err(self.err_at(
                key_start,
                format!(
                    "CBOR map key must be a UTF-8 text string (major type 3), found major type {key_major}"
                ),
            ));
        }
        self.read_text_body(key_start, key_ib & 0x1f)
    }

    /// The header of one item: a scalar is read whole; an empty array or map is whole too.
    fn read_head(&mut self) -> Result<Head, CborError> {
        let start = self.pos;
        let ib = self.read_byte()?;
        let major = ib >> 5;
        let info = ib & 0x1f;
        match major {
            4 => {
                let len = self.read_len(start, info, 1)?;
                let items = Vec::with_capacity(self.input_len.map_or(0, |_| len));
                Ok(if len == 0 {
                    Head::Item(JsonValue::Array(items))
                } else {
                    Head::Open(Open::Array {
                        items,
                        remaining: len,
                    })
                })
            }
            5 => {
                let len = self.read_len(start, info, 2)?;
                let members = Vec::with_capacity(self.input_len.map_or(0, |_| len));
                Ok(if len == 0 {
                    Head::Item(JsonValue::Object(members))
                } else {
                    Head::Open(Open::Map {
                        members,
                        key: None,
                        remaining: len,
                    })
                })
            }
            0 => Ok(Head::Item(JsonValue::Number(
                self.read_uint_arg(start, info)?.to_string(),
            ))),
            1 => {
                let n = self.read_uint_arg(start, info)?;
                let signed = -1_i128 - i128::from(n);
                let val = i64::try_from(signed).map_err(|_| {
                    self.err_at(
                        start,
                        format!("negative CBOR integer {signed} overflows signed 64-bit range"),
                    )
                })?;
                Ok(Head::Item(JsonValue::Number(val.to_string())))
            }
            2 => Err(self.err_at(start, "CBOR byte strings (major type 2) are not supported")),
            3 => self
                .read_text_body(start, info)
                .map(|s| Head::Item(JsonValue::String(s))),
            6 => Err(self.err_at(start, "CBOR semantic tags (major type 6) are not supported")),
            7 => self.parse_simple_or_float(start, info).map(Head::Item),
            _ => unreachable!("3-bit major type is always <= 7"),
        }
    }
}

/// Encodes a [`JsonValue`] using RFC 8949 Section 4.1 preferred-serialization CBOR.
pub fn encode_cbor(value: &JsonValue) -> Result<Vec<u8>, CborError> {
    encode_cbor_with_depth(value, DEFAULT_MAX_CBOR_DEPTH)
}

/// Encodes a [`JsonValue`] as RFC 8949 CBOR enforcing nesting limit `max_depth`.
pub fn encode_cbor_with_depth(value: &JsonValue, max_depth: usize) -> Result<Vec<u8>, CborError> {
    let mut out = Vec::new();
    encode_item(value, 0, max_depth, &mut out)?;
    Ok(out)
}

/// Writes the encoding of a JSON value without the value. The length of an array or an object
/// comes first, and [`CborWriter::end`] closes it.
#[derive(Default)]
pub(crate) struct CborWriter {
    out: Vec<u8>,
    depth: usize,
}

impl CborWriter {
    pub(crate) fn into_bytes(self) -> Vec<u8> {
        self.out
    }

    fn open(&mut self, major: u8, len: usize) -> Result<(), CborError> {
        self.depth += 1;
        if self.depth > DEFAULT_MAX_CBOR_DEPTH {
            return Err(CborError {
                offset: self.out.len(),
                message: format!("CBOR nesting depth exceeds maximum of {DEFAULT_MAX_CBOR_DEPTH}"),
            });
        }
        encode_uint_header(major, len as u64, &mut self.out);
        Ok(())
    }

    pub(crate) fn array(&mut self, len: usize) -> Result<(), CborError> {
        self.open(4, len)
    }

    pub(crate) fn object(&mut self, len: usize) -> Result<(), CborError> {
        self.open(5, len)
    }

    pub(crate) fn end(&mut self) {
        self.depth -= 1;
    }

    pub(crate) fn text(&mut self, text: &str) {
        encode_text(text, &mut self.out);
    }

    pub(crate) fn null(&mut self) {
        self.out.push(0xf6);
    }

    pub(crate) fn bool(&mut self, val: bool) {
        self.out.push(if val { 0xf5 } else { 0xf4 });
    }

    pub(crate) fn uint(&mut self, val: u64) {
        encode_uint_header(0, val, &mut self.out);
    }

    /// A number as its decimal digits.
    pub(crate) fn number(&mut self, digits: &str) {
        encode_number(digits, &mut self.out);
    }

    pub(crate) fn json(&mut self, value: &JsonValue) -> Result<(), CborError> {
        encode_item(value, self.depth, DEFAULT_MAX_CBOR_DEPTH, &mut self.out)
    }
}

fn encode_number(raw: &str, out: &mut Vec<u8>) {
    if let Ok(u) = raw.parse::<u64>() {
        encode_uint_header(0, u, out);
    } else if let Ok(i) = raw.parse::<i64>() {
        // `i` is negative since `u64` failed above.
        let n = (-1_i128 - i128::from(i)) as u64;
        encode_uint_header(1, n, out);
    } else {
        encode_text(raw, out);
    }
}

fn encode_uint_header(major: u8, val: u64, out: &mut Vec<u8>) {
    let prefix = major << 5;
    if val <= 23 {
        out.push(prefix | (val as u8));
    } else if val <= u64::from(u8::MAX) {
        out.push(prefix | 24);
        out.push(val as u8);
    } else if val <= u64::from(u16::MAX) {
        out.push(prefix | 25);
        out.extend_from_slice(&(val as u16).to_be_bytes());
    } else if val <= u64::from(u32::MAX) {
        out.push(prefix | 26);
        out.extend_from_slice(&(val as u32).to_be_bytes());
    } else {
        out.push(prefix | 27);
        out.extend_from_slice(&val.to_be_bytes());
    }
}

fn encode_text(text: &str, out: &mut Vec<u8>) {
    encode_uint_header(3, text.len() as u64, out);
    out.extend_from_slice(text.as_bytes());
}

fn encode_item(
    value: &JsonValue,
    depth: usize,
    max_depth: usize,
    out: &mut Vec<u8>,
) -> Result<(), CborError> {
    match value {
        JsonValue::Null => out.push(0xf6),
        JsonValue::Bool(false) => out.push(0xf4),
        JsonValue::Bool(true) => out.push(0xf5),
        JsonValue::Number(raw) => encode_number(raw, out),
        JsonValue::String(s) => encode_text(s, out),
        JsonValue::Array(items) => {
            let next_depth = depth + 1;
            if next_depth > max_depth {
                return Err(CborError {
                    offset: out.len(),
                    message: format!("CBOR nesting depth exceeds maximum of {max_depth}"),
                });
            }
            encode_uint_header(4, items.len() as u64, out);
            for item in items {
                encode_item(item, next_depth, max_depth, out)?;
            }
        }
        JsonValue::Object(entries) => {
            let next_depth = depth + 1;
            if next_depth > max_depth {
                return Err(CborError {
                    offset: out.len(),
                    message: format!("CBOR nesting depth exceeds maximum of {max_depth}"),
                });
            }
            encode_uint_header(5, entries.len() as u64, out);
            for (k, v) in entries {
                encode_text(k, out);
                encode_item(v, next_depth, max_depth, out)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::json::parse_json;
    use std::io::{BufReader, Cursor, Read};

    #[test]
    fn adr0056_i1_i3_chunked_cbor() {
        let value = parse_json(r#"{"日本語":["𐀀",4294967296,65536,-257,null,{"a":true}]}"#)
            .expect("JSON fixture");
        let encoded = encode_cbor(&value).expect("encode CBOR fixture");

        for size in [1, 2, 3, 7, 4096] {
            let mut reader = BufReader::with_capacity(size, Cursor::new(&encoded));
            assert_eq!(parse_cbor_reader(&mut reader), Ok(value.clone()));
        }

        for end in 0..encoded.len() {
            let mut reader = BufReader::with_capacity(1, &encoded[..end]);
            assert!(parse_cbor_reader(&mut reader).is_err());
        }

        let mut trailing = encoded;
        let offset = trailing.len();
        trailing.push(0xf6);
        let err = parse_cbor_reader(&mut BufReader::with_capacity(1, &trailing[..]))
            .expect_err("one CBOR data item only");
        assert_eq!(err.offset, offset);

        for header in [0x7b, 0x9b, 0xbb] {
            let huge = [header, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff];
            let err = parse_cbor_reader(&mut BufReader::with_capacity(1, &huge[..]))
                .expect_err("declared bytes or entries are absent");
            assert!(err.offset <= huge.len());
        }
    }

    #[test]
    fn adr0056_i2_rejects_a_decoded_header_without_reading_the_rest() {
        struct InvalidHeader(bool);

        impl Read for InvalidHeader {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                assert!(
                    !self.0,
                    "decoder must reject byte strings without reading more input"
                );
                self.0 = true;
                buf[0] = 0x5b;
                Ok(1)
            }
        }

        let err = parse_cbor_reader(&mut BufReader::new(InvalidHeader(false)))
            .expect_err("byte strings are outside the CBOR subset");
        assert_eq!(err.offset, 0);
        assert!(err.message.contains("byte strings"));
    }

    #[test]
    fn adr0056_i5_slice_and_ffi() {
        for (bytes, offset, message) in [
            (&[0x82, 0x00][..], 0, "unexpected end of CBOR input"),
            (&[0x18][..], 0, "unexpected end of CBOR input"),
            (&[0x61, 0xff][..], 1, "invalid UTF-8 in CBOR text string"),
            (
                &[0xf6, 0xf6][..],
                1,
                "unexpected trailing bytes after CBOR data item",
            ),
        ] {
            let err = parse_cbor(bytes).expect_err("invalid slice");
            assert_eq!((err.offset, err.message.as_str()), (offset, message));
        }
    }

    #[test]
    fn cbor_doctest_smoke() {
        let val = parse_cbor(b"\xa1\x61\x61\x82\x01\xf6").expect("parse doctest cbor");
        assert_eq!(
            val,
            JsonValue::Object(vec![(
                "a".to_owned(),
                JsonValue::Array(vec![JsonValue::Number("1".to_owned()), JsonValue::Null])
            )])
        );
        let encoded = encode_cbor(&val).expect("encode doctest cbor");
        assert_eq!(encoded, b"\xa1\x61\x61\x82\x01\xf6");
    }
}
