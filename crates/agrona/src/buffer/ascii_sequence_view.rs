use core::fmt;

use crate::buffer::{DirectBuffer, MutableDirectBuffer};

/// Lightweight view over an ASCII region of a [`DirectBuffer`].
#[derive(Clone, Copy)]
pub struct AsciiSequenceView<'a> {
    buffer: Option<&'a dyn DirectBuffer>,
    offset: usize,
    length: usize,
}

impl<'a> AsciiSequenceView<'a> {
    #[inline]
    pub const fn empty() -> Self {
        Self {
            buffer: None,
            offset: 0,
            length: 0,
        }
    }

    #[inline]
    pub fn new(buffer: &'a dyn DirectBuffer, offset: usize, length: usize) -> Self {
        Self {
            buffer: Some(buffer),
            offset,
            length,
        }
    }

    #[inline]
    pub fn wrap(&mut self, buffer: &'a dyn DirectBuffer, offset: usize, length: usize) -> &mut Self {
        self.buffer = Some(buffer);
        self.offset = offset;
        self.length = length;
        self
    }

    #[inline]
    pub fn reset(&mut self) {
        self.buffer = None;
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
    pub fn char_at(&self, index: usize) -> char {
        assert!(
            index < self.length,
            "index={index} out of bounds for length={}",
            self.length
        );
        let buf = self.buffer.expect("buffer not wrapped");
        buf.get_u8(self.offset + index) as char
    }

    #[inline]
    pub fn sub_sequence(&self, start: usize, end: usize) -> Self {
        assert!(start <= end && end <= self.length, "invalid range {start}..{end}");
        Self {
            buffer: self.buffer,
            offset: self.offset + start,
            length: end - start,
        }
    }

    #[inline]
    pub fn copy_to(&self, dst: &mut dyn MutableDirectBuffer, dst_offset: usize) -> usize {
        match self.buffer {
            Some(buf) if self.length > 0 => {
                dst.put_buffer(dst_offset, buf, self.offset, self.length);
                self.length
            }
            _ => 0,
        }
    }
}

impl Default for AsciiSequenceView<'_> {
    fn default() -> Self {
        Self::empty()
    }
}

impl fmt::Display for AsciiSequenceView<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.buffer {
            Some(buf) if self.length > 0 => {
                buf.append_string_without_length_ascii(self.offset, self.length, f)?;
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

impl fmt::Debug for AsciiSequenceView<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "AsciiSequenceView(\"{self}\")")
    }
}
