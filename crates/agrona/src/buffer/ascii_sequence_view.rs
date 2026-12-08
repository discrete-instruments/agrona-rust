use core::cmp::Ordering;
use core::fmt;
use core::hash::{Hash, Hasher};

use crate::buffer::{compare_slices_signed, DirectBuffer, MutableDirectBuffer};

/// Lightweight view over an ASCII region of a [`DirectBuffer`].
#[derive(Clone, Copy)]
pub struct AsciiSequenceView<'a> {
    buffer: Option<&'a dyn DirectBuffer>,
    slice: &'a [u8],
    offset: usize,
    length: usize,
}

impl<'a> AsciiSequenceView<'a> {
    #[inline]
    pub const fn empty() -> Self {
        Self {
            buffer: None,
            slice: &[],
            offset: 0,
            length: 0,
        }
    }

    #[inline]
    pub fn new(buffer: &'a dyn DirectBuffer, offset: usize, length: usize) -> Self {
        buffer.bounds_check(offset, length);
        let slice = &buffer.as_slice()[offset..offset + length];
        Self {
            buffer: Some(buffer),
            slice,
            offset,
            length,
        }
    }

    #[inline]
    pub fn wrap(&mut self, buffer: &'a dyn DirectBuffer, offset: usize, length: usize) -> &mut Self {
        buffer.bounds_check(offset, length);
        self.buffer = Some(buffer);
        self.slice = &buffer.as_slice()[offset..offset + length];
        self.offset = offset;
        self.length = length;
        self
    }

    #[inline]
    pub fn reset(&mut self) {
        self.buffer = None;
        self.slice = &[];
        self.offset = 0;
        self.length = 0;
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.length
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.length == 0
    }

    #[inline]
    pub fn offset(&self) -> usize {
        self.offset
    }

    #[inline]
    pub fn buffer(&self) -> Option<&'a dyn DirectBuffer> {
        self.buffer
    }

    #[inline]
    pub fn as_bytes(&self) -> &'a [u8] {
        self.slice
    }

    #[inline]
    pub fn char_at(&self, index: usize) -> char {
        assert!(
            index < self.length,
            "index={index} out of bounds for length={}",
            self.length
        );
        self.slice[index] as char
    }

    #[inline]
    pub fn sub_sequence(&self, start: usize, end: usize) -> Self {
        assert!(start <= end && end <= self.length, "invalid range {start}..{end}");
        Self {
            buffer: self.buffer,
            slice: &self.slice[start..end],
            offset: self.offset + start,
            length: end - start,
        }
    }

    #[inline]
    pub fn copy_to(&self, dst: &mut dyn MutableDirectBuffer, dst_offset: usize) -> usize {
        if self.length > 0 {
            dst.put_bytes(dst_offset, self.slice);
            self.length
        } else {
            0
        }
    }
}

impl Default for AsciiSequenceView<'_> {
    fn default() -> Self {
        Self::empty()
    }
}

impl PartialEq for AsciiSequenceView<'_> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.slice == other.slice
    }
}

impl Eq for AsciiSequenceView<'_> {}

impl PartialOrd for AsciiSequenceView<'_> {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for AsciiSequenceView<'_> {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        compare_slices_signed(self.slice, other.slice)
    }
}

impl Hash for AsciiSequenceView<'_> {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.slice.hash(state);
    }
}

impl AsRef<[u8]> for AsciiSequenceView<'_> {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.slice
    }
}

impl fmt::Display for AsciiSequenceView<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.slice.is_empty() {
            let mut out = [0u8; 256];
            let mut pos = 0usize;
            for &b in self.slice {
                out[pos] = if b.is_ascii() { b } else { b'?' };
                pos += 1;
                if pos == out.len() {
                    // SAFETY: all bytes written into `out` are ASCII.
                    f.write_str(unsafe { core::str::from_utf8_unchecked(&out[..pos]) })?;
                    pos = 0;
                }
            }
            if pos > 0 {
                // SAFETY: all bytes written into `out` are ASCII.
                f.write_str(unsafe { core::str::from_utf8_unchecked(&out[..pos]) })?;
            }
        }
        Ok(())
    }
}

impl fmt::Debug for AsciiSequenceView<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "AsciiSequenceView(\"{self}\")")
    }
}
