//! Pure-Rust RFC 8259 JSON parser and renderer with nesting depth guard.
//!
//! Avoids floating-point representation by preserving JSON numbers as exact
//! validated decimal lexemes.

use std::fmt::{self, Write as _};

/// Default maximum nesting depth for arrays and objects (`peg-hs` ADR 0080 / ADR 0105).
pub const DEFAULT_MAX_JSON_DEPTH: usize = 256;

/// A decoded RFC 8259 JSON value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsonValue {
    Null,
    Bool(bool),
    Number(String),
    String(String),
    Array(Vec<JsonValue>),
    Object(Vec<(String, JsonValue)>),
}

impl JsonValue {
    /// Returns the string slice if this value is `JsonValue::String`.
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    /// Returns the boolean if this value is `JsonValue::Bool`.
    #[must_use]
    pub const fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    /// Returns the raw validated JSON number lexeme if this value is `JsonValue::Number`.
    #[must_use]
    pub fn as_number_str(&self) -> Option<&str> {
        match self {
            Self::Number(n) => Some(n.as_str()),
            _ => None,
        }
    }

    /// Parses an unsigned integer JSON number into `u64`.
    #[must_use]
    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Number(n) => n.parse::<u64>().ok(),
            _ => None,
        }
    }

    /// Parses an integer JSON number into `i64`.
    #[must_use]
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Number(n) => n.parse::<i64>().ok(),
            _ => None,
        }
    }

    /// Returns the element slice if this value is `JsonValue::Array`.
    #[must_use]
    pub fn as_array(&self) -> Option<&[JsonValue]> {
        match self {
            Self::Array(items) => Some(items.as_slice()),
            _ => None,
        }
    }

    /// Returns the member slice if this value is `JsonValue::Object`.
    #[must_use]
    pub fn as_object(&self) -> Option<&[(String, JsonValue)]> {
        match self {
            Self::Object(members) => Some(members.as_slice()),
            _ => None,
        }
    }

    /// Looks up a member by key if this value is `JsonValue::Object`.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&JsonValue> {
        self.as_object()?
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }

    /// Returns `true` when this value is `JsonValue::Null`.
    #[must_use]
    pub const fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }
}

/// Error returned when parsing RFC 8259 JSON fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonError {
    pub message: String,
    pub offset: usize,
    pub line: usize,
    pub column: usize,
}

impl fmt::Display for JsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} at line {}, column {} (byte {})",
            self.message, self.line, self.column, self.offset
        )
    }
}

impl std::error::Error for JsonError {}

/// Parses an RFC 8259 JSON document using [`DEFAULT_MAX_JSON_DEPTH`].
pub fn parse_json(input: &str) -> Result<JsonValue, JsonError> {
    parse_json_with_max_depth(input, DEFAULT_MAX_JSON_DEPTH)
}

/// Parses an RFC 8259 JSON document enforcing a nesting depth limit `max_depth`.
pub fn parse_json_with_max_depth(input: &str, max_depth: usize) -> Result<JsonValue, JsonError> {
    let mut parser = JsonParser {
        src: input,
        bytes: input.as_bytes(),
        pos: 0,
        max_depth,
    };
    parser.skip_ws();
    let val = parser.parse_value(0)?;
    parser.skip_ws();
    if parser.pos < parser.bytes.len() {
        return Err(parser.err_here("unexpected trailing content after JSON value"));
    }
    Ok(val)
}

/// Renders a [`JsonValue`] into compact RFC 8259 JSON.
#[must_use]
pub fn render_json(value: &JsonValue) -> String {
    let mut out = String::new();
    write_json(&mut out, value);
    out
}

fn write_json(out: &mut String, value: &JsonValue) {
    match value {
        JsonValue::Null => out.push_str("null"),
        JsonValue::Bool(true) => out.push_str("true"),
        JsonValue::Bool(false) => out.push_str("false"),
        JsonValue::Number(n) => out.push_str(n),
        JsonValue::String(s) => write_json_str(out, s),
        JsonValue::Array(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_json(out, item);
            }
            out.push(']');
        }
        JsonValue::Object(members) => {
            out.push('{');
            for (idx, (k, v)) in members.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_json_str(out, k);
                out.push(':');
                write_json(out, v);
            }
            out.push('}');
        }
    }
}

fn write_json_str(out: &mut String, s: &str) {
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

struct JsonParser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    max_depth: usize,
}

impl<'a> JsonParser<'a> {
    fn err_at(&self, offset: usize, message: impl Into<String>) -> JsonError {
        let mut clamped = offset.min(self.src.len());
        while clamped > 0 && !self.src.is_char_boundary(clamped) {
            clamped -= 1;
        }
        let prefix = &self.src[..clamped];
        let line = 1 + prefix.bytes().filter(|&b| b == b'\n').count();
        let line_start = prefix.rfind('\n').map_or(0, |idx| idx + 1);
        let column = 1 + prefix[line_start..].chars().count();
        JsonError {
            message: message.into(),
            offset: clamped,
            line,
            column,
        }
    }

    fn err_here(&self, message: impl Into<String>) -> JsonError {
        self.err_at(self.pos, message)
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn expect_byte(&mut self, expected: u8) -> Result<(), JsonError> {
        match self.peek() {
            Some(b) if b == expected => {
                self.pos += 1;
                Ok(())
            }
            Some(b) => Err(self.err_here(format!(
                "expected '{}', found '{}'",
                expected as char, b as char
            ))),
            None => Err(self.err_here(format!(
                "unexpected end of input, expected '{}'",
                expected as char
            ))),
        }
    }

    fn parse_value(&mut self, depth: usize) -> Result<JsonValue, JsonError> {
        self.skip_ws();
        let Some(b) = self.peek() else {
            return Err(self.err_here("unexpected end of input"));
        };
        match b {
            b'n' => self.parse_literal(b"null", JsonValue::Null),
            b't' => self.parse_literal(b"true", JsonValue::Bool(true)),
            b'f' => self.parse_literal(b"false", JsonValue::Bool(false)),
            b'"' => self.parse_string().map(JsonValue::String),
            b'[' => self.parse_array(depth),
            b'{' => self.parse_object(depth),
            b'-' | b'0'..=b'9' => self.parse_number().map(JsonValue::Number),
            other => Err(self.err_here(format!("unexpected byte '{}'", other as char))),
        }
    }

    fn parse_literal(&mut self, lit: &[u8], val: JsonValue) -> Result<JsonValue, JsonError> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err(self.err_here(format!(
                "expected '{}'",
                std::str::from_utf8(lit).unwrap_or("")
            )))
        }
    }

    fn parse_array(&mut self, depth: usize) -> Result<JsonValue, JsonError> {
        let next_depth = depth + 1;
        if next_depth > self.max_depth {
            return Err(self.err_here(format!(
                "JSON nesting depth exceeds maximum of {}",
                self.max_depth
            )));
        }
        self.expect_byte(b'[')?;
        self.skip_ws();
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            items.push(self.parse_value(next_depth)?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Array(items));
                }
                Some(b) => {
                    return Err(self.err_here(format!(
                        "expected ',' or ']' in array, found '{}'",
                        b as char
                    )));
                }
                None => return Err(self.err_here("unterminated JSON array")),
            }
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<JsonValue, JsonError> {
        let next_depth = depth + 1;
        if next_depth > self.max_depth {
            return Err(self.err_here(format!(
                "JSON nesting depth exceeds maximum of {}",
                self.max_depth
            )));
        }
        self.expect_byte(b'{')?;
        self.skip_ws();
        let mut members = Vec::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(members));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err(self.err_here("expected string key in JSON object"));
            }
            let key = self.parse_string()?;
            self.skip_ws();
            self.expect_byte(b':')?;
            let val = self.parse_value(next_depth)?;
            members.push((key, val));
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(members));
                }
                Some(b) => {
                    return Err(self.err_here(format!(
                        "expected ',' or '}}' in object, found '{}'",
                        b as char
                    )));
                }
                None => return Err(self.err_here("unterminated JSON object")),
            }
        }
    }

    fn parse_string(&mut self) -> Result<String, JsonError> {
        let start = self.pos;
        self.expect_byte(b'"')?;
        let mut out = String::new();
        loop {
            let Some(&b) = self.bytes.get(self.pos) else {
                return Err(self.err_at(start, "unterminated JSON string"));
            };
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b < 0x20 {
                return Err(self.err_here("unescaped control character in JSON string"));
            }
            if b == b'\\' {
                self.pos += 1;
                let esc_pos = self.pos;
                let Some(&esc) = self.bytes.get(esc_pos) else {
                    return Err(self.err_here("unterminated escape in JSON string"));
                };
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code) {
                            if !self.bytes[self.pos..].starts_with(b"\\u") {
                                return Err(self.err_here("lone high surrogate in JSON string"));
                            }
                            self.pos += 2;
                            let low = self.parse_hex4()?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return Err(
                                    self.err_here("invalid low surrogate after high surrogate")
                                );
                            }
                            let combined =
                                0x10000 + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                            let ch = char::from_u32(combined)
                                .ok_or_else(|| self.err_here("invalid Unicode surrogate pair"))?;
                            out.push(ch);
                        } else if (0xDC00..=0xDFFF).contains(&code) {
                            return Err(self.err_here("lone low surrogate in JSON string"));
                        } else {
                            let ch = char::from_u32(code as u32)
                                .ok_or_else(|| self.err_here("invalid Unicode code point"))?;
                            out.push(ch);
                        }
                    }
                    _ => {
                        return Err(self.err_at(esc_pos, "invalid escape sequence in JSON string"));
                    }
                }
            } else {
                let ch = self.src[self.pos..]
                    .chars()
                    .next()
                    .ok_or_else(|| self.err_here("invalid UTF-8"))?;
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
    }

    fn parse_hex4(&mut self) -> Result<u16, JsonError> {
        let mut val: u16 = 0;
        for _ in 0..4 {
            let Some(&b) = self.bytes.get(self.pos) else {
                return Err(self.err_here("incomplete \\uXXXX escape"));
            };
            let digit = match b {
                b'0'..=b'9' => (b - b'0') as u16,
                b'a'..=b'f' => (b - b'a' + 10) as u16,
                b'A'..=b'F' => (b - b'A' + 10) as u16,
                _ => return Err(self.err_here("invalid hex digit in \\uXXXX escape")),
            };
            val = (val << 4) | digit;
            self.pos += 1;
        }
        Ok(val)
    }

    fn parse_number(&mut self) -> Result<String, JsonError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => {
                self.pos += 1;
                if self.peek().is_some_and(|b| b.is_ascii_digit()) {
                    return Err(self.err_here("leading zeros are not allowed in JSON numbers"));
                }
            }
            Some(b'1'..=b'9') => {
                while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                    self.pos += 1;
                }
            }
            _ => return Err(self.err_here("expected digit in JSON number")),
        }

        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !self.peek().is_some_and(|b| b.is_ascii_digit()) {
                return Err(self.err_here("expected digit after '.' in JSON number"));
            }
            while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                self.pos += 1;
            }
        }

        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !self.peek().is_some_and(|b| b.is_ascii_digit()) {
                return Err(self.err_here("expected digit in JSON number exponent"));
            }
            while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                self.pos += 1;
            }
        }

        Ok(self.src[start..self.pos].to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_roundtrip_and_errors() {
        let input = r#"{"a":[1,-2.5e3,true,false,null],"b":"hi\n\u3042\uD83D\uDE00"}"#;
        let val = parse_json(input).expect("parses");
        assert_eq!(val.get("b").and_then(JsonValue::as_str), Some("hi\nあ😀"));
        let rendered = render_json(&val);
        let reparsed = parse_json(&rendered).expect("reparses");
        assert_eq!(val, reparsed);

        assert!(parse_json("01").is_err());
        assert!(parse_json("[1,]").is_err());
        assert!(parse_json("{\"a\":1} extra").is_err());
        assert!(parse_json("\"\\uD800\"").is_err());
        assert!(parse_json("\"raw\nnewline\"").is_err());
    }
}
