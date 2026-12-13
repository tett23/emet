use std::ops::Range;
use std::sync::Arc;

/// Immutable view into a contiguous byte buffer.
#[derive(Clone, Debug)]
pub struct ByteSlice {
    buf: Arc<[u8]>,
    range: Range<usize>,
}

impl ByteSlice {
    pub(crate) fn new(bytes: impl Into<Arc<[u8]>>) -> Self {
        let buf = bytes.into();
        let range = 0..buf.len();
        Self { buf, range }
    }

    pub(crate) fn as_slice(&self) -> &[u8] {
        &self.buf[self.range.clone()]
    }

    /// Takes offsets relative to the current view, clamping to its bounds.
    pub(crate) fn slice(&self, start: usize, end: usize) -> Self {
        let start = self.range.start + start.min(self.range.len());
        let end = self.range.start + end.min(self.range.len());
        Self {
            buf: Arc::clone(&self.buf),
            range: start..end.max(start),
        }
    }

    #[cfg(test)]
    pub(crate) fn shares_buffer(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.buf, &other.buf)
    }

    #[cfg(test)]
    pub(crate) fn byte_range(&self) -> Range<usize> {
        self.range.clone()
    }
}

/// Immutable view into a contiguous UTF-8 string.
#[derive(Clone, Debug)]
pub struct TextSlice {
    buf: Arc<str>,
    range: Range<usize>,
}

impl TextSlice {
    pub(crate) fn new(text: impl Into<Arc<str>>) -> Self {
        let buf = text.into();
        let range = 0..buf.len();
        Self { buf, range }
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.buf[self.range.clone()]
    }

    /// Builds a shared view from UTF-8 byte offsets within the current view.
    pub(crate) fn slice_bytes(&self, start: usize, end: usize) -> Self {
        assert!(
            self.as_str().get(start..end).is_some(),
            "invalid UTF-8 slice"
        );
        Self {
            buf: Arc::clone(&self.buf),
            range: self.range.start + start..self.range.start + end,
        }
    }

    #[cfg(test)]
    pub(crate) fn shares_buffer(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.buf, &other.buf)
    }

    #[cfg(test)]
    pub(crate) fn byte_range(&self) -> Range<usize> {
        self.range.clone()
    }
}

pub(crate) mod builtins;
