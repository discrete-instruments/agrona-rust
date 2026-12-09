use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
#[cfg(feature = "std")]
use core::cell::Cell;
#[cfg(feature = "std")]
use std::collections::hash_map::RandomState;
#[cfg(feature = "std")]
use std::hash::{BuildHasher, Hasher};

use crate::error::AgronaError;

pub const SIZE_OF_BYTE: usize = 1;
pub const SIZE_OF_BOOLEAN: usize = 1;
pub const SIZE_OF_CHAR: usize = 2;
pub const SIZE_OF_SHORT: usize = 2;
pub const SIZE_OF_INT: usize = 4;
pub const SIZE_OF_FLOAT: usize = 4;
pub const SIZE_OF_LONG: usize = 8;
pub const SIZE_OF_DOUBLE: usize = 8;
pub const CACHE_LINE_LENGTH: usize = 64;

const HEX_DIGIT_TABLE: &[u8; 16] = b"0123456789abcdef";

const FROM_HEX_DIGIT_TABLE: [u8; 256] = {
    let mut table = [0xFFu8; 256];
    table[b'0' as usize] = 0x00;
    table[b'1' as usize] = 0x01;
    table[b'2' as usize] = 0x02;
    table[b'3' as usize] = 0x03;
    table[b'4' as usize] = 0x04;
    table[b'5' as usize] = 0x05;
    table[b'6' as usize] = 0x06;
    table[b'7' as usize] = 0x07;
    table[b'8' as usize] = 0x08;
    table[b'9' as usize] = 0x09;
    table[b'a' as usize] = 0x0a;
    table[b'b' as usize] = 0x0b;
    table[b'c' as usize] = 0x0c;
    table[b'd' as usize] = 0x0d;
    table[b'e' as usize] = 0x0e;
    table[b'f' as usize] = 0x0f;
    table[b'A' as usize] = 0x0a;
    table[b'B' as usize] = 0x0b;
    table[b'C' as usize] = 0x0c;
    table[b'D' as usize] = 0x0d;
    table[b'E' as usize] = 0x0e;
    table[b'F' as usize] = 0x0f;
    table
};

/// Fast bit manipulation and hex utilities matching `org.agrona.BitUtil`.
pub struct BitUtil;

impl BitUtil {
    pub const SIZE_OF_BYTE: usize = SIZE_OF_BYTE;
    pub const SIZE_OF_BOOLEAN: usize = SIZE_OF_BOOLEAN;
    pub const SIZE_OF_CHAR: usize = SIZE_OF_CHAR;
    pub const SIZE_OF_SHORT: usize = SIZE_OF_SHORT;
    pub const SIZE_OF_INT: usize = SIZE_OF_INT;
    pub const SIZE_OF_FLOAT: usize = SIZE_OF_FLOAT;
    pub const SIZE_OF_LONG: usize = SIZE_OF_LONG;
    pub const SIZE_OF_DOUBLE: usize = SIZE_OF_DOUBLE;
    pub const CACHE_LINE_LENGTH: usize = CACHE_LINE_LENGTH;

    /// Finds the next positive power of two for a signed 32-bit integer, preserving Java Agrona's
    /// exact bit-level behavior (including returning `1` for `<= 0` except `i32::MIN`, and
    /// returning `i32::MIN` for `value > (1 << 30)` or `i32::MIN`).
    #[inline]
    pub const fn find_next_positive_power_of_two_i32(value: i32) -> i32 {
        let shift = 32 - value.wrapping_sub(1).leading_zeros();
        1i32.wrapping_shl(shift)
    }

    /// Finds the next positive power of two for a signed 64-bit integer, preserving Java Agrona's
    /// exact bit-level behavior.
    #[inline]
    pub const fn find_next_positive_power_of_two_i64(value: i64) -> i64 {
        let shift = 64 - value.wrapping_sub(1).leading_zeros();
        1i64.wrapping_shl(shift)
    }

    /// Checked next power of two for `usize` capacities (returns `None` on overflow).
    #[inline]
    pub const fn find_next_positive_power_of_two_usize(value: usize) -> Option<usize> {
        if value <= 1 {
            Some(1)
        } else {
            value.checked_next_power_of_two()
        }
    }

    #[inline]
    pub const fn align_i32(value: i32, alignment: i32) -> i32 {
        let mask = alignment.wrapping_sub(1);
        value.wrapping_add(mask) & !mask
    }

    #[inline]
    pub const fn align_i64(value: i64, alignment: i64) -> i64 {
        let mask = alignment.wrapping_sub(1);
        value.wrapping_add(mask) & !mask
    }

    #[inline]
    pub const fn align_usize(value: usize, alignment: usize) -> usize {
        debug_assert!(alignment.is_power_of_two());
        let mask = alignment.wrapping_sub(1);
        value.wrapping_add(mask) & !mask
    }

    #[inline]
    pub const fn is_even_i32(value: i32) -> bool {
        (value & 1) == 0
    }

    #[inline]
    pub const fn is_even_i64(value: i64) -> bool {
        (value & 1) == 0
    }

    #[inline]
    pub const fn is_even_usize(value: usize) -> bool {
        (value & 1) == 0
    }

    #[inline]
    pub const fn is_power_of_two_i32(value: i32) -> bool {
        value > 0 && ((value & (!value).wrapping_add(1)) == value)
    }

    #[inline]
    pub const fn is_power_of_two_i64(value: i64) -> bool {
        value > 0 && ((value & (!value).wrapping_add(1)) == value)
    }

    #[inline]
    pub const fn is_power_of_two_usize(value: usize) -> bool {
        value.is_power_of_two()
    }

    #[inline]
    pub const fn next(current: usize, max: usize) -> usize {
        let n = current.wrapping_add(1);
        if n >= max {
            0
        } else {
            n
        }
    }

    #[inline]
    pub const fn previous(current: usize, max: usize) -> usize {
        if current == 0 {
            max.saturating_sub(1)
        } else {
            current - 1
        }
    }

    #[inline]
    pub fn calculate_shift_for_scale(scale: usize) -> Result<u32, AgronaError> {
        match scale {
            4 => Ok(2),
            8 => Ok(3),
            _ => Err(AgronaError::InvalidArgument(format!(
                "unknown pointer size: {scale}"
            ))),
        }
    }

    #[inline]
    pub fn is_aligned(address: usize, alignment: usize) -> Result<bool, AgronaError> {
        if !Self::is_power_of_two_usize(alignment) {
            return Err(AgronaError::InvalidArgument(format!(
                "alignment must be a power of 2: alignment={alignment}"
            )));
        }
        Ok((address & (alignment - 1)) == 0)
    }

    pub fn to_hex(buffer: &[u8]) -> String {
        Self::to_hex_range(buffer, 0, buffer.len())
    }

    pub fn to_hex_range(buffer: &[u8], offset: usize, length: usize) -> String {
        let bytes = Self::to_hex_bytes_range(buffer, offset, length);
        // SAFETY: HEX_DIGIT_TABLE only contains ASCII bytes.
        unsafe { String::from_utf8_unchecked(bytes) }
    }

    pub fn to_hex_bytes(buffer: &[u8]) -> Vec<u8> {
        Self::to_hex_bytes_range(buffer, 0, buffer.len())
    }

    pub fn to_hex_bytes_range(buffer: &[u8], offset: usize, length: usize) -> Vec<u8> {
        let end = offset.checked_add(length).expect("hex range overflow");
        let slice = &buffer[offset..end];
        let out_len = length.checked_shl(1).expect("hex output length overflow");
        let mut output = Vec::with_capacity(out_len);
        // SAFETY: `output` has spare capacity for `out_len` bytes and every byte is written below.
        unsafe {
            let mut dst = output.as_mut_ptr();
            for &b in slice {
                *dst = HEX_DIGIT_TABLE[(b >> 4) as usize];
                *dst.add(1) = HEX_DIGIT_TABLE[(b & 0x0F) as usize];
                dst = dst.add(2);
            }
            output.set_len(out_len);
        }
        output
    }

    pub fn to_hex_str_range(s: &str, offset: usize, length: usize) -> Vec<u8> {
        let est_chars = length.min(s.len());
        let mut output = Vec::with_capacity(est_chars.saturating_mul(2));
        for ch in s.chars().skip(offset).take(length) {
            let b = ch as u8;
            output.push(HEX_DIGIT_TABLE[(b >> 4) as usize]);
            output.push(HEX_DIGIT_TABLE[(b & 0x0F) as usize]);
        }
        output
    }

    pub fn from_hex_bytes(buffer: &[u8]) -> Vec<u8> {
        let len = buffer.len();
        let mut output = Vec::with_capacity(len >> 1);
        for pair in buffer.chunks_exact(2) {
            let hi = FROM_HEX_DIGIT_TABLE[pair[0] as usize];
            let lo = FROM_HEX_DIGIT_TABLE[pair[1] as usize];
            assert!(hi != 0xFF && lo != 0xFF, "invalid hex byte");
            output.push((hi << 4) | lo);
        }
        output
    }

    pub fn from_hex(hex: &str) -> Result<Vec<u8>, AgronaError> {
        let bytes = hex.as_bytes();
        let len = bytes.len();
        if !Self::is_even_usize(len) {
            return Err(AgronaError::InvalidArgument(format!(
                "odd length hex string: len={len}"
            )));
        }
        let mut output = Vec::with_capacity(len >> 1);
        for (idx, pair) in bytes.chunks_exact(2).enumerate() {
            let hi = FROM_HEX_DIGIT_TABLE[pair[0] as usize];
            if hi == 0xFF {
                return Err(AgronaError::InvalidArgument(format!(
                    "invalid hex string at index {}",
                    idx * 2
                )));
            }
            let lo = FROM_HEX_DIGIT_TABLE[pair[1] as usize];
            if lo == 0xFF {
                return Err(AgronaError::InvalidArgument(format!(
                    "invalid hex string at index {}",
                    idx * 2 + 1
                )));
            }
            output.push((hi << 4) | lo);
        }
        Ok(output)
    }

    /// Generates a fast randomised 32-bit signed ID without external dependencies.
    #[cfg(feature = "std")]
    pub fn generate_randomised_id() -> i32 {
        thread_local! {
            static STATE: Cell<u64> = Cell::new({
                let rs = RandomState::new();
                let mut h = rs.build_hasher();
                h.write_u64(0x9E37_79B9_7F4A_7C15);
                h.finish() | 1
            });
        }
        STATE.with(|s| {
            let mut z = s.get().wrapping_add(0x9E37_79B9_7F4A_7C15);
            s.set(z);
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^= z >> 31;
            z as i32
        })
    }
}
