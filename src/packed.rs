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
