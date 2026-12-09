use std::io::{self, Read, Write};

/// Maximum input byte length aligned with `-max_len=20000`.
pub const MAX_FUZZ_LEN: usize = 20_000;

/// Lightweight cursor over raw fuzzer bytes without external crates (`arbitrary`).
pub struct ByteCursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> ByteCursor<'a> {
    #[must_use]
    pub fn new(data: &'a [u8]) -> Self {
        let capped = &data[..data.len().min(MAX_FUZZ_LEN)];
        Self {
            data: capped,
            pos: 0,
        }
    }

    #[must_use]
    pub fn take_u8(&mut self) -> u8 {
        if let Some(&b) = self.data.get(self.pos) {
            self.pos += 1;
            b
        } else {
            0
        }
    }

    #[must_use]
    pub fn take_u16_le(&mut self) -> u16 {
        let b0 = self.take_u8();
        let b1 = self.take_u8();
        u16::from_le_bytes([b0, b1])
    }

    #[must_use]
    pub fn take_u64_le(&mut self) -> u64 {
        let mut buf = [0u8; 8];
        for slot in &mut buf {
            *slot = self.take_u8();
        }
        u64::from_le_bytes(buf)
    }

    #[must_use]
    pub fn take_array<const N: usize>(&mut self) -> [u8; N] {
        let mut out = [0u8; N];
        for slot in &mut out {
            *slot = self.take_u8();
        }
        out
    }

    #[must_use]
    pub fn take_slice(&mut self, max_len: usize) -> &'a [u8] {
        let avail = self.data.len().saturating_sub(self.pos);
        let len = avail.min(max_len);
        let slice = &self.data[self.pos..self.pos + len];
        self.pos += len;
        slice
    }

    #[must_use]
    pub fn take_len_prefixed(&mut self, max_len: usize) -> &'a [u8] {
        let raw_len = usize::from(self.take_u16_le());
        self.take_slice(raw_len.min(max_len))
    }

    #[must_use]
    pub fn rest(&self) -> &'a [u8] {
        &self.data[self.pos..]
    }
}

/// Converts raw bytes to UTF-8 if valid, or lossy UTF-8 string capped to [`MAX_FUZZ_LEN`].
#[must_use]
pub fn lossy_utf8_capped(data: &[u8]) -> String {
    let capped = &data[..data.len().min(MAX_FUZZ_LEN)];
    String::from_utf8_lossy(capped).into_owned()
}

/// Bounded in-memory `Read + Write` stream for TLS handshake fuzzing.
pub struct MemStream<'a> {
    incoming: &'a [u8],
    pos: usize,
    outgoing: Vec<u8>,
    max_write: usize,
}

impl<'a> MemStream<'a> {
    #[must_use]
    pub fn new(incoming: &'a [u8]) -> Self {
        let capped = &incoming[..incoming.len().min(MAX_FUZZ_LEN)];
        Self {
            incoming: capped,
            pos: 0,
            outgoing: Vec::new(),
            max_write: 65_536,
        }
    }
}

impl Read for MemStream<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.incoming.len() {
            return Ok(0);
        }
        let n = buf.len().min(self.incoming.len() - self.pos);
        buf[..n].copy_from_slice(&self.incoming[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

impl Write for MemStream<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let remaining = self.max_write.saturating_sub(self.outgoing.len());
        if remaining > 0 {
            let take = buf.len().min(remaining);
            self.outgoing.extend_from_slice(&buf[..take]);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
