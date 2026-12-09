use alloc::{format, string::String};

use crate::error::AsciiNumberFormatError;

pub const INT_MAX_DIGITS: usize = 10;
pub const LONG_MAX_DIGITS: usize = 19;
pub const INTEGER_ABSOLUTE_MIN_VALUE: u64 = 2_147_483_648;

pub const MIN_INTEGER_VALUE: &[u8] = b"-2147483648";
pub const MAX_INTEGER_VALUE: &[u8] = b"2147483647";
pub const MIN_LONG_VALUE: &[u8] = b"-9223372036854775808";
pub const MAX_LONG_VALUE: &[u8] = b"9223372036854775807";

pub const MINUS_SIGN: u8 = b'-';
pub const ZERO: u8 = b'0';

pub const ASCII_DIGITS: [u8; 200] = *b"\
00010203040506070809\
10111213141516171819\
20212223242526272829\
30313233343536373839\
40414243444546474849\
50515253545556575859\
60616263646566676869\
70717273747576777879\
80818283848586878889\
90919293949596979899";

pub const LONG_MAX_VALUE_DIGITS: [i32; 3] = [92233720, 36854775, 807];
pub const LONG_MIN_VALUE_DIGITS: [i32; 3] = [92233720, 36854775, 808];

pub const INT_POW_10: [i32; 10] = [
    1,
    10,
    100,
    1_000,
    10_000,
    100_000,
    1_000_000,
    10_000_000,
    100_000_000,
    1_000_000_000,
];

pub const LONG_POW_10: [i64; 19] = [
    1,
    10,
    100,
    1_000,
    10_000,
    100_000,
    1_000_000,
    10_000_000,
    100_000_000,
    1_000_000_000,
    10_000_000_000,
    100_000_000_000,
    1_000_000_000_000,
    10_000_000_000_000,
    100_000_000_000_000,
    1_000_000_000_000_000,
    10_000_000_000_000_000,
    100_000_000_000_000_000,
    1_000_000_000_000_000_000,
];

const INT_DIGITS: [u64; 32] = {
    let mut table = [0u64; 32];
    table[0] = 1u64 << 32;
    let mut i = 2usize;
    while i <= 32 {
        let smallest = 1u64 << (i - 1);
        let mut smallest_log10 = 1usize;
        while smallest_log10 < 10 && (LONG_POW_10[smallest_log10] as u64) < smallest {
            smallest_log10 += 1;
        }
        if i < 31 {
            table[i - 1] = (1u64 << 32) - (LONG_POW_10[smallest_log10] as u64)
                + ((smallest_log10 as u64) << 32);
        } else {
            table[i - 1] = (smallest_log10 as u64) << 32;
        }
        i += 1;
    }
    table
};

const LONG_DIGITS: [u64; 64] = {
    let mut table = [0u64; 64];
    table[0] = 1u64 << 52;
    let ten_to_nineteen: u128 = 10_000_000_000_000_000_000;
    let mut i = 1usize;
    while i < 64 {
        let upper = ((i * 1_262_611) >> 22) + 1;
        let correction = if upper < LONG_MAX_DIGITS {
            (LONG_POW_10[upper] as u64) >> (i >> 2)
        } else {
            (ten_to_nineteen >> (i >> 2)) as u64
        };
        table[i] = ((upper as u64 + 1) << 52) - correction;
        i += 1;
    }
    table
};

/// Fast digit count utilities and SWAR ASCII integer codecs matching `org.agrona.AsciiEncoding`.
pub struct AsciiEncoding;

impl AsciiEncoding {
    pub const INT_MAX_DIGITS: usize = INT_MAX_DIGITS;
    pub const LONG_MAX_DIGITS: usize = LONG_MAX_DIGITS;
    pub const INTEGER_ABSOLUTE_MIN_VALUE: u64 = INTEGER_ABSOLUTE_MIN_VALUE;
    pub const MIN_INTEGER_VALUE: &'static [u8] = MIN_INTEGER_VALUE;
    pub const MAX_INTEGER_VALUE: &'static [u8] = MAX_INTEGER_VALUE;
    pub const MIN_LONG_VALUE: &'static [u8] = MIN_LONG_VALUE;
    pub const MAX_LONG_VALUE: &'static [u8] = MAX_LONG_VALUE;
    pub const MINUS_SIGN: u8 = MINUS_SIGN;
    pub const ZERO: u8 = ZERO;
    pub const ASCII_DIGITS: &'static [u8; 200] = &ASCII_DIGITS;
    pub const LONG_MAX_VALUE_DIGITS: [i32; 3] = LONG_MAX_VALUE_DIGITS;
    pub const LONG_MIN_VALUE_DIGITS: [i32; 3] = LONG_MIN_VALUE_DIGITS;
    pub const INT_POW_10: [i32; 10] = INT_POW_10;
    pub const LONG_POW_10: [i64; 19] = LONG_POW_10;

    /// Counts decimal digits in a non-negative `u32` (returns `1` for `0`).
    #[inline]
    pub fn digit_count_u32(value: u32) -> usize {
        let idx = (31 - (value | 1).leading_zeros()) as usize;
        ((value as u64 + INT_DIGITS[idx]) >> 32) as usize
    }

    /// Counts decimal digits in a non-negative `i32` (returns `1` for `0`).
    #[inline]
    pub fn digit_count_i32(value: i32) -> usize {
        debug_assert!(value >= 0);
        Self::digit_count_u32(value as u32)
    }

    /// Counts decimal digits in a `u64` (returns `1` for `0`).
    #[inline]
    pub fn digit_count_u64(value: u64) -> usize {
        let floor_log2 = (63 ^ (value | 1).leading_zeros()) as usize;
        ((LONG_DIGITS[floor_log2].wrapping_add(value >> (floor_log2 >> 2))) >> 52) as usize
    }

    /// Counts decimal digits in a non-negative `i64` (returns `1` for `0`).
    #[inline]
    pub fn digit_count_i64(value: i64) -> usize {
        debug_assert!(value >= 0);
        Self::digit_count_u64(value as u64)
    }

    #[inline(always)]
    pub const fn is_digit(value: u8) -> bool {
        value >= 0x30 && value <= 0x39
    }

    #[inline(always)]
    pub const fn is_digit_char(value: char) -> bool {
        value.is_ascii_digit()
    }

    #[inline]
    pub fn get_digit(index: usize, value: u8) -> Result<i32, AsciiNumberFormatError> {
        if !Self::is_digit(value) {
            return Err(AsciiNumberFormatError::new(format!(
                "'{}' is not a valid digit @ {index}",
                value as char
            )));
        }
        Ok((value - 0x30) as i32)
    }

    #[inline]
    pub fn get_digit_char(index: usize, value: char) -> Result<i32, AsciiNumberFormatError> {
        if !Self::is_digit_char(value) {
            return Err(AsciiNumberFormatError::new(format!(
                "'{value}' is not a valid digit @ {index}"
            )));
        }
        Ok((value as u32 - 0x30) as i32)
    }

    /// SWAR check for 4 ASCII digits packed in a `u32`.
    #[inline(always)]
    pub const fn is_four_digits_ascii(value: u32) -> bool {
        ((value.wrapping_add(0x4646_4646) | value.wrapping_sub(0x3030_3030)) & 0x8080_8080) == 0
    }

    /// Parses 4 little-endian ASCII digits into `0..=9999`.
    #[inline(always)]
    pub const fn parse_four_digits_le(bytes: u32) -> u32 {
        let mut val = bytes & 0x0F0F_0F0F;
        val = val.wrapping_mul(10).wrapping_add(val >> 8);
        (val & 0x00FF_00FF).wrapping_mul(6_553_601) >> 16
    }

    /// SWAR check for 8 ASCII digits packed in a `u64`.
    #[inline(always)]
    pub const fn is_eight_digits_ascii(value: u64) -> bool {
        ((value.wrapping_add(0x4646_4646_4646_4646) | value.wrapping_sub(0x3030_3030_3030_3030))
            & 0x8080_8080_8080_8080)
            == 0
    }

    /// Parses 8 little-endian ASCII digits into `0..=99_999_999`.
    #[inline(always)]
    pub const fn parse_eight_digits_le(bytes: u64) -> u32 {
        let mut val = bytes.wrapping_sub(0x3030_3030_3030_3030);
        val = val.wrapping_mul(10).wrapping_add(val >> 8);
        val = ((val & 0x0000_00FF_0000_00FF)
            .wrapping_mul(0x000F_4240_0000_0064)
            .wrapping_add(
                ((val >> 16) & 0x0000_00FF_0000_00FF).wrapping_mul(0x0000_2710_0000_0001),
            ))
            >> 32;
        val as u32
    }

    #[inline(always)]
    fn read_four_le(bytes: &[u8], i: usize) -> u32 {
        // SAFETY: caller ensures i + 4 <= bytes.len().
        let v = unsafe { core::ptr::read_unaligned(bytes.as_ptr().add(i) as *const u32) };
        u32::from_le(v)
    }

    #[inline(always)]
    fn read_eight_le(bytes: &[u8], i: usize) -> u64 {
        // SAFETY: caller ensures i + 8 <= bytes.len().
        let v = unsafe { core::ptr::read_unaligned(bytes.as_ptr().add(i) as *const u64) };
        u64::from_le(v)
    }

    #[cold]
    #[inline(never)]
    fn err_parse_int(bytes: &[u8]) -> AsciiNumberFormatError {
        AsciiNumberFormatError::new(format!(
            "error parsing int: {}",
            String::from_utf8_lossy(bytes)
        ))
    }

    #[cold]
    #[inline(never)]
    fn err_int_overflow(bytes: &[u8]) -> AsciiNumberFormatError {
        AsciiNumberFormatError::new(format!(
            "int overflow parsing: {}",
            String::from_utf8_lossy(bytes)
        ))
    }

    #[cold]
    #[inline(never)]
    fn err_parse_long(bytes: &[u8]) -> AsciiNumberFormatError {
        AsciiNumberFormatError::new(format!(
            "error parsing long: {}",
            String::from_utf8_lossy(bytes)
        ))
    }

    #[cold]
    #[inline(never)]
    fn err_long_overflow(bytes: &[u8]) -> AsciiNumberFormatError {
        AsciiNumberFormatError::new(format!(
            "long overflow parsing: {}",
            String::from_utf8_lossy(bytes)
        ))
    }

    #[inline]
    fn skip_leading_zeros(bytes: &[u8], mut i: usize) -> usize {
        let end = bytes.len();
        while i + 1 < end && bytes[i] == b'0' {
            i += 1;
        }
        i
    }

    /// Parses an ASCII-encoded signed 32-bit integer from `bytes`.
    #[inline]
    pub fn parse_int_ascii(bytes: &[u8]) -> Result<i32, AsciiNumberFormatError> {
        if bytes.len() == 1 {
            let b = bytes[0];
            if Self::is_digit(b) {
                return Ok((b - 0x30) as i32);
            }
            return Err(Self::err_parse_int(bytes));
        }
        if bytes.is_empty() {
            return Err(AsciiNumberFormatError::new("empty string: length=0"));
        }

        let negative = bytes[0] == MINUS_SIGN;
        let i = if negative { 1 } else { 0 };

        if bytes.len() - i < INT_MAX_DIGITS {
            let tally = Self::parse_positive_int_ascii(bytes, i)?;
            Ok(if negative {
                tally.wrapping_neg()
            } else {
                tally
            })
        } else {
            let tally = Self::parse_positive_int_ascii_overflow_check(bytes, i)?;
            if tally > INTEGER_ABSOLUTE_MIN_VALUE
                || (tally == INTEGER_ABSOLUTE_MIN_VALUE && !negative)
            {
                return Err(Self::err_int_overflow(bytes));
            }
            Ok(if negative {
                (tally as i64).wrapping_neg() as i32
            } else {
                tally as i32
            })
        }
    }

    /// Parses a non-negative ASCII-encoded 32-bit integer (`0..=i32::MAX`).
    #[inline]
    pub fn parse_natural_int_ascii(bytes: &[u8]) -> Result<i32, AsciiNumberFormatError> {
        if bytes.len() == 1 {
            let b = bytes[0];
            if Self::is_digit(b) {
                return Ok((b - 0x30) as i32);
            }
            return Err(Self::err_parse_int(bytes));
        }
        if bytes.is_empty() {
            return Err(AsciiNumberFormatError::new("empty string: length=0"));
        }
        if bytes.len() < INT_MAX_DIGITS {
            Self::parse_positive_int_ascii(bytes, 0)
        } else {
            let tally = Self::parse_positive_int_ascii_overflow_check(bytes, 0)?;
            if tally >= INTEGER_ABSOLUTE_MIN_VALUE {
                return Err(Self::err_int_overflow(bytes));
            }
            Ok(tally as i32)
        }
    }

    /// Parses an ASCII-encoded signed 32-bit integer from `&str`.
    #[inline]
    pub fn parse_int_ascii_str(s: &str) -> Result<i32, AsciiNumberFormatError> {
        Self::parse_int_ascii(s.as_bytes())
    }

    /// Parses a non-negative ASCII-encoded 32-bit integer from `&str`.
    #[inline]
    pub fn parse_natural_int_ascii_str(s: &str) -> Result<i32, AsciiNumberFormatError> {
        Self::parse_natural_int_ascii(s.as_bytes())
    }

    /// Parses an ASCII-encoded signed 64-bit integer from `&str`.
    #[inline]
    pub fn parse_long_ascii_str(s: &str) -> Result<i64, AsciiNumberFormatError> {
        Self::parse_long_ascii(s.as_bytes())
    }

    /// Parses a non-negative ASCII-encoded 64-bit integer from `&str`.
    #[inline]
    pub fn parse_natural_long_ascii_str(s: &str) -> Result<i64, AsciiNumberFormatError> {
        Self::parse_natural_long_ascii(s.as_bytes())
    }

    #[inline]
    fn parse_positive_int_ascii(bytes: &[u8], start: usize) -> Result<i32, AsciiNumberFormatError> {
        let end = bytes.len();
        let mut i = start;
        let mut tally: i32 = 0;

        while end - i >= 4 {
            let quartet = Self::read_four_le(bytes, i);
            if !Self::is_four_digits_ascii(quartet) {
                break;
            }
            tally = tally * 10_000 + Self::parse_four_digits_le(quartet) as i32;
            i += 4;
        }

        while i < end {
            let b = bytes[i];
            if !Self::is_digit(b) {
                break;
            }
            tally = tally * 10 + (b - 0x30) as i32;
            i += 1;
        }

        if i != end {
            return Err(Self::err_parse_int(bytes));
        }

        Ok(tally)
    }

    fn parse_positive_int_ascii_overflow_check(
        bytes: &[u8],
        start: usize,
    ) -> Result<u64, AsciiNumberFormatError> {
        let end = bytes.len();
        if end - start > INT_MAX_DIGITS {
            return Self::parse_zero_padded_positive_int_ascii(bytes, start);
        }

        let mut i = start;
        let mut tally: u64 = 0;
        let octet = Self::read_eight_le(bytes, i);
        if Self::is_eight_digits_ascii(octet) {
            tally = Self::parse_eight_digits_le(octet) as u64;
            i += 8;

            while i < end {
                let b = bytes[i];
                if !Self::is_digit(b) {
                    break;
                }
                tally = tally * 10 + (b - 0x30) as u64;
                i += 1;
            }
        }

        if i != end {
            return Err(Self::err_parse_int(bytes));
        }

        Ok(tally)
    }

    fn parse_zero_padded_positive_int_ascii(
        bytes: &[u8],
        start: usize,
    ) -> Result<u64, AsciiNumberFormatError> {
        let digits_start = Self::skip_leading_zeros(bytes, start);
        let digits = bytes.len() - digits_start;
        if digits > INT_MAX_DIGITS {
            return Err(Self::err_int_overflow(bytes));
        }
        if digits < INT_MAX_DIGITS {
            return Self::parse_positive_int_ascii(bytes, digits_start).map(|v| v as u64);
        }
        Self::parse_positive_int_ascii_overflow_check(bytes, digits_start)
    }

    /// Parses an ASCII-encoded signed 64-bit integer from `bytes`.
    #[inline]
    pub fn parse_long_ascii(bytes: &[u8]) -> Result<i64, AsciiNumberFormatError> {
        if bytes.len() == 1 {
            let b = bytes[0];
            if Self::is_digit(b) {
                return Ok((b - 0x30) as i64);
            }
            return Err(Self::err_parse_long(bytes));
        }
        if bytes.is_empty() {
            return Err(AsciiNumberFormatError::new("empty string: length=0"));
        }

        let negative = bytes[0] == MINUS_SIGN;
        let i = if negative { 1 } else { 0 };

        if bytes.len() - i < LONG_MAX_DIGITS {
            let tally = Self::parse_positive_long_ascii(bytes, i)?;
            Ok(if negative {
                tally.wrapping_neg()
            } else {
                tally
            })
        } else if negative {
            let tally = Self::parse_long_ascii_overflow_check(bytes, &LONG_MIN_VALUE_DIGITS, i)?;
            Ok(tally.wrapping_neg())
        } else {
            Self::parse_long_ascii_overflow_check(bytes, &LONG_MAX_VALUE_DIGITS, i)
        }
    }

    /// Parses a non-negative ASCII-encoded 64-bit integer (`0..=i64::MAX`).
    #[inline]
    pub fn parse_natural_long_ascii(bytes: &[u8]) -> Result<i64, AsciiNumberFormatError> {
        if bytes.len() == 1 {
            let b = bytes[0];
            if Self::is_digit(b) {
                return Ok((b - 0x30) as i64);
            }
            return Err(Self::err_parse_long(bytes));
        }
        if bytes.is_empty() {
            return Err(AsciiNumberFormatError::new("empty string: length=0"));
        }
        if bytes.len() < LONG_MAX_DIGITS {
            Self::parse_positive_long_ascii(bytes, 0)
        } else {
            Self::parse_long_ascii_overflow_check(bytes, &LONG_MAX_VALUE_DIGITS, 0)
        }
    }

    #[inline]
    fn parse_positive_long_ascii(
        bytes: &[u8],
        start: usize,
    ) -> Result<i64, AsciiNumberFormatError> {
        let end = bytes.len();
        let mut i = start;
        let mut tally: i64 = 0;

        while end - i >= 8 {
            let octet = Self::read_eight_le(bytes, i);
            if !Self::is_eight_digits_ascii(octet) {
                break;
            }
            tally = tally * 100_000_000 + Self::parse_eight_digits_le(octet) as i64;
            i += 8;
        }

        while end - i >= 4 {
            let quartet = Self::read_four_le(bytes, i);
            if !Self::is_four_digits_ascii(quartet) {
                break;
            }
            tally = tally * 10_000 + Self::parse_four_digits_le(quartet) as i64;
            i += 4;
        }

        while i < end {
            let b = bytes[i];
            if !Self::is_digit(b) {
                break;
            }
            tally = tally * 10 + (b - 0x30) as i64;
            i += 1;
        }

        if i != end {
            return Err(Self::err_parse_long(bytes));
        }

        Ok(tally)
    }

    fn parse_long_ascii_overflow_check(
        bytes: &[u8],
        max_value: &[i32; 3],
        start: usize,
    ) -> Result<i64, AsciiNumberFormatError> {
        let end = bytes.len();
        if end - start > LONG_MAX_DIGITS {
            return Self::parse_zero_padded_long_ascii(bytes, max_value, start);
        }

        let mut i = start;
        let mut k = 0usize;
        let mut check_overflow = true;
        let mut tally: i64 = 0;

        while end - i >= 8 {
            let octet = Self::read_eight_le(bytes, i);
            if !Self::is_eight_digits_ascii(octet) {
                break;
            }
            let eight_digits = Self::parse_eight_digits_le(octet) as i32;
            if check_overflow {
                if eight_digits > max_value[k] {
                    return Err(Self::err_long_overflow(bytes));
                } else if eight_digits < max_value[k] {
                    check_overflow = false;
                }
                k += 1;
            }
            tally = tally * 100_000_000 + eight_digits as i64;
            i += 8;
        }

        let mut last_digits: i32 = 0;
        while i < end {
            let b = bytes[i];
            if !Self::is_digit(b) {
                break;
            }
            last_digits = last_digits * 10 + (b - 0x30) as i32;
            i += 1;
        }

        if i != end {
            return Err(Self::err_parse_long(bytes));
        } else if check_overflow && last_digits > max_value[k] {
            return Err(Self::err_long_overflow(bytes));
        }

        Ok(tally.wrapping_mul(1_000).wrapping_add(last_digits as i64))
    }

    fn parse_zero_padded_long_ascii(
        bytes: &[u8],
        max_value: &[i32; 3],
        start: usize,
    ) -> Result<i64, AsciiNumberFormatError> {
        let digits_start = Self::skip_leading_zeros(bytes, start);
        let digits = bytes.len() - digits_start;
        if digits > LONG_MAX_DIGITS {
            return Err(Self::err_long_overflow(bytes));
        }
        if digits < LONG_MAX_DIGITS {
            return Self::parse_positive_long_ascii(bytes, digits_start);
        }
        Self::parse_long_ascii_overflow_check(bytes, max_value, digits_start)
    }

    /// Writes `value` into `dst[..]` returning the number of ASCII bytes written.
    #[inline]
    pub fn write_int_ascii(dst: &mut [u8], value: i32) -> usize {
        if value == 0 {
            dst[0] = ZERO;
            return 1;
        }
        if value == i32::MIN {
            dst[..MIN_INTEGER_VALUE.len()].copy_from_slice(MIN_INTEGER_VALUE);
            return MIN_INTEGER_VALUE.len();
        }
        let (prefix_len, abs_val) = if value < 0 {
            dst[0] = MINUS_SIGN;
            (1, -value)
        } else {
            (0, value)
        };
        let digit_count = Self::digit_count_i32(abs_val);
        let total = prefix_len + digit_count;
        assert!(dst.len() >= total, "dst too small for integer");
        // SAFETY: `abs_val > 0` and `dst.len() >= prefix_len + digit_count`.
        unsafe {
            Self::write_positive_int_digits_unchecked(
                dst.as_mut_ptr().add(prefix_len),
                digit_count,
                abs_val,
            );
        }
        total
    }

    /// Writes a non-negative `i32` into `dst` and returns the byte count written.
    #[inline]
    pub fn write_natural_int_ascii(dst: &mut [u8], value: i32) -> usize {
        assert!(value >= 0, "natural value must be >= 0: {value}");
        if value == 0 {
            dst[0] = ZERO;
            return 1;
        }
        let digit_count = Self::digit_count_i32(value);
        assert!(dst.len() >= digit_count, "dst too small for integer");
        // SAFETY: `value > 0` and `dst.len() >= digit_count`.
        unsafe { Self::write_positive_int_digits_unchecked(dst.as_mut_ptr(), digit_count, value) };
        digit_count
    }

    /// Writes `value` into `dst`, which must be sized to `Self::digit_count_i32(value)`.
    #[inline]
    pub fn write_positive_int_digits(dst: &mut [u8], value: i32) {
        assert!(value > 0, "value must be > 0");
        let digit_count = Self::digit_count_i32(value);
        assert_eq!(dst.len(), digit_count, "dst length must equal digit_count");
        // SAFETY: `value > 0` and `dst.len() == digit_count`.
        unsafe { Self::write_positive_int_digits_unchecked(dst.as_mut_ptr(), digit_count, value) };
    }

    /// # Safety
    /// `value > 0` and `ptr` must be valid for writes of `digit_count == Self::digit_count_i32(value)` bytes.
    #[inline]
    pub(crate) unsafe fn write_positive_int_digits_unchecked(
        ptr: *mut u8,
        digit_count: usize,
        mut value: i32,
    ) {
        let mut i = digit_count;
        let digits_ptr = ASCII_DIGITS.as_ptr();
        while value >= 10_000 {
            let q = value / 10_000;
            let r = (value - q * 10_000) as usize;
            value = q;
            let r1 = (r / 100) << 1;
            let r2 = (r % 100) << 1;
            i -= 4;
            core::ptr::copy_nonoverlapping(digits_ptr.add(r1), ptr.add(i), 2);
            core::ptr::copy_nonoverlapping(digits_ptr.add(r2), ptr.add(i + 2), 2);
        }
        if value >= 100 {
            let q = value / 100;
            let r = ((value - q * 100) as usize) << 1;
            value = q;
            i -= 2;
            core::ptr::copy_nonoverlapping(digits_ptr.add(r), ptr.add(i), 2);
        }
        if value >= 10 {
            let r = (value as usize) << 1;
            core::ptr::copy_nonoverlapping(digits_ptr.add(r), ptr, 2);
        } else {
            *ptr = ZERO + value as u8;
        }
    }

    /// Writes `value` right-aligned and zero-padded to `dst.len()`.
    pub fn write_natural_padded_int_ascii(
        dst: &mut [u8],
        value: i32,
    ) -> Result<(), AsciiNumberFormatError> {
        if value < 0 {
            return Err(AsciiNumberFormatError::new(format!(
                "natural value must be >= 0: {value}"
            )));
        }
        let needed = if value == 0 {
            1
        } else {
            Self::digit_count_i32(value)
        };
        if dst.len() < needed {
            return Err(AsciiNumberFormatError::new(format!(
                "cannot write {value} into {} bytes",
                dst.len()
            )));
        }
        let pad = dst.len() - needed;
        dst[..pad].fill(ZERO);
        if value == 0 {
            dst[pad] = ZERO;
        } else {
            // SAFETY: `value > 0`, `pad + needed == dst.len()`.
            unsafe {
                Self::write_positive_int_digits_unchecked(dst.as_mut_ptr().add(pad), needed, value);
            }
        }
        Ok(())
    }

    /// Writes `value` ending at `end_exclusive` inside `buf` and returns the start offset.
    #[inline]
    pub fn write_natural_int_ascii_from_end(
        buf: &mut [u8],
        value: i32,
        end_exclusive: usize,
    ) -> usize {
        assert!(value >= 0, "natural value must be >= 0: {value}");
        assert!(end_exclusive <= buf.len(), "end_exclusive out of bounds");
        if value == 0 {
            let start = end_exclusive.checked_sub(1).expect("end_exclusive < 1");
            buf[start] = ZERO;
            return start;
        }
        let digit_count = Self::digit_count_i32(value);
        let start = end_exclusive
            .checked_sub(digit_count)
            .expect("end_exclusive < digit_count");
        // SAFETY: `value > 0` and `start..end_exclusive` is inside `buf` with len == `digit_count`.
        unsafe {
            Self::write_positive_int_digits_unchecked(
                buf.as_mut_ptr().add(start),
                digit_count,
                value,
            );
        }
        start
    }

    /// Writes `value` into `dst[..]` returning the number of ASCII bytes written.
    #[inline]
    pub fn write_long_ascii(dst: &mut [u8], value: i64) -> usize {
        if value == 0 {
            dst[0] = ZERO;
            return 1;
        }
        if value == i64::MIN {
            dst[..MIN_LONG_VALUE.len()].copy_from_slice(MIN_LONG_VALUE);
            return MIN_LONG_VALUE.len();
        }
        let (prefix_len, abs_val) = if value < 0 {
            dst[0] = MINUS_SIGN;
            (1, -value)
        } else {
            (0, value)
        };
        let digit_count = Self::digit_count_i64(abs_val);
        let total = prefix_len + digit_count;
        assert!(dst.len() >= total, "dst too small for long");
        // SAFETY: `abs_val > 0` and `dst.len() >= prefix_len + digit_count`.
        unsafe {
            Self::write_positive_long_digits_unchecked(
                dst.as_mut_ptr().add(prefix_len),
                digit_count,
                abs_val,
            );
        }
        total
    }

    /// Writes a positive `i64` into `dst` (which must have length `digit_count_i64(value)`).
    #[inline]
    pub fn write_positive_long_digits(dst: &mut [u8], value: i64) {
        assert!(value > 0, "value must be > 0");
        let digit_count = Self::digit_count_i64(value);
        assert_eq!(dst.len(), digit_count, "dst length must equal digit_count");
        // SAFETY: `value > 0` and `dst.len() == digit_count`.
        unsafe { Self::write_positive_long_digits_unchecked(dst.as_mut_ptr(), digit_count, value) };
    }

    /// # Safety
    /// `value > 0` and `ptr` must be valid for writes of `digit_count == Self::digit_count_i64(value)` bytes.
    #[inline]
    pub(crate) unsafe fn write_positive_long_digits_unchecked(
        ptr: *mut u8,
        digit_count: usize,
        mut value: i64,
    ) {
        let mut i = digit_count;
        let digits_ptr = ASCII_DIGITS.as_ptr();
        while value >= 100_000_000 {
            let q = value / 100_000_000;
            let r = (value - q * 100_000_000) as i32;
            value = q;

            let upper = (r / 10_000) as usize;
            let lower = (r as usize) - upper * 10_000;

            let u1 = (upper / 100) << 1;
            let u2 = (upper % 100) << 1;
            let l1 = (lower / 100) << 1;
            let l2 = (lower % 100) << 1;

            i -= 8;
            core::ptr::copy_nonoverlapping(digits_ptr.add(u1), ptr.add(i), 2);
            core::ptr::copy_nonoverlapping(digits_ptr.add(u2), ptr.add(i + 2), 2);
            core::ptr::copy_nonoverlapping(digits_ptr.add(l1), ptr.add(i + 4), 2);
            core::ptr::copy_nonoverlapping(digits_ptr.add(l2), ptr.add(i + 6), 2);
        }
        Self::write_positive_int_digits_unchecked(ptr, i, value as i32);
    }

    /// Writes a non-negative `i64` into `dst` and returns the byte count written.
    #[inline]
    pub fn write_natural_long_ascii(dst: &mut [u8], value: i64) -> usize {
        assert!(value >= 0, "natural value must be >= 0: {value}");
        if value == 0 {
            dst[0] = ZERO;
            return 1;
        }
        let digit_count = Self::digit_count_i64(value);
        assert!(dst.len() >= digit_count, "dst too small for long");
        // SAFETY: `value > 0` and `dst.len() >= digit_count`.
        unsafe { Self::write_positive_long_digits_unchecked(dst.as_mut_ptr(), digit_count, value) };
        digit_count
    }
}
