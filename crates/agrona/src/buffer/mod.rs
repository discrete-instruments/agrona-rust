pub mod aligned;
pub mod ascii_sequence_view;
pub mod expandable_array;
pub mod expandable_direct;
pub mod expandable_ring;
pub mod print;
pub mod slice;
pub mod unsafe_buffer;

pub use aligned::AlignedBuffer;
pub use ascii_sequence_view::AsciiSequenceView;
pub use expandable_array::ExpandableArrayBuffer;
pub use expandable_direct::ExpandableDirectByteBuffer;
pub use expandable_ring::ExpandableRingBuffer;
pub use print::PrintBufferUtil;
pub use slice::BufferSlice;
pub use unsafe_buffer::{UnsafeBuffer, UnsafeBufferMut, UnsafeBufferRef};

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{FromUtf8Error, String};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cmp::Ordering;
use core::fmt;
use core::sync::atomic::{
    AtomicI16, AtomicI32, AtomicI64, AtomicI8, AtomicU16, AtomicU64, AtomicU8, Ordering as AtomicOrd,
};

use crate::ascii_encoding::AsciiEncoding;
use crate::bit_util::{SIZE_OF_INT, SIZE_OF_LONG, SIZE_OF_SHORT};
use crate::error::{AgronaError, AsciiNumberFormatError};

pub const STR_HEADER_LEN: usize = SIZE_OF_INT;
pub const NULL_BYTES: &[u8] = b"null";
pub const ATOMIC_ALIGNMENT: usize = SIZE_OF_LONG;

/// Byte order selector for multi-byte buffer operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ByteOrder {
    LittleEndian,
    BigEndian,
}

impl ByteOrder {
    #[cfg(target_endian = "little")]
    pub const NATIVE: Self = Self::LittleEndian;
    #[cfg(target_endian = "big")]
    pub const NATIVE: Self = Self::BigEndian;

    #[inline(always)]
    pub const fn is_native(self) -> bool {
        matches!(
            (self, Self::NATIVE),
            (Self::LittleEndian, Self::LittleEndian) | (Self::BigEndian, Self::BigEndian)
        )
    }
}

#[cold]
#[inline(never)]
#[track_caller]
pub(crate) fn panic_oob(index: usize, len: usize, capacity: usize) -> ! {
    panic!("index={index}, length={len} out of bounds for capacity={capacity}");
}

#[inline(always)]
pub(crate) fn check_bounds(index: usize, len: usize, capacity: usize) {
    match index.checked_add(len) {
        Some(end) if end <= capacity => {}
        _ => panic_oob(index, len, capacity),
    }
}

#[inline(always)]
pub(crate) fn maybe_check_bounds(index: usize, len: usize, capacity: usize) {
    if cfg!(not(feature = "disable-bounds-checks")) {
        check_bounds(index, len, capacity);
    }
}

#[inline(always)]
pub(crate) fn check_bounds_err(
    index: usize,
    len: usize,
    capacity: usize,
) -> Result<(), AgronaError> {
    match index.checked_add(len) {
        Some(end) if end <= capacity => Ok(()),
        _ => Err(AgronaError::OutOfBounds(format!(
            "index={index}, length={len} out of bounds for capacity={capacity}"
        ))),
    }
}

#[cold]
#[inline(never)]
#[track_caller]
fn panic_unaligned(addr: usize, align: usize) -> ! {
    panic!("unaligned atomic access at address=0x{addr:x}, required alignment={align}");
}

#[inline(always)]
fn assert_aligned(addr: usize, align: usize) {
    if (addr & (align - 1)) != 0 {
        panic_unaligned(addr, align);
    }
}

/// Compares two byte slices using Java Agrona's signed byte ordering (`Byte.compare`) with
/// 8-byte `u64` comparisons and a pointer-equality fast path.
#[inline]
pub fn compare_slices_signed(a: &[u8], b: &[u8]) -> Ordering {
    let this_cap = a.len();
    let that_cap = b.len();
    let this_ptr = a.as_ptr();
    let that_ptr = b.as_ptr();
    if core::ptr::eq(this_ptr, that_ptr) && this_cap == that_cap {
        return Ordering::Equal;
    }
    let min_cap = this_cap.min(that_cap);
    let mut i = 0usize;

    while i + SIZE_OF_LONG <= min_cap {
        // SAFETY: `i + SIZE_OF_LONG <= min_cap <= this_cap, that_cap`.
        let this_val = unsafe { core::ptr::read_unaligned(this_ptr.add(i) as *const u64) };
        let that_val = unsafe { core::ptr::read_unaligned(that_ptr.add(i) as *const u64) };
        if this_val != that_val {
            let diff = this_val ^ that_val;
            let shift = if ByteOrder::NATIVE == ByteOrder::LittleEndian {
                diff.trailing_zeros() & !7
            } else {
                56 - (diff.leading_zeros() & !7)
            };
            let x = ((this_val >> shift) as u8) as i8;
            let y = ((that_val >> shift) as u8) as i8;
            return x.cmp(&y);
        }
        i += SIZE_OF_LONG;
    }

    while i < min_cap {
        // SAFETY: `i < min_cap <= this_cap, that_cap`.
        let x = unsafe { *this_ptr.add(i) as i8 };
        let y = unsafe { *that_ptr.add(i) as i8 };
        let cmp = x.cmp(&y);
        if cmp != Ordering::Equal {
            return cmp;
        }
        i += 1;
    }

    this_cap.cmp(&that_cap)
}

/// Read-only view over contiguous memory supporting native and explicit byte-order access.
pub trait DirectBuffer {
    fn capacity(&self) -> usize;
    fn as_ptr(&self) -> *const u8;

    #[inline]
    fn as_slice(&self) -> &[u8] {
        let cap = self.capacity();
        if cap == 0 {
            &[]
        } else {
            // SAFETY: implementors guarantee `as_ptr()` is valid for `capacity()` bytes.
            unsafe { core::slice::from_raw_parts(self.as_ptr(), cap) }
        }
    }

    #[inline]
    fn wrap_adjustment(&self) -> usize {
        0
    }

    #[inline]
    fn bounds_check(&self, index: usize, length: usize) {
        check_bounds(index, length, self.capacity());
    }

    #[inline]
    fn try_bounds_check(&self, index: usize, length: usize) -> Result<(), AgronaError> {
        check_bounds_err(index, length, self.capacity())
    }

    #[inline]
    fn check_limit(&self, limit: usize) {
        if limit > self.capacity() {
            panic_oob(limit, 0, self.capacity());
        }
    }

    #[inline]
    fn get_u8(&self, index: usize) -> u8 {
        maybe_check_bounds(index, 1, self.capacity());
        // SAFETY: bounds checked (or caller guaranteed when disable-bounds-checks).
        unsafe { *self.as_ptr().add(index) }
    }

    #[inline]
    fn get_i8(&self, index: usize) -> i8 {
        self.get_u8(index) as i8
    }

    #[inline]
    fn get_bool(&self, index: usize) -> bool {
        self.get_u8(index) != 0
    }

    #[inline]
    fn get_i16(&self, index: usize) -> i16 {
        maybe_check_bounds(index, SIZE_OF_SHORT, self.capacity());
        // SAFETY: bounds checked above.
        unsafe { core::ptr::read_unaligned(self.as_ptr().add(index) as *const i16) }
    }

    #[inline]
    fn get_i16_order(&self, index: usize, byte_order: ByteOrder) -> i16 {
        let v = self.get_i16(index);
        if byte_order.is_native() {
            v
        } else {
            v.swap_bytes()
        }
    }

    #[inline]
    fn get_u16(&self, index: usize) -> u16 {
        self.get_i16(index) as u16
    }

    #[inline]
    fn get_u16_order(&self, index: usize, byte_order: ByteOrder) -> u16 {
        self.get_i16_order(index, byte_order) as u16
    }

    #[inline]
    fn get_i32(&self, index: usize) -> i32 {
        maybe_check_bounds(index, SIZE_OF_INT, self.capacity());
        // SAFETY: bounds checked above.
        unsafe { core::ptr::read_unaligned(self.as_ptr().add(index) as *const i32) }
    }

    #[inline]
    fn get_i32_order(&self, index: usize, byte_order: ByteOrder) -> i32 {
        let v = self.get_i32(index);
        if byte_order.is_native() {
            v
        } else {
            v.swap_bytes()
        }
    }

    #[inline]
    fn get_u32(&self, index: usize) -> u32 {
        self.get_i32(index) as u32
    }

    #[inline]
    fn get_u32_order(&self, index: usize, byte_order: ByteOrder) -> u32 {
        self.get_i32_order(index, byte_order) as u32
    }

    #[inline]
    fn get_i64(&self, index: usize) -> i64 {
        maybe_check_bounds(index, SIZE_OF_LONG, self.capacity());
        // SAFETY: bounds checked above.
        unsafe { core::ptr::read_unaligned(self.as_ptr().add(index) as *const i64) }
    }

    #[inline]
    fn get_i64_order(&self, index: usize, byte_order: ByteOrder) -> i64 {
        let v = self.get_i64(index);
        if byte_order.is_native() {
            v
        } else {
            v.swap_bytes()
        }
    }

    #[inline]
    fn get_u64(&self, index: usize) -> u64 {
        self.get_i64(index) as u64
    }

    #[inline]
    fn get_u64_order(&self, index: usize, byte_order: ByteOrder) -> u64 {
        self.get_i64_order(index, byte_order) as u64
    }

    #[inline]
    fn get_f32(&self, index: usize) -> f32 {
        f32::from_bits(self.get_u32(index))
    }

    #[inline]
    fn get_f32_order(&self, index: usize, byte_order: ByteOrder) -> f32 {
        f32::from_bits(self.get_u32_order(index, byte_order))
    }

    #[inline]
    fn get_f64(&self, index: usize) -> f64 {
        f64::from_bits(self.get_u64(index))
    }

    #[inline]
    fn get_f64_order(&self, index: usize, byte_order: ByteOrder) -> f64 {
        f64::from_bits(self.get_u64_order(index, byte_order))
    }

    #[inline]
    fn get_bytes(&self, index: usize, dst: &mut [u8]) {
        let len = dst.len();
        maybe_check_bounds(index, len, self.capacity());
        if len > 0 {
            // SAFETY: bounds checked and dst slice is distinct.
            unsafe {
                core::ptr::copy_nonoverlapping(self.as_ptr().add(index), dst.as_mut_ptr(), len);
            }
        }
    }

    #[inline]
    fn parse_int_ascii(&self, index: usize, length: usize) -> Result<i32, AsciiNumberFormatError> {
        maybe_check_bounds(index, length, self.capacity());
        // SAFETY: bounds checked.
        let slice = unsafe { core::slice::from_raw_parts(self.as_ptr().add(index), length) };
        AsciiEncoding::parse_int_ascii(slice)
    }

    #[inline]
    fn parse_natural_int_ascii(
        &self,
        index: usize,
        length: usize,
    ) -> Result<i32, AsciiNumberFormatError> {
        maybe_check_bounds(index, length, self.capacity());
        let slice = unsafe { core::slice::from_raw_parts(self.as_ptr().add(index), length) };
        AsciiEncoding::parse_natural_int_ascii(slice)
    }

    #[inline]
    fn parse_long_ascii(
        &self,
        index: usize,
        length: usize,
    ) -> Result<i64, AsciiNumberFormatError> {
        maybe_check_bounds(index, length, self.capacity());
        let slice = unsafe { core::slice::from_raw_parts(self.as_ptr().add(index), length) };
        AsciiEncoding::parse_long_ascii(slice)
    }

    #[inline]
    fn parse_natural_long_ascii(
        &self,
        index: usize,
        length: usize,
    ) -> Result<i64, AsciiNumberFormatError> {
        maybe_check_bounds(index, length, self.capacity());
        let slice = unsafe { core::slice::from_raw_parts(self.as_ptr().add(index), length) };
        AsciiEncoding::parse_natural_long_ascii(slice)
    }

    #[inline]
    fn get_bytes_to_buffer(
        &self,
        index: usize,
        dst: &mut dyn MutableDirectBuffer,
        dst_index: usize,
        length: usize,
    ) {
        maybe_check_bounds(index, length, self.capacity());
        dst.ensure_capacity(dst_index, length);
        if length > 0 {
            // SAFETY: bounds verified on both `self` and `dst`.
            unsafe {
                core::ptr::copy(
                    self.as_ptr().add(index),
                    dst.as_mut_ptr().add(dst_index),
                    length,
                );
            }
        }
    }

    #[inline]
    fn get_string_ascii(&self, index: usize) -> String {
        self.get_string_ascii_order(index, ByteOrder::NATIVE)
    }

    #[inline]
    fn get_string_ascii_order(&self, index: usize, byte_order: ByteOrder) -> String {
        let raw_len = self.get_i32_order(index, byte_order);
        if raw_len == 0 {
            return String::new();
        }
        let len = usize::try_from(raw_len)
            .unwrap_or_else(|_| panic_oob(index + STR_HEADER_LEN, usize::MAX, self.capacity()));
        self.get_string_without_length_ascii(index + STR_HEADER_LEN, len)
    }

    #[inline]
    fn get_string_ascii_len(&self, index: usize, length: usize) -> String {
        if length == 0 {
            maybe_check_bounds(index + STR_HEADER_LEN, 0, self.capacity());
            return String::new();
        }
        self.get_string_without_length_ascii(index + STR_HEADER_LEN, length)
    }

    #[inline]
    fn get_string_without_length_ascii(&self, index: usize, length: usize) -> String {
        if length == 0 {
            maybe_check_bounds(index, 0, self.capacity());
            return String::new();
        }
        let mut out = String::with_capacity(length);
        let _ = self.append_string_without_length_ascii(index, length, &mut out);
        out
    }

    #[inline]
    fn append_string_ascii_native(
        &self,
        index: usize,
        dst: &mut dyn fmt::Write,
    ) -> Result<usize, fmt::Error> {
        self.append_string_ascii(index, ByteOrder::NATIVE, dst)
    }

    #[inline]
    fn append_string_ascii(
        &self,
        index: usize,
        byte_order: ByteOrder,
        dst: &mut dyn fmt::Write,
    ) -> Result<usize, fmt::Error> {
        let raw_len = self.get_i32_order(index, byte_order);
        if raw_len == 0 {
            return Ok(0);
        }
        let len = usize::try_from(raw_len)
            .unwrap_or_else(|_| panic_oob(index + STR_HEADER_LEN, usize::MAX, self.capacity()));
        self.append_string_without_length_ascii(index + STR_HEADER_LEN, len, dst)
    }

    #[inline]
    fn append_string_ascii_len(
        &self,
        index: usize,
        length: usize,
        dst: &mut dyn fmt::Write,
    ) -> Result<usize, fmt::Error> {
        if length == 0 {
            maybe_check_bounds(index + STR_HEADER_LEN, 0, self.capacity());
            return Ok(0);
        }
        self.append_string_without_length_ascii(index + STR_HEADER_LEN, length, dst)
    }

    #[inline]
    fn append_string_without_length_ascii(
        &self,
        index: usize,
        length: usize,
        dst: &mut dyn fmt::Write,
    ) -> Result<usize, fmt::Error> {
        if length == 0 {
            maybe_check_bounds(index, 0, self.capacity());
            return Ok(0);
        }
        maybe_check_bounds(index, length, self.capacity());
        let slice = unsafe { core::slice::from_raw_parts(self.as_ptr().add(index), length) };
        if slice.is_ascii() {
            // SAFETY: verified pure ASCII.
            let s = unsafe { core::str::from_utf8_unchecked(slice) };
            dst.write_str(s)?;
        } else {
            let mut scratch = [0u8; 64];
            for chunk in slice.chunks(scratch.len()) {
                for (d, &b) in scratch.iter_mut().zip(chunk.iter()) {
                    *d = if b <= 127 { b } else { b'?' };
                }
                // SAFETY: all bytes <= 127 are valid ASCII UTF-8.
                let s = unsafe { core::str::from_utf8_unchecked(&scratch[..chunk.len()]) };
                dst.write_str(s)?;
            }
        }
        Ok(length)
    }

    #[inline]
    fn get_string_utf8(&self, index: usize) -> Result<String, FromUtf8Error> {
        self.get_string_utf8_order(index, ByteOrder::NATIVE)
    }

    #[inline]
    fn get_string_utf8_order(
        &self,
        index: usize,
        byte_order: ByteOrder,
    ) -> Result<String, FromUtf8Error> {
        let raw_len = self.get_i32_order(index, byte_order);
        if raw_len == 0 {
            return Ok(String::new());
        }
        let len = usize::try_from(raw_len)
            .unwrap_or_else(|_| panic_oob(index + STR_HEADER_LEN, usize::MAX, self.capacity()));
        self.get_string_without_length_utf8(index + STR_HEADER_LEN, len)
    }

    #[inline]
    fn get_string_utf8_len(
        &self,
        index: usize,
        length: usize,
    ) -> Result<String, FromUtf8Error> {
        self.get_string_without_length_utf8(index + STR_HEADER_LEN, length)
    }

    #[inline]
    fn get_string_without_length_utf8(
        &self,
        index: usize,
        length: usize,
    ) -> Result<String, FromUtf8Error> {
        if length == 0 {
            maybe_check_bounds(index, 0, self.capacity());
            return Ok(String::new());
        }
        maybe_check_bounds(index, length, self.capacity());
        let slice = unsafe { core::slice::from_raw_parts(self.as_ptr().add(index), length) };
        String::from_utf8(slice.to_vec())
    }

    /// Zero-copy borrowed UTF-8 view into `[index .. index + length]`.
    #[inline]
    fn get_str_utf8(&self, index: usize, length: usize) -> Result<&str, core::str::Utf8Error> {
        if length == 0 {
            maybe_check_bounds(index, 0, self.capacity());
            return Ok("");
        }
        maybe_check_bounds(index, length, self.capacity());
        let slice = unsafe { core::slice::from_raw_parts(self.as_ptr().add(index), length) };
        core::str::from_utf8(slice)
    }

    /// Compares bytes using Java Agrona's signed byte ordering (`Byte.compare`), accelerated
    /// with 8-byte `u64` comparisons matching commit #408.
    fn compare_signed(&self, other: &dyn DirectBuffer) -> Ordering {
        compare_slices_signed(self.as_slice(), other.as_slice())
    }
}

/// Mutable view over contiguous memory supporting fixed or expandable writes.
pub trait MutableDirectBuffer: DirectBuffer {
    #[inline]
    fn is_expandable(&self) -> bool {
        false
    }

    fn as_mut_ptr(&mut self) -> *mut u8;

    #[inline]
    fn as_mut_slice(&mut self) -> &mut [u8] {
        let cap = self.capacity();
        if cap == 0 {
            &mut []
        } else {
            // SAFETY: implementors guarantee `as_mut_ptr()` is valid for `capacity()` bytes.
            unsafe { core::slice::from_raw_parts_mut(self.as_mut_ptr(), cap) }
        }
    }

    /// Ensures the buffer has capacity for `[index .. index + length]`.
    #[inline]
    fn ensure_capacity(&mut self, index: usize, length: usize) {
        maybe_check_bounds(index, length, self.capacity());
    }

    /// Verifies `limit <= capacity()`, or expands the buffer on expandable implementations.
    #[inline]
    fn check_limit_mut(&mut self, limit: usize) {
        self.ensure_capacity(limit, 0);
    }

    #[inline]
    fn set_memory(&mut self, index: usize, length: usize, value: u8) {
        self.ensure_capacity(index, length);
        if length > 0 {
            // SAFETY: ensure_capacity guaranteed range is in bounds.
            unsafe {
                core::ptr::write_bytes(self.as_mut_ptr().add(index), value, length);
            }
        }
    }

    #[inline]
    fn put_u8(&mut self, index: usize, value: u8) {
        self.ensure_capacity(index, 1);
        // SAFETY: ensure_capacity guaranteed bounds.
        unsafe {
            *self.as_mut_ptr().add(index) = value;
        }
    }

    #[inline]
    fn put_i8(&mut self, index: usize, value: i8) {
        self.put_u8(index, value as u8);
    }

    #[inline]
    fn put_bool(&mut self, index: usize, value: bool) {
        self.put_u8(index, u8::from(value));
    }

    #[inline]
    fn put_i16(&mut self, index: usize, value: i16) {
        self.ensure_capacity(index, SIZE_OF_SHORT);
        // SAFETY: ensure_capacity guaranteed bounds.
        unsafe {
            core::ptr::write_unaligned(self.as_mut_ptr().add(index) as *mut i16, value);
        }
    }

    #[inline]
    fn put_i16_order(&mut self, index: usize, value: i16, byte_order: ByteOrder) {
        let v = if byte_order.is_native() {
            value
        } else {
            value.swap_bytes()
        };
        self.put_i16(index, v);
    }

    #[inline]
    fn put_u16(&mut self, index: usize, value: u16) {
        self.put_i16(index, value as i16);
    }

    #[inline]
    fn put_u16_order(&mut self, index: usize, value: u16, byte_order: ByteOrder) {
        self.put_i16_order(index, value as i16, byte_order);
    }

    #[inline]
    fn put_i32(&mut self, index: usize, value: i32) {
        self.ensure_capacity(index, SIZE_OF_INT);
        // SAFETY: ensure_capacity guaranteed bounds.
        unsafe {
            core::ptr::write_unaligned(self.as_mut_ptr().add(index) as *mut i32, value);
        }
    }

    #[inline]
    fn put_i32_order(&mut self, index: usize, value: i32, byte_order: ByteOrder) {
        let v = if byte_order.is_native() {
            value
        } else {
            value.swap_bytes()
        };
        self.put_i32(index, v);
    }

    #[inline]
    fn put_u32(&mut self, index: usize, value: u32) {
        self.put_i32(index, value as i32);
    }

    #[inline]
    fn put_u32_order(&mut self, index: usize, value: u32, byte_order: ByteOrder) {
        self.put_i32_order(index, value as i32, byte_order);
    }

    #[inline]
    fn put_i64(&mut self, index: usize, value: i64) {
        self.ensure_capacity(index, SIZE_OF_LONG);
        // SAFETY: ensure_capacity guaranteed bounds.
        unsafe {
            core::ptr::write_unaligned(self.as_mut_ptr().add(index) as *mut i64, value);
        }
    }

    #[inline]
    fn put_i64_order(&mut self, index: usize, value: i64, byte_order: ByteOrder) {
        let v = if byte_order.is_native() {
            value
        } else {
            value.swap_bytes()
        };
        self.put_i64(index, v);
    }

    #[inline]
    fn put_u64(&mut self, index: usize, value: u64) {
        self.put_i64(index, value as i64);
    }

    #[inline]
    fn put_u64_order(&mut self, index: usize, value: u64, byte_order: ByteOrder) {
        self.put_i64_order(index, value as i64, byte_order);
    }

    #[inline]
    fn put_f32(&mut self, index: usize, value: f32) {
        self.put_u32(index, value.to_bits());
    }

    #[inline]
    fn put_f32_order(&mut self, index: usize, value: f32, byte_order: ByteOrder) {
        self.put_u32_order(index, value.to_bits(), byte_order);
    }

    #[inline]
    fn put_f64(&mut self, index: usize, value: f64) {
        self.put_u64(index, value.to_bits());
    }

    #[inline]
    fn put_f64_order(&mut self, index: usize, value: f64, byte_order: ByteOrder) {
        self.put_u64_order(index, value.to_bits(), byte_order);
    }

    #[inline]
    fn put_bytes(&mut self, index: usize, src: &[u8]) {
        let len = src.len();
        self.ensure_capacity(index, len);
        if len > 0 {
            // SAFETY: ensure_capacity guaranteed bounds and src does not overlap `&mut self`.
            unsafe {
                core::ptr::copy_nonoverlapping(src.as_ptr(), self.as_mut_ptr().add(index), len);
            }
        }
    }

    #[inline]
    fn put_buffer(
        &mut self,
        index: usize,
        src: &dyn DirectBuffer,
        src_index: usize,
        length: usize,
    ) {
        maybe_check_bounds(src_index, length, src.capacity());
        self.ensure_capacity(index, length);
        if length > 0 {
            // SAFETY: bounds checked on both src and self. Use copy() in case of aliasing via raw ptrs.
            unsafe {
                core::ptr::copy(
                    src.as_ptr().add(src_index),
                    self.as_mut_ptr().add(index),
                    length,
                );
            }
        }
    }

    #[inline]
    fn put_int_ascii(&mut self, index: usize, value: i32) -> usize {
        if value == 0 {
            self.put_u8(index, AsciiEncoding::ZERO);
            return 1;
        }
        if value == i32::MIN {
            self.put_bytes(index, AsciiEncoding::MIN_INTEGER_VALUE);
            return AsciiEncoding::MIN_INTEGER_VALUE.len();
        }
        if value < 0 {
            let abs_val = -value;
            let digits = AsciiEncoding::digit_count_i32(abs_val);
            let total = digits + 1;
            self.ensure_capacity(index, total);
            // SAFETY: `ensure_capacity(index, total)` guarantees writable `total` bytes.
            unsafe {
                let ptr = self.as_mut_ptr().add(index);
                *ptr = AsciiEncoding::MINUS_SIGN;
                AsciiEncoding::write_positive_int_digits_unchecked(ptr.add(1), digits, abs_val);
            }
            total
        } else {
            let digits = AsciiEncoding::digit_count_i32(value);
            self.ensure_capacity(index, digits);
            // SAFETY: `ensure_capacity(index, digits)` guarantees writable `digits` bytes.
            unsafe {
                AsciiEncoding::write_positive_int_digits_unchecked(
                    self.as_mut_ptr().add(index),
                    digits,
                    value,
                );
            }
            digits
        }
    }

    #[inline]
    fn put_natural_int_ascii(&mut self, index: usize, value: i32) -> usize {
        if value == 0 {
            self.put_u8(index, AsciiEncoding::ZERO);
            return 1;
        }
        let digit_count = AsciiEncoding::digit_count_i32(value);
        self.ensure_capacity(index, digit_count);
        // SAFETY: `ensure_capacity` guarantees `digit_count` writable bytes.
        unsafe {
            AsciiEncoding::write_positive_int_digits_unchecked(
                self.as_mut_ptr().add(index),
                digit_count,
                value,
            );
        }
        digit_count
    }

    fn put_natural_padded_int_ascii(
        &mut self,
        index: usize,
        length: usize,
        value: i32,
    ) -> Result<(), AsciiNumberFormatError> {
        self.ensure_capacity(index, length);
        let dst = unsafe { core::slice::from_raw_parts_mut(self.as_mut_ptr().add(index), length) };
        AsciiEncoding::write_natural_padded_int_ascii(dst, value)
    }

    #[inline]
    fn put_natural_int_ascii_from_end(&mut self, value: i32, end_exclusive: usize) -> usize {
        if value == 0 {
            let start = end_exclusive - 1;
            self.ensure_capacity(start, 1);
            self.put_u8(start, AsciiEncoding::ZERO);
            return start;
        }
        let digit_count = AsciiEncoding::digit_count_i32(value);
        let start = end_exclusive - digit_count;
        self.ensure_capacity(start, digit_count);
        // SAFETY: `ensure_capacity` guarantees `digit_count` writable bytes.
        unsafe {
            AsciiEncoding::write_positive_int_digits_unchecked(
                self.as_mut_ptr().add(start),
                digit_count,
                value,
            );
        }
        start
    }

    #[inline]
    fn put_long_ascii(&mut self, index: usize, value: i64) -> usize {
        if value == 0 {
            self.put_u8(index, AsciiEncoding::ZERO);
            return 1;
        }
        if value == i64::MIN {
            self.put_bytes(index, AsciiEncoding::MIN_LONG_VALUE);
            return AsciiEncoding::MIN_LONG_VALUE.len();
        }
        if value < 0 {
            let abs_val = -value;
            let digits = AsciiEncoding::digit_count_i64(abs_val);
            let total = digits + 1;
            self.ensure_capacity(index, total);
            // SAFETY: `ensure_capacity(index, total)` guarantees writable `total` bytes.
            unsafe {
                let ptr = self.as_mut_ptr().add(index);
                *ptr = AsciiEncoding::MINUS_SIGN;
                AsciiEncoding::write_positive_long_digits_unchecked(ptr.add(1), digits, abs_val);
            }
            total
        } else {
            let digits = AsciiEncoding::digit_count_i64(value);
            self.ensure_capacity(index, digits);
            // SAFETY: `ensure_capacity(index, digits)` guarantees writable `digits` bytes.
            unsafe {
                AsciiEncoding::write_positive_long_digits_unchecked(
                    self.as_mut_ptr().add(index),
                    digits,
                    value,
                );
            }
            digits
        }
    }

    #[inline]
    fn put_natural_long_ascii(&mut self, index: usize, value: i64) -> usize {
        if value == 0 {
            self.put_u8(index, AsciiEncoding::ZERO);
            return 1;
        }
        let digit_count = AsciiEncoding::digit_count_i64(value);
        self.ensure_capacity(index, digit_count);
        // SAFETY: `ensure_capacity` guarantees `digit_count` writable bytes.
        unsafe {
            AsciiEncoding::write_positive_long_digits_unchecked(
                self.as_mut_ptr().add(index),
                digit_count,
                value,
            );
        }
        digit_count
    }

    #[inline]
    fn put_string_ascii(&mut self, index: usize, value: &str) -> usize {
        self.put_string_ascii_order(index, value, ByteOrder::NATIVE)
    }

    #[inline]
    fn put_string_ascii_order(&mut self, index: usize, value: &str, byte_order: ByteOrder) -> usize {
        if value.is_ascii() {
            let bytes = value.as_bytes();
            let len = bytes.len();
            assert!(len <= i32::MAX as usize, "string length exceeds i32::MAX");
            self.ensure_capacity(index, STR_HEADER_LEN + len);
            let hdr = if byte_order.is_native() {
                len as i32
            } else {
                (len as i32).swap_bytes()
            };
            // SAFETY: `ensure_capacity(index, STR_HEADER_LEN + len)` guaranteed bounds.
            unsafe {
                let dst = self.as_mut_ptr().add(index);
                core::ptr::write_unaligned(dst as *mut i32, hdr);
                if len > 0 {
                    core::ptr::copy_nonoverlapping(bytes.as_ptr(), dst.add(STR_HEADER_LEN), len);
                }
            }
            return STR_HEADER_LEN + len;
        }
        let len = value.chars().count();
        assert!(len <= i32::MAX as usize, "string length exceeds i32::MAX");
        self.ensure_capacity(index, STR_HEADER_LEN + len);
        let hdr = if byte_order.is_native() {
            len as i32
        } else {
            (len as i32).swap_bytes()
        };
        // SAFETY: `ensure_capacity(index, STR_HEADER_LEN + len)` guaranteed bounds.
        unsafe {
            let dst = self.as_mut_ptr().add(index);
            core::ptr::write_unaligned(dst as *mut i32, hdr);
            for (i, ch) in value.chars().enumerate() {
                *dst.add(STR_HEADER_LEN + i) = if (ch as u32) <= 127 { ch as u8 } else { b'?' };
            }
        }
        STR_HEADER_LEN + len
    }

    #[inline]
    fn put_string_ascii_opt(
        &mut self,
        index: usize,
        value: Option<&str>,
        byte_order: ByteOrder,
    ) -> usize {
        match value {
            None => {
                self.put_i32_order(index, 0, byte_order);
                STR_HEADER_LEN
            }
            Some(s) => self.put_string_ascii_order(index, s, byte_order),
        }
    }

    #[inline]
    fn put_string_without_length_ascii(&mut self, index: usize, value: &str) -> usize {
        if value.is_ascii() {
            let bytes = value.as_bytes();
            self.put_bytes(index, bytes);
            bytes.len()
        } else {
            let count = value.chars().count();
            self.ensure_capacity(index, count);
            let ptr = self.as_mut_ptr();
            for (i, ch) in value.chars().enumerate() {
                let b = if (ch as u32) <= 127 { ch as u8 } else { b'?' };
                unsafe {
                    *ptr.add(index + i) = b;
                }
            }
            count
        }
    }

    #[inline]
    fn put_string_without_length_ascii_range(
        &mut self,
        index: usize,
        value: &str,
        value_offset: usize,
        length: usize,
    ) -> usize {
        if value.is_ascii() {
            let bytes = value.as_bytes();
            if value_offset >= bytes.len() || length == 0 {
                return 0;
            }
            let copy_len = length.min(bytes.len() - value_offset);
            self.put_bytes(index, &bytes[value_offset..value_offset + copy_len]);
            copy_len
        } else {
            let mut taken = 0usize;
            for ch in value.chars().skip(value_offset).take(length) {
                let b = if (ch as u32) <= 127 { ch as u8 } else { b'?' };
                self.put_u8(index + taken, b);
                taken += 1;
            }
            taken
        }
    }

    #[inline]
    fn put_string_utf8(&mut self, index: usize, value: &str) -> usize {
        self.put_string_utf8_order(index, value, ByteOrder::NATIVE)
    }

    #[inline]
    fn put_string_utf8_order(&mut self, index: usize, value: &str, byte_order: ByteOrder) -> usize {
        let bytes = value.as_bytes();
        let len = bytes.len();
        assert!(len <= i32::MAX as usize, "string length exceeds i32::MAX");
        self.ensure_capacity(index, STR_HEADER_LEN + len);
        let hdr = if byte_order.is_native() {
            len as i32
        } else {
            (len as i32).swap_bytes()
        };
        // SAFETY: `ensure_capacity(index, STR_HEADER_LEN + len)` guaranteed bounds.
        unsafe {
            let dst = self.as_mut_ptr().add(index);
            core::ptr::write_unaligned(dst as *mut i32, hdr);
            if len > 0 {
                core::ptr::copy_nonoverlapping(bytes.as_ptr(), dst.add(STR_HEADER_LEN), len);
            }
        }
        STR_HEADER_LEN + len
    }

    #[inline]
    fn put_string_utf8_max_native(
        &mut self,
        index: usize,
        value: &str,
        max_encoded_length: usize,
    ) -> Result<usize, AgronaError> {
        self.put_string_utf8_max(index, value, ByteOrder::NATIVE, max_encoded_length)
    }

    #[inline]
    fn put_string_utf8_max(
        &mut self,
        index: usize,
        value: &str,
        byte_order: ByteOrder,
        max_encoded_length: usize,
    ) -> Result<usize, AgronaError> {
        let bytes = value.as_bytes();
        if bytes.len() > max_encoded_length {
            return Err(AgronaError::InvalidArgument(format!(
                "encoded string length {} exceeds maxEncodedLength {}",
                bytes.len(),
                max_encoded_length
            )));
        }
        Ok(self.put_string_utf8_order(index, value, byte_order))
    }

    #[inline]
    fn put_string_utf8_opt(
        &mut self,
        index: usize,
        value: Option<&str>,
        byte_order: ByteOrder,
    ) -> usize {
        match value {
            None => {
                self.ensure_capacity(index, STR_HEADER_LEN + NULL_BYTES.len());
                let hdr = if byte_order.is_native() {
                    NULL_BYTES.len() as i32
                } else {
                    (NULL_BYTES.len() as i32).swap_bytes()
                };
                unsafe {
                    let dst = self.as_mut_ptr().add(index);
                    core::ptr::write_unaligned(dst as *mut i32, hdr);
                    core::ptr::copy_nonoverlapping(
                        NULL_BYTES.as_ptr(),
                        dst.add(STR_HEADER_LEN),
                        NULL_BYTES.len(),
                    );
                }
                STR_HEADER_LEN + NULL_BYTES.len()
            }
            Some(s) => self.put_string_utf8_order(index, s, byte_order),
        }
    }

    #[inline]
    fn put_string_without_length_utf8(&mut self, index: usize, value: Option<&str>) -> usize {
        let bytes = match value {
            None => NULL_BYTES,
            Some(s) => s.as_bytes(),
        };
        self.put_bytes(index, bytes);
        bytes.len()
    }
}

/// Thread-safe shared memory buffer supporting atomic operations with explicit memory ordering.
///
/// All atomic operations assert natural alignment on the target address before creating atomic
/// references, preventing Rust undefined behavior on misaligned addresses.
pub trait AtomicBuffer: DirectBuffer + Send + Sync {
    fn raw_ptr(&self) -> *mut u8;

    /// Panics if the backing buffer is read-only (overridden by read-only mappings).
    #[inline(always)]
    fn assert_writable(&self) {}

    #[inline]
    fn verify_alignment(&self) -> Result<(), AgronaError> {
        let addr = self.raw_ptr() as usize;
        if (addr & (ATOMIC_ALIGNMENT - 1)) != 0 {
            Err(AgronaError::Unaligned(format!(
                "AtomicBuffer is not correctly aligned: addressOffset=0x{addr:x} is not divisible by {ATOMIC_ALIGNMENT}"
            )))
        } else {
            Ok(())
        }
    }

    #[inline]
    fn atomic_bounds_check(&self, index: usize, len: usize) {
        maybe_check_bounds(index, len, self.capacity());
    }

    // -------------------------------------------------------------------------
    // Shared plain/relaxed helpers for lock-free protocols (no `&mut self` UB)
    // -------------------------------------------------------------------------

    #[inline]
    fn get_u8_plain(&self, index: usize) -> u8 {
        self.atomic_bounds_check(index, 1);
        // SAFETY: bounds checked; atomic byte load avoids data-race UB in shared buffers.
        unsafe { (&*(self.raw_ptr().add(index) as *const AtomicU8)).load(AtomicOrd::Relaxed) }
    }

    #[inline]
    fn put_u8_plain(&self, index: usize, value: u8) {
        self.assert_writable();
        self.atomic_bounds_check(index, 1);
        // SAFETY: bounds checked; atomic byte store avoids data-race UB in shared buffers.
        unsafe { (&*(self.raw_ptr().add(index) as *const AtomicU8)).store(value, AtomicOrd::Relaxed) }
    }

    #[inline]
    fn get_i32_plain(&self, index: usize) -> i32 {
        self.atomic_bounds_check(index, SIZE_OF_INT);
        let ptr = unsafe { self.raw_ptr().add(index) };
        if (ptr as usize & (SIZE_OF_INT - 1)) == 0 {
            // SAFETY: bounds & 4-byte alignment checked.
            unsafe { (&*(ptr as *const AtomicI32)).load(AtomicOrd::Relaxed) }
        } else {
            let mut bytes = [0u8; 4];
            for (i, b) in bytes.iter_mut().enumerate() {
                *b = unsafe { (&*(ptr.add(i) as *const AtomicU8)).load(AtomicOrd::Relaxed) };
            }
            i32::from_ne_bytes(bytes)
        }
    }

    #[inline]
    fn put_i32_plain(&self, index: usize, value: i32) {
        self.assert_writable();
        self.atomic_bounds_check(index, SIZE_OF_INT);
        let ptr = unsafe { self.raw_ptr().add(index) };
        if (ptr as usize & (SIZE_OF_INT - 1)) == 0 {
            // SAFETY: bounds & 4-byte alignment checked.
            unsafe { (&*(ptr as *const AtomicI32)).store(value, AtomicOrd::Relaxed) }
        } else {
            let bytes = value.to_ne_bytes();
            for (i, &b) in bytes.iter().enumerate() {
                unsafe { (&*(ptr.add(i) as *const AtomicU8)).store(b, AtomicOrd::Relaxed) };
            }
        }
    }

    #[inline]
    fn get_i64_plain(&self, index: usize) -> i64 {
        self.atomic_bounds_check(index, SIZE_OF_LONG);
        let ptr = unsafe { self.raw_ptr().add(index) };
        if (ptr as usize & (SIZE_OF_LONG - 1)) == 0 {
            // SAFETY: bounds & 8-byte alignment checked.
            unsafe { (&*(ptr as *const AtomicI64)).load(AtomicOrd::Relaxed) }
        } else {
            let mut bytes = [0u8; 8];
            for (i, b) in bytes.iter_mut().enumerate() {
                *b = unsafe { (&*(ptr.add(i) as *const AtomicU8)).load(AtomicOrd::Relaxed) };
            }
            i64::from_ne_bytes(bytes)
        }
    }

    #[inline]
    fn put_i64_plain(&self, index: usize, value: i64) {
        self.assert_writable();
        self.atomic_bounds_check(index, SIZE_OF_LONG);
        let ptr = unsafe { self.raw_ptr().add(index) };
        if (ptr as usize & (SIZE_OF_LONG - 1)) == 0 {
            // SAFETY: bounds & 8-byte alignment checked.
            unsafe { (&*(ptr as *const AtomicI64)).store(value, AtomicOrd::Relaxed) }
        } else {
            let bytes = value.to_ne_bytes();
            for (i, &b) in bytes.iter().enumerate() {
                unsafe { (&*(ptr.add(i) as *const AtomicU8)).store(b, AtomicOrd::Relaxed) };
            }
        }
    }

    #[inline]
    fn get_bytes_at(&self, index: usize, dst: &mut [u8]) {
        self.get_bytes_relaxed(index, dst);
    }

    #[inline]
    fn put_bytes_at(&self, index: usize, src: &[u8]) {
        self.put_bytes_relaxed(index, src);
    }

    #[inline]
    fn set_memory_at(&self, index: usize, len: usize, value: u8) {
        self.assert_writable();
        self.atomic_bounds_check(index, len);
        if len == 0 {
            return;
        }
        let ptr = unsafe { self.raw_ptr().add(index) };
        let mut i = 0usize;
        while i < len && ((unsafe { ptr.add(i) } as usize) & 7) != 0 {
            unsafe { (&*(ptr.add(i) as *const AtomicU8)).store(value, AtomicOrd::Relaxed) };
            i += 1;
        }
        let word = u64::from_ne_bytes([value; 8]);
        while i + 8 <= len {
            unsafe { (&*(ptr.add(i) as *const AtomicU64)).store(word, AtomicOrd::Relaxed) };
            i += 8;
        }
        while i < len {
            unsafe { (&*(ptr.add(i) as *const AtomicU8)).store(value, AtomicOrd::Relaxed) };
            i += 1;
        }
    }

    /// Optimistic seqlock-compatible bulk read using atomic `Relaxed` operations (zero data-race UB).
    #[inline]
    fn get_bytes_relaxed(&self, index: usize, dst: &mut [u8]) {
        let len = dst.len();
        self.atomic_bounds_check(index, len);
        let src_ptr = unsafe { self.raw_ptr().add(index) };
        let dst_ptr = dst.as_mut_ptr();
        let mut i = 0usize;
        while i < len && ((unsafe { src_ptr.add(i) } as usize) & 7) != 0 {
            let b = unsafe { (&*(src_ptr.add(i) as *const AtomicU8)).load(AtomicOrd::Relaxed) };
            unsafe { *dst_ptr.add(i) = b };
            i += 1;
        }
        while i + 8 <= len {
            let v = unsafe { (&*(src_ptr.add(i) as *const AtomicU64)).load(AtomicOrd::Relaxed) };
            unsafe { core::ptr::write_unaligned(dst_ptr.add(i) as *mut u64, v) };
            i += 8;
        }
        while i < len {
            let b = unsafe { (&*(src_ptr.add(i) as *const AtomicU8)).load(AtomicOrd::Relaxed) };
            unsafe { *dst_ptr.add(i) = b };
            i += 1;
        }
    }

    /// Optimistic seqlock-compatible bulk write using atomic `Relaxed` operations (zero data-race UB).
    #[inline]
    fn put_bytes_relaxed(&self, index: usize, src: &[u8]) {
        self.assert_writable();
        let len = src.len();
        self.atomic_bounds_check(index, len);
        let dst_ptr = unsafe { self.raw_ptr().add(index) };
        let src_ptr = src.as_ptr();
        let mut i = 0usize;
        while i < len && ((unsafe { dst_ptr.add(i) } as usize) & 7) != 0 {
            let b = unsafe { *src_ptr.add(i) };
            unsafe { (&*(dst_ptr.add(i) as *const AtomicU8)).store(b, AtomicOrd::Relaxed) };
            i += 1;
        }
        while i + 8 <= len {
            let v = unsafe { core::ptr::read_unaligned(src_ptr.add(i) as *const u64) };
            unsafe { (&*(dst_ptr.add(i) as *const AtomicU64)).store(v, AtomicOrd::Relaxed) };
            i += 8;
        }
        while i < len {
            let b = unsafe { *src_ptr.add(i) };
            unsafe { (&*(dst_ptr.add(i) as *const AtomicU8)).store(b, AtomicOrd::Relaxed) };
            i += 1;
        }
    }

    /// Fills `length` bytes starting at `index` with `value` using relaxed atomic stores
    /// (`AtomicU64` aligned splat + `AtomicU8` edges) so concurrent readers never observe data-race UB.
    #[inline]
    fn set_memory_relaxed(&self, index: usize, length: usize, value: u8) {
        self.assert_writable();
        self.atomic_bounds_check(index, length);
        if length == 0 {
            return;
        }
        let dst_ptr = unsafe { self.raw_ptr().add(index) };
        let mut i = 0usize;
        while i < length && ((unsafe { dst_ptr.add(i) } as usize) & 7) != 0 {
            unsafe { (&*(dst_ptr.add(i) as *const AtomicU8)).store(value, AtomicOrd::Relaxed) };
            i += 1;
        }
        let splat = u64::from_ne_bytes([value; 8]);
        while i + 8 <= length {
            unsafe { (&*(dst_ptr.add(i) as *const AtomicU64)).store(splat, AtomicOrd::Relaxed) };
            i += 8;
        }
        while i < length {
            unsafe { (&*(dst_ptr.add(i) as *const AtomicU8)).store(value, AtomicOrd::Relaxed) };
            i += 1;
        }
    }

    /// Copies `length` bytes from `src[src_index..]` to `self[dst_index..]` using relaxed atomic
    /// accesses, handling overlapping same-buffer regions safely without intermediate copies or `&mut [u8]`.
    #[inline]
    fn put_buffer_relaxed(
        &self,
        dst_index: usize,
        src: &dyn AtomicBuffer,
        src_index: usize,
        length: usize,
    ) {
        self.assert_writable();
        self.atomic_bounds_check(dst_index, length);
        src.atomic_bounds_check(src_index, length);
        if length == 0 {
            return;
        }
        let dst_ptr = unsafe { self.raw_ptr().add(dst_index) };
        let src_ptr = unsafe { src.raw_ptr().add(src_index) };
        if dst_ptr == src_ptr {
            return;
        }
        let dst_addr = dst_ptr as usize;
        let src_addr = src_ptr as usize;
        if dst_addr > src_addr && dst_addr < src_addr + length {
            let mut i = length;
            while i > 0 {
                i -= 1;
                let b = unsafe { (&*(src_ptr.add(i) as *const AtomicU8)).load(AtomicOrd::Relaxed) };
                unsafe { (&*(dst_ptr.add(i) as *const AtomicU8)).store(b, AtomicOrd::Relaxed) };
            }
            return;
        }
        let mut i = 0usize;
        if (dst_addr & 7) == (src_addr & 7) {
            while i < length && ((unsafe { dst_ptr.add(i) } as usize) & 7) != 0 {
                let b = unsafe { (&*(src_ptr.add(i) as *const AtomicU8)).load(AtomicOrd::Relaxed) };
                unsafe { (&*(dst_ptr.add(i) as *const AtomicU8)).store(b, AtomicOrd::Relaxed) };
                i += 1;
            }
            while i + 8 <= length {
                let v = unsafe { (&*(src_ptr.add(i) as *const AtomicU64)).load(AtomicOrd::Relaxed) };
                unsafe { (&*(dst_ptr.add(i) as *const AtomicU64)).store(v, AtomicOrd::Relaxed) };
                i += 8;
            }
        }
        while i < length {
            let b = unsafe { (&*(src_ptr.add(i) as *const AtomicU8)).load(AtomicOrd::Relaxed) };
            unsafe { (&*(dst_ptr.add(i) as *const AtomicU8)).store(b, AtomicOrd::Relaxed) };
            i += 1;
        }
    }

    #[inline]
    fn get_i32_opaque_le(&self, index: usize) -> i32 {
        i32::from_le(self.get_i32_opaque(index))
    }

    #[inline]
    fn put_i32_opaque_le(&self, index: usize, value: i32) {
        self.put_i32_opaque(index, value.to_le());
    }

    #[inline]
    fn get_i32_acquire_le(&self, index: usize) -> i32 {
        i32::from_le(self.get_i32_acquire(index))
    }

    #[inline]
    fn put_i32_release_le(&self, index: usize, value: i32) {
        self.put_i32_release(index, value.to_le());
    }

    #[inline]
    fn get_i64_opaque_le(&self, index: usize) -> i64 {
        i64::from_le(self.get_i64_opaque(index))
    }

    #[inline]
    fn put_i64_opaque_le(&self, index: usize, value: i64) {
        self.put_i64_opaque(index, value.to_le());
    }

    #[inline]
    fn get_i64_acquire_le(&self, index: usize) -> i64 {
        i64::from_le(self.get_i64_acquire(index))
    }

    #[inline]
    fn put_i64_release_le(&self, index: usize, value: i64) {
        self.put_i64_release(index, value.to_le());
    }

    // -------------------------------------------------------------------------
    // Atomic i64 operations
    // -------------------------------------------------------------------------

    #[inline]
    fn atomic_i64(&self, index: usize) -> &AtomicI64 {
        self.atomic_bounds_check(index, SIZE_OF_LONG);
        let ptr = unsafe { self.raw_ptr().add(index) };
        assert_aligned(ptr as usize, SIZE_OF_LONG);
        unsafe { &*(ptr as *const AtomicI64) }
    }

    #[inline]
    fn atomic_i64_mut(&self, index: usize) -> &AtomicI64 {
        self.assert_writable();
        self.atomic_i64(index)
    }

    #[inline]
    fn get_i64_opaque(&self, index: usize) -> i64 {
        self.atomic_i64(index).load(AtomicOrd::Relaxed)
    }

    #[inline]
    fn put_i64_opaque(&self, index: usize, value: i64) {
        self.atomic_i64_mut(index).store(value, AtomicOrd::Relaxed);
    }

    #[inline]
    fn get_i64_acquire(&self, index: usize) -> i64 {
        self.atomic_i64(index).load(AtomicOrd::Acquire)
    }

    #[inline]
    fn put_i64_release(&self, index: usize, value: i64) {
        self.atomic_i64_mut(index).store(value, AtomicOrd::Release);
    }

    #[inline]
    fn put_i64_ordered(&self, index: usize, value: i64) {
        self.put_i64_release(index, value);
    }

    #[inline]
    fn get_i64_volatile(&self, index: usize) -> i64 {
        self.atomic_i64(index).load(AtomicOrd::SeqCst)
    }

    #[inline]
    fn put_i64_volatile(&self, index: usize, value: i64) {
        self.atomic_i64_mut(index).store(value, AtomicOrd::SeqCst);
    }

    /// Non-atomic RMW (`Relaxed` load + wrapping add + `Relaxed` store), matching Java's `addLongOpaque`.
    #[inline]
    fn add_i64_opaque(&self, index: usize, increment: i64) -> i64 {
        let atom = self.atomic_i64_mut(index);
        let prev = atom.load(AtomicOrd::Relaxed);
        atom.store(prev.wrapping_add(increment), AtomicOrd::Relaxed);
        prev
    }

    /// Atomic `fetch_add` with `Release` ordering, matching Java's `addLongRelease`.
    #[inline]
    fn add_i64_release(&self, index: usize, increment: i64) -> i64 {
        self.atomic_i64_mut(index).fetch_add(increment, AtomicOrd::Release)
    }

    #[inline]
    fn add_i64_ordered(&self, index: usize, increment: i64) -> i64 {
        self.add_i64_release(index, increment)
    }

    #[inline]
    fn get_and_add_i64(&self, index: usize, delta: i64) -> i64 {
        self.atomic_i64_mut(index).fetch_add(delta, AtomicOrd::SeqCst)
    }

    #[inline]
    fn get_and_set_i64(&self, index: usize, value: i64) -> i64 {
        self.atomic_i64_mut(index).swap(value, AtomicOrd::SeqCst)
    }

    #[inline]
    fn compare_and_set_i64(&self, index: usize, expected: i64, update: i64) -> bool {
        self.atomic_i64_mut(index)
            .compare_exchange(expected, update, AtomicOrd::SeqCst, AtomicOrd::SeqCst)
            .is_ok()
    }

    #[inline]
    fn compare_and_exchange_i64(&self, index: usize, expected: i64, update: i64) -> i64 {
        match self.atomic_i64_mut(index).compare_exchange(
            expected,
            update,
            AtomicOrd::SeqCst,
            AtomicOrd::SeqCst,
        ) {
            Ok(v) | Err(v) => v,
        }
    }

    // -------------------------------------------------------------------------
    // Atomic i32 operations
    // -------------------------------------------------------------------------

    #[inline]
    fn atomic_i32(&self, index: usize) -> &AtomicI32 {
        self.atomic_bounds_check(index, SIZE_OF_INT);
        let ptr = unsafe { self.raw_ptr().add(index) };
        assert_aligned(ptr as usize, SIZE_OF_INT);
        unsafe { &*(ptr as *const AtomicI32) }
    }

    #[inline]
    fn atomic_i32_mut(&self, index: usize) -> &AtomicI32 {
        self.assert_writable();
        self.atomic_i32(index)
    }

    #[inline]
    fn get_i32_opaque(&self, index: usize) -> i32 {
        self.atomic_i32(index).load(AtomicOrd::Relaxed)
    }

    #[inline]
    fn put_i32_opaque(&self, index: usize, value: i32) {
        self.atomic_i32_mut(index).store(value, AtomicOrd::Relaxed);
    }

    #[inline]
    fn get_i32_acquire(&self, index: usize) -> i32 {
        self.atomic_i32(index).load(AtomicOrd::Acquire)
    }

    #[inline]
    fn put_i32_release(&self, index: usize, value: i32) {
        self.atomic_i32_mut(index).store(value, AtomicOrd::Release);
    }

    #[inline]
    fn put_i32_ordered(&self, index: usize, value: i32) {
        self.put_i32_release(index, value);
    }

    #[inline]
    fn get_i32_volatile(&self, index: usize) -> i32 {
        self.atomic_i32(index).load(AtomicOrd::SeqCst)
    }

    #[inline]
    fn put_i32_volatile(&self, index: usize, value: i32) {
        self.atomic_i32_mut(index).store(value, AtomicOrd::SeqCst);
    }

    /// Non-atomic RMW (`Relaxed` load + wrapping add + `Relaxed` store), matching Java's `addIntOpaque`.
    #[inline]
    fn add_i32_opaque(&self, index: usize, increment: i32) -> i32 {
        let atom = self.atomic_i32_mut(index);
        let prev = atom.load(AtomicOrd::Relaxed);
        atom.store(prev.wrapping_add(increment), AtomicOrd::Relaxed);
        prev
    }

    /// Atomic `fetch_add` with `Release` ordering, matching Java's `addIntRelease`.
    #[inline]
    fn add_i32_release(&self, index: usize, increment: i32) -> i32 {
        self.atomic_i32_mut(index).fetch_add(increment, AtomicOrd::Release)
    }

    #[inline]
    fn add_i32_ordered(&self, index: usize, increment: i32) -> i32 {
        self.add_i32_release(index, increment)
    }

    #[inline]
    fn get_and_add_i32(&self, index: usize, delta: i32) -> i32 {
        self.atomic_i32_mut(index).fetch_add(delta, AtomicOrd::SeqCst)
    }

    #[inline]
    fn get_and_set_i32(&self, index: usize, value: i32) -> i32 {
        self.atomic_i32_mut(index).swap(value, AtomicOrd::SeqCst)
    }

    #[inline]
    fn compare_and_set_i32(&self, index: usize, expected: i32, update: i32) -> bool {
        self.atomic_i32_mut(index)
            .compare_exchange(expected, update, AtomicOrd::SeqCst, AtomicOrd::SeqCst)
            .is_ok()
    }

    #[inline]
    fn compare_and_exchange_i32(&self, index: usize, expected: i32, update: i32) -> i32 {
        match self.atomic_i32_mut(index).compare_exchange(
            expected,
            update,
            AtomicOrd::SeqCst,
            AtomicOrd::SeqCst,
        ) {
            Ok(v) | Err(v) => v,
        }
    }

    // -------------------------------------------------------------------------
    // Atomic i16, u16, u8/i8 volatile operations
    // -------------------------------------------------------------------------

    #[inline]
    fn get_i16_volatile(&self, index: usize) -> i16 {
        self.atomic_bounds_check(index, SIZE_OF_SHORT);
        let ptr = unsafe { self.raw_ptr().add(index) };
        assert_aligned(ptr as usize, SIZE_OF_SHORT);
        unsafe { (&*(ptr as *const AtomicI16)).load(AtomicOrd::SeqCst) }
    }

    #[inline]
    fn put_i16_volatile(&self, index: usize, value: i16) {
        self.assert_writable();
        self.atomic_bounds_check(index, SIZE_OF_SHORT);
        let ptr = unsafe { self.raw_ptr().add(index) };
        assert_aligned(ptr as usize, SIZE_OF_SHORT);
        unsafe { (&*(ptr as *const AtomicI16)).store(value, AtomicOrd::SeqCst) }
    }

    #[inline]
    fn get_u16_volatile(&self, index: usize) -> u16 {
        self.atomic_bounds_check(index, SIZE_OF_SHORT);
        let ptr = unsafe { self.raw_ptr().add(index) };
        assert_aligned(ptr as usize, SIZE_OF_SHORT);
        unsafe { (&*(ptr as *const AtomicU16)).load(AtomicOrd::SeqCst) }
    }

    #[inline]
    fn put_u16_volatile(&self, index: usize, value: u16) {
        self.assert_writable();
        self.atomic_bounds_check(index, SIZE_OF_SHORT);
        let ptr = unsafe { self.raw_ptr().add(index) };
        assert_aligned(ptr as usize, SIZE_OF_SHORT);
        unsafe { (&*(ptr as *const AtomicU16)).store(value, AtomicOrd::SeqCst) }
    }

    #[inline]
    fn get_u8_volatile(&self, index: usize) -> u8 {
        self.atomic_bounds_check(index, 1);
        unsafe { (&*(self.raw_ptr().add(index) as *const AtomicU8)).load(AtomicOrd::SeqCst) }
    }

    #[inline]
    fn put_u8_volatile(&self, index: usize, value: u8) {
        self.assert_writable();
        self.atomic_bounds_check(index, 1);
        unsafe { (&*(self.raw_ptr().add(index) as *const AtomicU8)).store(value, AtomicOrd::SeqCst) }
    }

    #[inline]
    fn get_i8_volatile(&self, index: usize) -> i8 {
        self.atomic_bounds_check(index, 1);
        unsafe { (&*(self.raw_ptr().add(index) as *const AtomicI8)).load(AtomicOrd::SeqCst) }
    }

    #[inline]
    fn put_i8_volatile(&self, index: usize, value: i8) {
        self.assert_writable();
        self.atomic_bounds_check(index, 1);
        unsafe { (&*(self.raw_ptr().add(index) as *const AtomicI8)).store(value, AtomicOrd::SeqCst) }
    }
}

impl DirectBuffer for [u8] {
    #[inline]
    fn capacity(&self) -> usize {
        self.len()
    }

    #[inline]
    fn as_ptr(&self) -> *const u8 {
        self.as_ptr()
    }
}

impl MutableDirectBuffer for [u8] {
    #[inline]
    fn as_mut_ptr(&mut self) -> *mut u8 {
        self.as_mut_ptr()
    }
}

impl DirectBuffer for Vec<u8> {
    #[inline]
    fn capacity(&self) -> usize {
        self.len()
    }

    #[inline]
    fn as_ptr(&self) -> *const u8 {
        self.as_ptr()
    }
}

impl MutableDirectBuffer for Vec<u8> {
    #[inline]
    fn as_mut_ptr(&mut self) -> *mut u8 {
        self.as_mut_ptr()
    }
}

impl<const N: usize> DirectBuffer for [u8; N] {
    #[inline]
    fn capacity(&self) -> usize {
        N
    }

    #[inline]
    fn as_ptr(&self) -> *const u8 {
        self.as_slice().as_ptr()
    }
}

impl<const N: usize> MutableDirectBuffer for [u8; N] {
    #[inline]
    fn as_mut_ptr(&mut self) -> *mut u8 {
        self.as_mut_slice().as_mut_ptr()
    }
}

impl<T: DirectBuffer + ?Sized> DirectBuffer for &T {
    #[inline]
    fn capacity(&self) -> usize {
        (**self).capacity()
    }

    #[inline]
    fn as_ptr(&self) -> *const u8 {
        (**self).as_ptr()
    }
}

impl<T: AtomicBuffer + ?Sized> AtomicBuffer for &T {
    #[inline]
    fn raw_ptr(&self) -> *mut u8 {
        (**self).raw_ptr()
    }

    #[inline(always)]
    fn assert_writable(&self) {
        (**self).assert_writable();
    }
}

impl<T: DirectBuffer + ?Sized> DirectBuffer for &mut T {
    #[inline]
    fn capacity(&self) -> usize {
        (**self).capacity()
    }

    #[inline]
    fn as_ptr(&self) -> *const u8 {
        (**self).as_ptr()
    }
}

impl<T: MutableDirectBuffer + ?Sized> MutableDirectBuffer for &mut T {
    #[inline]
    fn is_expandable(&self) -> bool {
        (**self).is_expandable()
    }

    #[inline]
    fn as_mut_ptr(&mut self) -> *mut u8 {
        (**self).as_mut_ptr()
    }

    #[inline]
    fn ensure_capacity(&mut self, index: usize, length: usize) {
        (**self).ensure_capacity(index, length);
    }
}

impl<T: DirectBuffer + ?Sized> DirectBuffer for Box<T> {
    #[inline]
    fn capacity(&self) -> usize {
        (**self).capacity()
    }

    #[inline]
    fn as_ptr(&self) -> *const u8 {
        (**self).as_ptr()
    }
}

impl<T: MutableDirectBuffer + ?Sized> MutableDirectBuffer for Box<T> {
    #[inline]
    fn is_expandable(&self) -> bool {
        (**self).is_expandable()
    }

    #[inline]
    fn as_mut_ptr(&mut self) -> *mut u8 {
        (**self).as_mut_ptr()
    }

    #[inline]
    fn ensure_capacity(&mut self, index: usize, length: usize) {
        (**self).ensure_capacity(index, length);
    }
}

impl<T: DirectBuffer + ?Sized> DirectBuffer for Arc<T> {
    #[inline]
    fn capacity(&self) -> usize {
        (**self).capacity()
    }

    #[inline]
    fn as_ptr(&self) -> *const u8 {
        (**self).as_ptr()
    }
}

impl<T: AtomicBuffer + ?Sized> AtomicBuffer for Arc<T> {
    #[inline]
    fn raw_ptr(&self) -> *mut u8 {
        (**self).raw_ptr()
    }

    #[inline(always)]
    fn assert_writable(&self) {
        (**self).assert_writable();
    }
}
