use std::io::{self, Read, Seek, SeekFrom, Write};

use crate::buffer::{check_bounds_err, ByteOrder, DirectBuffer, MutableDirectBuffer};
use crate::error::AgronaError;

/// `std::io::Read` and `std::io::Seek` adapter over a [`DirectBuffer`].
pub struct DirectBufferInputStream<'a, B: DirectBuffer + ?Sized> {
    buffer: &'a B,
    offset: usize,
    length: usize,
    position: usize,
}

impl<'a, B: DirectBuffer + ?Sized> DirectBufferInputStream<'a, B> {
    pub fn new(buffer: &'a B) -> Self {
        Self::with_range(buffer, 0, buffer.capacity()).expect("valid full buffer range")
    }

    pub fn with_range(buffer: &'a B, offset: usize, length: usize) -> Result<Self, AgronaError> {
        check_bounds_err(offset, length, buffer.capacity())?;
        Ok(Self {
            buffer,
            offset,
            length,
            position: 0,
        })
    }

    #[inline]
    pub fn offset(&self) -> usize {
        self.offset
    }

    #[inline]
    pub fn length(&self) -> usize {
        self.length
    }

    #[inline]
    pub fn position(&self) -> usize {
        self.position
    }

    #[inline]
    pub fn available(&self) -> usize {
        self.length - self.position
    }

    #[inline]
    pub fn buffer(&self) -> &'a B {
        self.buffer
    }

    pub fn read_byte(&mut self) -> Option<u8> {
        if self.position >= self.length {
            return None;
        }
        let b = self.buffer.get_u8(self.offset + self.position);
        self.position += 1;
        Some(b)
    }

    pub fn skip(&mut self, n: usize) -> usize {
        let to_skip = n.min(self.available());
        self.position += to_skip;
        to_skip
    }
}

impl<B: DirectBuffer + ?Sized> Read for DirectBufferInputStream<'_, B> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let avail = self.available();
        if avail == 0 {
            return Ok(0);
        }
        let count = buf.len().min(avail);
        if count > 0 {
            self.buffer
                .get_bytes(self.offset + self.position, &mut buf[..count]);
            self.position += count;
        }
        Ok(count)
    }
}

impl<B: DirectBuffer + ?Sized> Seek for DirectBufferInputStream<'_, B> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let target: i128 = match pos {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::Current(delta) => self.position as i128 + delta as i128,
            SeekFrom::End(delta) => self.length as i128 + delta as i128,
        };
        if target < 0 || target > self.length as i128 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("seek position {target} out of bounds 0..={}", self.length),
            ));
        }
        self.position = target as usize;
        Ok(self.position as u64)
    }
}

/// Structured binary `DataInput`-style reader over a [`DirectBuffer`], defaulting to
/// [`ByteOrder::BigEndian`].
pub struct DirectBufferDataInput<'a, B: DirectBuffer + ?Sized> {
    buffer: &'a B,
    offset: usize,
    position: usize,
    limit: usize,
    byte_order: ByteOrder,
}

impl<'a, B: DirectBuffer + ?Sized> DirectBufferDataInput<'a, B> {
    pub fn new(buffer: &'a B) -> Self {
        Self::with_range(buffer, 0, buffer.capacity()).expect("valid full buffer range")
    }

    pub fn with_range(buffer: &'a B, offset: usize, length: usize) -> Result<Self, AgronaError> {
        check_bounds_err(offset, length, buffer.capacity())?;
        Ok(Self {
            buffer,
            offset,
            position: offset,
            limit: offset + length,
            byte_order: ByteOrder::BigEndian,
        })
    }

    #[inline]
    pub fn offset(&self) -> usize {
        self.offset
    }

    #[inline]
    pub fn position(&self) -> usize {
        self.position - self.offset
    }

    #[inline]
    pub fn byte_order(&self) -> ByteOrder {
        self.byte_order
    }

    #[inline]
    pub fn set_byte_order(&mut self, byte_order: ByteOrder) {
        self.byte_order = byte_order;
    }

    #[inline]
    pub fn remaining(&self) -> usize {
        self.limit - self.position
    }

    #[inline]
    fn ensure_remaining(&self, needed: usize) -> io::Result<()> {
        match self.position.checked_add(needed) {
            Some(end) if end <= self.limit => Ok(()),
            _ => Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!(
                    "position={} + {} exceeds limit={}",
                    self.position, needed, self.limit
                ),
            )),
        }
    }

    pub fn read_fully(&mut self, dst: &mut [u8]) -> io::Result<()> {
        self.ensure_remaining(dst.len())?;
        self.buffer.get_bytes(self.position, dst);
        self.position += dst.len();
        Ok(())
    }

    pub fn skip_bytes(&mut self, n: isize) -> isize {
        if n >= 0 {
            let to_skip = (n as usize).min(self.remaining());
            self.position += to_skip;
            to_skip as isize
        } else {
            let back = n.unsigned_abs();
            let actual = back
                .min(self.position - self.offset)
                .min(isize::MAX as usize);
            self.position -= actual;
            -(actual as isize)
        }
    }

    pub fn read_bool(&mut self) -> io::Result<bool> {
        Ok(self.read_u8()? != 0)
    }

    pub fn read_u8(&mut self) -> io::Result<u8> {
        self.ensure_remaining(1)?;
        let v = self.buffer.get_u8(self.position);
        self.position += 1;
        Ok(v)
    }

    pub fn read_i8(&mut self) -> io::Result<i8> {
        Ok(self.read_u8()? as i8)
    }

    pub fn read_i16(&mut self) -> io::Result<i16> {
        self.ensure_remaining(2)?;
        let v = self.buffer.get_i16_order(self.position, self.byte_order);
        self.position += 2;
        Ok(v)
    }

    pub fn read_u16(&mut self) -> io::Result<u16> {
        self.ensure_remaining(2)?;
        let v = self.buffer.get_u16_order(self.position, self.byte_order);
        self.position += 2;
        Ok(v)
    }

    pub fn read_i32(&mut self) -> io::Result<i32> {
        self.ensure_remaining(4)?;
        let v = self.buffer.get_i32_order(self.position, self.byte_order);
        self.position += 4;
        Ok(v)
    }

    pub fn read_u32(&mut self) -> io::Result<u32> {
        self.ensure_remaining(4)?;
        let v = self.buffer.get_u32_order(self.position, self.byte_order);
        self.position += 4;
        Ok(v)
    }

    pub fn read_i64(&mut self) -> io::Result<i64> {
        self.ensure_remaining(8)?;
        let v = self.buffer.get_i64_order(self.position, self.byte_order);
        self.position += 8;
        Ok(v)
    }

    pub fn read_f32(&mut self) -> io::Result<f32> {
        self.ensure_remaining(4)?;
        let v = self.buffer.get_f32_order(self.position, self.byte_order);
        self.position += 4;
        Ok(v)
    }

    pub fn read_f64(&mut self) -> io::Result<f64> {
        self.ensure_remaining(8)?;
        let v = self.buffer.get_f64_order(self.position, self.byte_order);
        self.position += 8;
        Ok(v)
    }

    /// Reads an unsigned-byte line (`\n`, `\r\n`, `\r`, or EOF), returning `None` at EOF
    /// (matching commit #406 unsigned byte handling).
    pub fn read_line(&mut self) -> io::Result<Option<String>> {
        if self.remaining() == 0 {
            return Ok(None);
        }
        let slice = &self.buffer.as_slice()[self.position..self.limit];
        let mut end = slice.len();
        let mut advance = slice.len();
        for (i, &b) in slice.iter().enumerate() {
            if b == b'\n' {
                end = i;
                advance = i + 1;
                break;
            }
            if b == b'\r' {
                end = i;
                advance = if slice.get(i + 1) == Some(&b'\n') {
                    i + 2
                } else {
                    i + 1
                };
                break;
            }
        }
        let line_bytes = &slice[..end];
        let line = if line_bytes.is_ascii() {
            // SAFETY: checked `is_ascii()`.
            unsafe { core::str::from_utf8_unchecked(line_bytes) }.to_owned()
        } else {
            line_bytes.iter().map(|&b| b as char).collect()
        };
        self.position += advance;
        Ok(Some(line))
    }

    /// Reads a `u16` length-prefixed UTF-8 string.
    pub fn read_utf(&mut self) -> io::Result<String> {
        let len = self.read_u16()? as usize;
        self.ensure_remaining(len)?;
        let s = self
            .buffer
            .get_string_without_length_utf8(self.position, len)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        self.position += len;
        Ok(s)
    }

    /// Reads an `i32` length-prefixed UTF-8 string, enforcing bounds against the wrapped slice.
    pub fn read_string_utf8(&mut self) -> io::Result<String> {
        let len = self.read_i32()?;
        if len < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("negative string length: {len}"),
            ));
        }
        let len = len as usize;
        self.ensure_remaining(len)?;
        let s = self
            .buffer
            .get_string_without_length_utf8(self.position, len)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        self.position += len;
        Ok(s)
    }

    /// Reads an `i32` length-prefixed ASCII string, enforcing bounds against the wrapped slice.
    pub fn read_string_ascii(&mut self) -> io::Result<String> {
        let len = self.read_i32()?;
        if len < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("negative string length: {len}"),
            ));
        }
        let len = len as usize;
        self.ensure_remaining(len)?;
        let s = self
            .buffer
            .get_string_without_length_ascii(self.position, len);
        self.position += len;
        Ok(s)
    }
}

/// Fixed-capacity `std::io::Write` adapter over a [`MutableDirectBuffer`].
pub struct DirectBufferOutputStream<'a, B: MutableDirectBuffer + ?Sized> {
    buffer: &'a mut B,
    offset: usize,
    length: usize,
    position: usize,
}

impl<'a, B: MutableDirectBuffer + ?Sized> DirectBufferOutputStream<'a, B> {
    pub fn new(buffer: &'a mut B) -> Self {
        let cap = buffer.capacity();
        Self::with_range(buffer, 0, cap)
    }

    pub fn with_range(buffer: &'a mut B, offset: usize, length: usize) -> Self {
        buffer.bounds_check(offset, length);
        Self {
            buffer,
            offset,
            length,
            position: 0,
        }
    }

    #[inline]
    pub fn position(&self) -> usize {
        self.position
    }

    #[inline]
    pub fn offset(&self) -> usize {
        self.offset
    }

    #[inline]
    pub fn length(&self) -> usize {
        self.length
    }

    #[inline]
    pub fn buffer(&self) -> &B {
        self.buffer
    }

    #[inline]
    pub fn buffer_mut(&mut self) -> &mut B {
        self.buffer
    }
}

impl<B: MutableDirectBuffer + ?Sized> Write for DirectBufferOutputStream<'_, B> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let end = self
            .position
            .checked_add(buf.len())
            .ok_or_else(|| io::Error::new(io::ErrorKind::WriteZero, "position overflow"))?;
        if end > self.length {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                format!(
                    "write would overflow buffer: position={} len={} capacity={}",
                    self.position,
                    buf.len(),
                    self.length
                ),
            ));
        }
        self.buffer.put_bytes(self.offset + self.position, buf);
        self.position = end;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Expandable `std::io::Write` adapter requiring `buffer.is_expandable() == true`.
pub struct ExpandableDirectBufferOutputStream<'a, B: MutableDirectBuffer + ?Sized> {
    buffer: &'a mut B,
    offset: usize,
    position: usize,
}

impl<'a, B: MutableDirectBuffer + ?Sized> ExpandableDirectBufferOutputStream<'a, B> {
    pub fn new(buffer: &'a mut B) -> Result<Self, AgronaError> {
        Self::with_offset(buffer, 0)
    }

    pub fn with_offset(buffer: &'a mut B, offset: usize) -> Result<Self, AgronaError> {
        if !buffer.is_expandable() {
            return Err(AgronaError::InvalidState(
                "buffer must be expandable".to_string(),
            ));
        }
        Ok(Self {
            buffer,
            offset,
            position: 0,
        })
    }

    #[inline]
    pub fn position(&self) -> usize {
        self.position
    }

    #[inline]
    pub fn offset(&self) -> usize {
        self.offset
    }

    #[inline]
    pub fn buffer(&self) -> &B {
        self.buffer
    }

    #[inline]
    pub fn buffer_mut(&mut self) -> &mut B {
        self.buffer
    }
}

impl<B: MutableDirectBuffer + ?Sized> Write for ExpandableDirectBufferOutputStream<'_, B> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let abs_pos = self.offset.checked_add(self.position).ok_or_else(|| {
            io::Error::new(io::ErrorKind::WriteZero, "offset + position overflow")
        })?;
        let next_pos = self
            .position
            .checked_add(buf.len())
            .ok_or_else(|| io::Error::new(io::ErrorKind::WriteZero, "position overflow"))?;
        if abs_pos.checked_add(buf.len()).is_none() {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "write end overflow",
            ));
        }
        self.buffer.put_bytes(abs_pos, buf);
        self.position = next_pos;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
