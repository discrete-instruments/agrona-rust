use core::fmt::Write as _;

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
        if length == 0 {
            return String::new();
        }
        let mut out = String::with_capacity(length * 2);
        Self::append_hex_dump_range(&mut out, buffer, from_index, length);
        out
    }

    pub fn hex_dump_bytes(bytes: &[u8]) -> String {
        Self::hex_dump_bytes_range(bytes, 0, bytes.len())
    }

    pub fn hex_dump_bytes_range(bytes: &[u8], from_index: usize, length: usize) -> String {
        if length == 0 {
            return String::new();
        }
        let mut out = String::with_capacity(length * 2);
        Self::append_hex_dump_bytes_range(&mut out, bytes, from_index, length);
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
        if length == 0 {
            return;
        }
        check_bounds(from_index, length, buffer.capacity());
        builder.reserve(length * 2);
        for i in from_index..from_index + length {
            let b = buffer.get_u8(i);
            builder.push(HEX_CHARS[(b >> 4) as usize] as char);
            builder.push(HEX_CHARS[(b & 0x0F) as usize] as char);
        }
    }

    pub fn append_hex_dump_bytes_range(
        builder: &mut String,
        bytes: &[u8],
        from_index: usize,
        length: usize,
    ) {
        if length == 0 {
            return;
        }
        check_bounds(from_index, length, bytes.len());
        builder.reserve(length * 2);
        for &b in &bytes[from_index..from_index + length] {
            builder.push(HEX_CHARS[(b >> 4) as usize] as char);
            builder.push(HEX_CHARS[(b & 0x0F) as usize] as char);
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
        if length == 0 {
            return String::new();
        }
        let mut out = String::with_capacity((((length + 15) >> 4) + 4) * 80);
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

        let newline = if cfg!(windows) { "\r\n" } else { "\n" };
        let rows = (length + 15) >> 4;
        builder.reserve((rows + 4) * 80);

        builder.push_str("         +-------------------------------------------------+");
        builder.push_str(newline);
        builder.push_str("         |  0  1  2  3  4  5  6  7  8  9  a  b  c  d  e  f |");
        builder.push_str(newline);
        builder.push_str("+--------+-------------------------------------------------+----------------+");

        let full_rows = length >> 4;
        let remainder = length & 15;

        for row in 0..full_rows {
            let row_start_index = (row << 4) + offset;
            Self::append_row_prefix(builder, newline, row, row_start_index);
            for col in 0..16 {
                let b = buffer.get_u8(row_start_index + col);
                builder.push(' ');
                builder.push(HEX_CHARS[(b >> 4) as usize] as char);
                builder.push(HEX_CHARS[(b & 0x0F) as usize] as char);
            }
            builder.push_str(" |");
            for col in 0..16 {
                let b = buffer.get_u8(row_start_index + col);
                builder.push(if b <= 0x1F || b >= 0x7F { '.' } else { b as char });
            }
            builder.push('|');
        }

        if remainder != 0 {
            let tail_start = (full_rows << 4) + offset;
            Self::append_row_prefix(builder, newline, full_rows, tail_start);
            for col in 0..remainder {
                let b = buffer.get_u8(tail_start + col);
                builder.push(' ');
                builder.push(HEX_CHARS[(b >> 4) as usize] as char);
                builder.push(HEX_CHARS[(b & 0x0F) as usize] as char);
            }
            for _ in remainder..16 {
                builder.push_str("   ");
            }
            builder.push_str(" |");
            for col in 0..remainder {
                let b = buffer.get_u8(tail_start + col);
                builder.push(if b <= 0x1F || b >= 0x7F { '.' } else { b as char });
            }
            for _ in remainder..16 {
                builder.push(' ');
            }
            builder.push('|');
        }

        builder.push_str(newline);
        builder.push_str("+--------+-------------------------------------------------+----------------+");
    }

    #[inline]
    fn append_row_prefix(
        builder: &mut String,
        newline: &str,
        row: usize,
        row_start_index: usize,
    ) {
        builder.push_str(newline);
        builder.push('|');
        if row < 4096 {
            let _ = write!(builder, "{:08x}", row << 4);
        } else {
            let _ = write!(builder, "{:08x}", row_start_index as u32);
        }
        builder.push('|');
    }
}
