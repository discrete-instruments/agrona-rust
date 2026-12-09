use alloc::string::String;

use crate::buffer::{check_bounds, DirectBuffer};

const HEX_CHARS: &[u8; 16] = b"0123456789abcdef";

/// Hexadecimal dump utilities matching `org.agrona.PrintBufferUtil` (Netty-style pretty hex dump).
pub struct PrintBufferUtil;

impl PrintBufferUtil {
    #[inline]
    pub fn byte_to_hex_string_padded(value: u8) -> String {
        let mut s = String::with_capacity(2);
        s.push(HEX_CHARS[(value >> 4) as usize] as char);
        s.push(HEX_CHARS[(value & 0x0F) as usize] as char);
        s
    }

    pub fn hex_dump(buffer: &dyn DirectBuffer) -> String {
        Self::hex_dump_range(buffer, 0, buffer.capacity())
    }

    pub fn hex_dump_range(buffer: &dyn DirectBuffer, from_index: usize, length: usize) -> String {
        check_bounds(from_index, length, buffer.capacity());
        if length == 0 {
            return String::new();
        }
        // SAFETY: bounds checked above.
        let src = unsafe { core::slice::from_raw_parts(buffer.as_ptr().add(from_index), length) };
        let mut out = String::with_capacity(length.saturating_mul(2));
        Self::append_hex_slice(&mut out, src);
        out
    }

    pub fn hex_dump_bytes(bytes: &[u8]) -> String {
        Self::hex_dump_bytes_range(bytes, 0, bytes.len())
    }

    pub fn hex_dump_bytes_range(bytes: &[u8], from_index: usize, length: usize) -> String {
        check_bounds(from_index, length, bytes.len());
        if length == 0 {
            return String::new();
        }
        let mut out = String::with_capacity(length.saturating_mul(2));
        Self::append_hex_slice(&mut out, &bytes[from_index..from_index + length]);
        out
    }

    pub fn append_hex_dump(builder: &mut String, buffer: &dyn DirectBuffer) {
        Self::append_hex_dump_range(builder, buffer, 0, buffer.capacity());
    }

    pub fn append_hex_dump_range(
        builder: &mut String,
        buffer: &dyn DirectBuffer,
        from_index: usize,
        length: usize,
    ) {
        check_bounds(from_index, length, buffer.capacity());
        if length == 0 {
            return;
        }
        // SAFETY: bounds checked above.
        let src = unsafe { core::slice::from_raw_parts(buffer.as_ptr().add(from_index), length) };
        Self::append_hex_slice(builder, src);
    }

    pub fn append_hex_dump_bytes(builder: &mut String, bytes: &[u8]) {
        Self::append_hex_dump_bytes_range(builder, bytes, 0, bytes.len());
    }

    pub fn append_hex_dump_bytes_range(
        builder: &mut String,
        bytes: &[u8],
        from_index: usize,
        length: usize,
    ) {
        check_bounds(from_index, length, bytes.len());
        if length == 0 {
            return;
        }
        Self::append_hex_slice(builder, &bytes[from_index..from_index + length]);
    }

    fn append_hex_slice(builder: &mut String, src: &[u8]) {
        builder.reserve(src.len().saturating_mul(2));
        let mut stack = [0u8; 64];
        for chunk in src.chunks(32) {
            for (i, &b) in chunk.iter().enumerate() {
                stack[i * 2] = HEX_CHARS[(b >> 4) as usize];
                stack[i * 2 + 1] = HEX_CHARS[(b & 0x0F) as usize];
            }
            // SAFETY: `HEX_CHARS` contains pure ASCII.
            builder.push_str(unsafe { core::str::from_utf8_unchecked(&stack[..chunk.len() * 2]) });
        }
    }

    pub fn pretty_hex_dump(buffer: &dyn DirectBuffer) -> String {
        Self::pretty_hex_dump_range(buffer, 0, buffer.capacity())
    }

    pub fn pretty_hex_dump_range(
        buffer: &dyn DirectBuffer,
        offset: usize,
        length: usize,
    ) -> String {
        check_bounds(offset, length, buffer.capacity());
        if length == 0 {
            return String::new();
        }
        let mut out =
            String::with_capacity(length.div_ceil(16).saturating_add(4).saturating_mul(80));
        Self::append_pretty_hex_dump_range(&mut out, buffer, offset, length);
        out
    }

    pub fn append_pretty_hex_dump(builder: &mut String, buffer: &dyn DirectBuffer) {
        Self::append_pretty_hex_dump_range(builder, buffer, 0, buffer.capacity());
    }

    pub fn append_pretty_hex_dump_range(
        builder: &mut String,
        buffer: &dyn DirectBuffer,
        offset: usize,
        length: usize,
    ) {
        check_bounds(offset, length, buffer.capacity());
        if length == 0 {
            return;
        }

        // SAFETY: bounds checked above.
        let slice = unsafe { core::slice::from_raw_parts(buffer.as_ptr().add(offset), length) };
        let newline = if cfg!(windows) { "\r\n" } else { "\n" };
        let rows = length.div_ceil(16);
        builder.reserve(rows.saturating_add(4).saturating_mul(80));

        builder.push_str("         +-------------------------------------------------+");
        builder.push_str(newline);
        builder.push_str("         |  0  1  2  3  4  5  6  7  8  9  a  b  c  d  e  f |");
        builder.push_str(newline);
        builder.push_str(
            "+--------+-------------------------------------------------+----------------+",
        );

        let full_rows = length >> 4;
        let remainder = length & 15;

        for row in 0..full_rows {
            let row_off = row << 4;
            let addr = if row < 4096 {
                row_off as u32
            } else {
                (row_off + offset) as u32
            };
            Self::push_pretty_row(builder, newline, addr, &slice[row_off..row_off + 16]);
        }

        if remainder != 0 {
            let tail_off = full_rows << 4;
            let addr = if full_rows < 4096 {
                tail_off as u32
            } else {
                (tail_off + offset) as u32
            };
            Self::push_pretty_row(builder, newline, addr, &slice[tail_off..]);
        }

        builder.push_str(newline);
        builder.push_str(
            "+--------+-------------------------------------------------+----------------+",
        );
    }

    #[inline]
    fn push_pretty_row(builder: &mut String, newline: &str, addr: u32, row_bytes: &[u8]) {
        // Exact row layout: `|00000000| xx ... xx |................|` = 1 + 8 + 2 + 47 + 2 + 16 + 1 = 77 bytes.
        let mut line = [b' '; 77];
        line[0] = b'|';
        for i in 0..8 {
            line[1 + i] = HEX_CHARS[((addr >> (28 - i * 4)) & 0x0F) as usize];
        }
        line[9] = b'|';
        for (col, &b) in row_bytes.iter().enumerate() {
            let pos = 10 + col * 3;
            line[pos] = b' ';
            line[pos + 1] = HEX_CHARS[(b >> 4) as usize];
            line[pos + 2] = HEX_CHARS[(b & 0x0F) as usize];
        }
        line[58] = b' ';
        line[59] = b'|';
        for (col, &b) in row_bytes.iter().enumerate() {
            line[60 + col] = if b <= 0x1F || b >= 0x7F { b'.' } else { b };
        }
        line[76] = b'|';

        builder.push_str(newline);
        // SAFETY: `line` is pure ASCII.
        builder.push_str(unsafe { core::str::from_utf8_unchecked(&line) });
    }
}
