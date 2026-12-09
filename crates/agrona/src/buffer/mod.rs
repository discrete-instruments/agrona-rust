macro_rules! impl_buffer_cmp_hash {
    ($($ty:ty),+ $(,)?) => {$(
        impl PartialEq for $ty {
            #[inline]
            fn eq(&self, other: &Self) -> bool {
                self.as_slice() == other.as_slice()
            }
        }

        impl Eq for $ty {}

        impl PartialOrd for $ty {
            #[inline]
            fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
                Some(self.cmp(other))
            }
        }

        impl Ord for $ty {
            #[inline]
            fn cmp(&self, other: &Self) -> core::cmp::Ordering {
                $crate::buffer::compare_slices_signed(self.as_slice(), other.as_slice())
            }
        }

        impl core::hash::Hash for $ty {
            #[inline]
            fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
                self.as_slice().hash(state);
            }
        }
    )+};
}

pub(crate) use impl_buffer_cmp_hash;

pub mod aligned;
pub mod ascii_sequence_view;
pub mod expandable_array;
pub mod expandable_direct;
pub mod expandable_ring;
pub mod print;
pub mod slice;
pub mod unsafe_buffer;

pub use aligned::{AlignedBuffer, AtomicAlignedBuffer};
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
use core::sync::atomic::{AtomicI16, AtomicI32, AtomicI64, AtomicU8, Ordering as AtomicOrd};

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
#[track_caller]
pub(crate) fn check_bounds(index: usize, len: usize, capacity: usize) {
    match index.checked_add(len) {
        Some(end) if end <= capacity => {}
        _ => panic_oob(index, len, capacity),
    }
}

#[cold]
#[inline(never)]
pub(crate) fn calculate_expansion(
    current: usize,
    index: usize,
    length: usize,
    max: usize,
) -> usize {
    let required = index
        .checked_add(length)
        .unwrap_or_else(|| panic!("index={index} + length={length} overflows capacity"));
    if required > max {
        panic!("index={index} length={length} exceeds max_length={max}");
    }
    let mut new_cap = current.max(2);
    while new_cap < required {
        new_cap = new_cap.saturating_add(new_cap >> 1).min(max);
    }
    new_cap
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
#[track_caller]
fn assert_aligned(addr: usize, align: usize) {
    if (addr & (align - 1)) != 0 {
        panic_unaligned(addr, align);
    }
}

/// Writes `src` using 4-byte `AtomicI32::store(..., Relaxed)` chunks, zero-padding any trailing
/// 1..=3 bytes up to a 4-byte boundary.
///
/// # Safety
/// `dst` must be 4-byte aligned and valid for atomic `i32` writes across `(src.len() + 3) & !3`
/// bytes, with exclusive writer ownership of the trailing padding bytes.
#[inline]
pub(crate) unsafe fn put_bytes_atomic_i32_padded(dst: *mut u8, src: &[u8]) {
    let len = src.len();
    let full = len & !3;
    let src_ptr = src.as_ptr();
    let mut i = 0usize;
    while i < full {
        let word = core::ptr::read_unaligned(src_ptr.add(i) as *const i32);
        (&*(dst.add(i) as *const AtomicI32)).store(word, AtomicOrd::Relaxed);
        i += 4;
    }
    let rem = len & 3;
    if rem != 0 {
        let mut tail = [0u8; 4];
        core::ptr::copy_nonoverlapping(src_ptr.add(full), tail.as_mut_ptr(), rem);
        let word = i32::from_ne_bytes(tail);
        (&*(dst.add(full) as *const AtomicI32)).store(word, AtomicOrd::Relaxed);
    }
}

/// Reads `dst.len()` bytes using 4-byte `AtomicI32::load(..., Relaxed)` chunks.
///
/// # Safety
/// `src` must be 4-byte aligned and valid for atomic `i32` reads across `(dst.len() + 3) & !3`
/// bytes.
#[inline]
pub(crate) unsafe fn get_bytes_atomic_i32(src: *const u8, dst: &mut [u8]) {
    let len = dst.len();
    let full = len & !3;
    let dst_ptr = dst.as_mut_ptr();
    let mut i = 0usize;
    while i < full {
        let word = (&*(src.add(i) as *const AtomicI32)).load(AtomicOrd::Relaxed);
        core::ptr::write_unaligned(dst_ptr.add(i) as *mut i32, word);
        i += 4;
    }
    let rem = len & 3;
    if rem != 0 {
        let word = (&*(src.add(full) as *const AtomicI32)).load(AtomicOrd::Relaxed);
        let tail = word.to_ne_bytes();
        core::ptr::copy_nonoverlapping(tail.as_ptr(), dst_ptr.add(full), rem);
    }
}

/// Zeroes `byte_len` bytes using 4-byte `AtomicI32::store(0, Relaxed)` chunks.
///
/// # Safety
/// `dst` must be 4-byte aligned and valid for atomic `i32` writes across `byte_len` bytes, and
/// `byte_len` must be a multiple of 4.
#[inline]
pub(crate) unsafe fn zero_atomic_i32(dst: *mut u8, byte_len: usize) {
    let mut i = 0usize;
    while i < byte_len {
        (&*(dst.add(i) as *const AtomicI32)).store(0, AtomicOrd::Relaxed);
        i += 4;
    }
}

/// Writes `src` using 8-byte `AtomicI64::store(..., Relaxed)` chunks on 64-bit atomic targets,
/// falling back to `put_bytes_atomic_i32_padded` for the remaining `< 8` bytes (and zero-padding up
/// to a 4-byte boundary).
///
/// # Safety
/// `dst` must be 8-byte aligned and valid for atomic writes across `(src.len() + 3) & !3` bytes,
/// with exclusive writer ownership of any trailing padding bytes and no concurrent unsynchronized
/// mixed-size atomic accesses.
#[inline]
pub(crate) unsafe fn put_bytes_atomic_i64_padded(dst: *mut u8, src: &[u8]) {
    #[cfg(target_has_atomic = "64")]
    {
        let len = src.len();
        let full = len & !7;
        let src_ptr = src.as_ptr();
        let mut i = 0usize;
        while i < full {
            let word = core::ptr::read_unaligned(src_ptr.add(i) as *const i64);
            (&*(dst.add(i) as *const AtomicI64)).store(word, AtomicOrd::Relaxed);
            i += 8;
        }
        if i < len {
            put_bytes_atomic_i32_padded(dst.add(i), &src[i..]);
        }
    }
    #[cfg(not(target_has_atomic = "64"))]
    {
        put_bytes_atomic_i32_padded(dst, src);
    }
}

/// Reads `len` bytes from `src` into raw pointer `dst` using 8-byte `AtomicI64::load(..., Relaxed)`
/// chunks on 64-bit atomic targets, followed by 4-byte `AtomicI32` / tail copies.
///
/// # Safety
/// - `src` must be 8-byte aligned and valid for atomic reads across `(len + 3) & !3` bytes with no
///   concurrent unsynchronized mixed-size atomic writes.
/// - `dst` must be valid for unaligned writes of `len` bytes (may point to uninitialized memory).
#[inline]
pub(crate) unsafe fn get_bytes_atomic_i64_raw(src: *const u8, dst: *mut u8, len: usize) {
    let mut i = 0usize;
    #[cfg(target_has_atomic = "64")]
    {
        let full = len & !7;
        while i < full {
            let word = (&*(src.add(i) as *const AtomicI64)).load(AtomicOrd::Relaxed);
            core::ptr::write_unaligned(dst.add(i) as *mut i64, word);
            i += 8;
        }
    }
    #[cfg(not(target_has_atomic = "64"))]
    {
        let full = len & !3;
        while i < full {
            let word = (&*(src.add(i) as *const AtomicI32)).load(AtomicOrd::Relaxed);
            core::ptr::write_unaligned(dst.add(i) as *mut i32, word);
            i += 4;
        }
    }
    if i + 4 <= len {
        let word = (&*(src.add(i) as *const AtomicI32)).load(AtomicOrd::Relaxed);
        core::ptr::write_unaligned(dst.add(i) as *mut i32, word);
        i += 4;
    }
    let rem = len - i;
    if rem != 0 {
        let word = (&*(src.add(i) as *const AtomicI32)).load(AtomicOrd::Relaxed);
        let tail = word.to_ne_bytes();
        core::ptr::copy_nonoverlapping(tail.as_ptr(), dst.add(i), rem);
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
    if core::ptr::eq(this_ptr, that_ptr) {
        return this_cap.cmp(&that_cap);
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
///
/// # Safety
/// Implementors must guarantee:
/// - `capacity()` is `<= isize::MAX as usize` and remains constant across `&self` calls.
/// - `as_ptr()` returns a non-null pointer valid for reads of `capacity()` bytes for the lifetime
///   of `&self` (even when `capacity() == 0`, if non-null pointer invariants are assumed).
/// - Memory behind `as_ptr()` is not mutated concurrently by another thread or through interior
///   mutability while `&self` exists.
pub unsafe trait DirectBuffer {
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
        check_bounds(index, 1, self.capacity());
        // SAFETY: bounds checked above.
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
        check_bounds(index, SIZE_OF_SHORT, self.capacity());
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
        check_bounds(index, SIZE_OF_INT, self.capacity());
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
        check_bounds(index, SIZE_OF_LONG, self.capacity());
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
        check_bounds(index, len, self.capacity());
        if len > 0 {
            // SAFETY: bounds checked and dst slice is distinct.
            unsafe {
                core::ptr::copy_nonoverlapping(self.as_ptr().add(index), dst.as_mut_ptr(), len);
            }
        }
    }

    #[inline]
    fn parse_int_ascii(&self, index: usize, length: usize) -> Result<i32, AsciiNumberFormatError> {
        check_bounds(index, length, self.capacity());
        let slice = if length == 0 {
            &[]
        } else {
            // SAFETY: bounds checked above.
            unsafe { core::slice::from_raw_parts(self.as_ptr().add(index), length) }
        };
        AsciiEncoding::parse_int_ascii(slice)
    }

    #[inline]
    fn parse_natural_int_ascii(
        &self,
        index: usize,
        length: usize,
    ) -> Result<i32, AsciiNumberFormatError> {
        check_bounds(index, length, self.capacity());
        let slice = if length == 0 {
            &[]
        } else {
            unsafe { core::slice::from_raw_parts(self.as_ptr().add(index), length) }
        };
        AsciiEncoding::parse_natural_int_ascii(slice)
    }

    #[inline]
    fn parse_long_ascii(&self, index: usize, length: usize) -> Result<i64, AsciiNumberFormatError> {
        check_bounds(index, length, self.capacity());
        let slice = if length == 0 {
            &[]
        } else {
            unsafe { core::slice::from_raw_parts(self.as_ptr().add(index), length) }
        };
        AsciiEncoding::parse_long_ascii(slice)
    }

    #[inline]
    fn parse_natural_long_ascii(
        &self,
        index: usize,
        length: usize,
    ) -> Result<i64, AsciiNumberFormatError> {
        check_bounds(index, length, self.capacity());
        let slice = if length == 0 {
            &[]
        } else {
            unsafe { core::slice::from_raw_parts(self.as_ptr().add(index), length) }
        };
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
        check_bounds(index, length, self.capacity());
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
        let data_index = index
            .checked_add(STR_HEADER_LEN)
            .unwrap_or_else(|| panic_oob(index, STR_HEADER_LEN, self.capacity()));
        let len = usize::try_from(raw_len)
            .unwrap_or_else(|_| panic_oob(data_index, usize::MAX, self.capacity()));
        self.get_string_without_length_ascii(data_index, len)
    }

    #[inline]
    fn get_string_ascii_len(&self, index: usize, length: usize) -> String {
        let data_index = index
            .checked_add(STR_HEADER_LEN)
            .unwrap_or_else(|| panic_oob(index, STR_HEADER_LEN, self.capacity()));
        self.get_string_without_length_ascii(data_index, length)
    }

    #[inline]
    fn get_string_without_length_ascii(&self, index: usize, length: usize) -> String {
        check_bounds(index, length, self.capacity());
        if length == 0 {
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
        let data_index = index
            .checked_add(STR_HEADER_LEN)
            .unwrap_or_else(|| panic_oob(index, STR_HEADER_LEN, self.capacity()));
        let len = usize::try_from(raw_len)
            .unwrap_or_else(|_| panic_oob(data_index, usize::MAX, self.capacity()));
        self.append_string_without_length_ascii(data_index, len, dst)
    }

    #[inline]
    fn append_string_ascii_len(
        &self,
        index: usize,
        length: usize,
        dst: &mut dyn fmt::Write,
    ) -> Result<usize, fmt::Error> {
        let data_index = index
            .checked_add(STR_HEADER_LEN)
            .unwrap_or_else(|| panic_oob(index, STR_HEADER_LEN, self.capacity()));
        self.append_string_without_length_ascii(data_index, length, dst)
    }

    #[inline]
    fn append_string_without_length_ascii(
        &self,
        index: usize,
        length: usize,
        dst: &mut dyn fmt::Write,
    ) -> Result<usize, fmt::Error> {
        check_bounds(index, length, self.capacity());
        if length == 0 {
            return Ok(0);
        }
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
        let data_index = index
            .checked_add(STR_HEADER_LEN)
            .unwrap_or_else(|| panic_oob(index, STR_HEADER_LEN, self.capacity()));
        let len = usize::try_from(raw_len)
            .unwrap_or_else(|_| panic_oob(data_index, usize::MAX, self.capacity()));
        self.get_string_without_length_utf8(data_index, len)
    }

    #[inline]
    fn get_string_utf8_len(&self, index: usize, length: usize) -> Result<String, FromUtf8Error> {
        let data_index = index
            .checked_add(STR_HEADER_LEN)
            .unwrap_or_else(|| panic_oob(index, STR_HEADER_LEN, self.capacity()));
        self.get_string_without_length_utf8(data_index, length)
    }

    #[inline]
    fn get_string_without_length_utf8(
        &self,
        index: usize,
        length: usize,
    ) -> Result<String, FromUtf8Error> {
        check_bounds(index, length, self.capacity());
        if length == 0 {
            return Ok(String::new());
        }
        let slice = unsafe { core::slice::from_raw_parts(self.as_ptr().add(index), length) };
        String::from_utf8(slice.to_vec())
    }

    /// Zero-copy borrowed UTF-8 view into `[index .. index + length]`.
    #[inline]
    fn get_str_utf8(&self, index: usize, length: usize) -> Result<&str, core::str::Utf8Error> {
        check_bounds(index, length, self.capacity());
        if length == 0 {
            return Ok("");
        }
        let slice = unsafe { core::slice::from_raw_parts(self.as_ptr().add(index), length) };
        core::str::from_utf8(slice)
    }

    /// Compares bytes using Java Agrona's signed byte ordering (`Byte.compare`), accelerated
    /// with 8-byte `u64` comparisons matching commit #408.
    #[inline]
    fn compare_signed(&self, other: &dyn DirectBuffer) -> Ordering {
        compare_slices_signed(self.as_slice(), other.as_slice())
    }
}

/// Mutable view over contiguous memory supporting fixed or expandable writes.
///
/// # Safety
/// Implementors must guarantee `as_mut_ptr()` returns a non-null pointer valid for reads and
/// writes of `capacity()` bytes (and after `ensure_capacity(index, length)`, valid for at least
/// `index + length` bytes).
pub unsafe trait MutableDirectBuffer: DirectBuffer {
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
        check_bounds(index, length, self.capacity());
    }

    /// Verifies `limit <= capacity()`, or expands the buffer on expandable implementations.
    #[inline]
    fn check_limit_mut(&mut self, limit: usize) {
        if self.is_expandable() {
            self.ensure_capacity(limit, 0);
        } else {
            self.check_limit(limit);
        }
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
        check_bounds(src_index, length, src.capacity());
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
        assert!(value >= 0, "natural value must be >= 0: {value}");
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

    #[inline]
    fn put_natural_padded_int_ascii(
        &mut self,
        index: usize,
        length: usize,
        value: i32,
    ) -> Result<(), AsciiNumberFormatError> {
        if value < 0 {
            return Err(AsciiNumberFormatError::new(format!(
                "negative integer {value} cannot be written as natural ASCII"
            )));
        }
        self.ensure_capacity(index, length);
        let dst = if length == 0 {
            &mut []
        } else {
            unsafe { core::slice::from_raw_parts_mut(self.as_mut_ptr().add(index), length) }
        };
        AsciiEncoding::write_natural_padded_int_ascii(dst, value)
    }

    #[inline]
    fn put_natural_int_ascii_from_end(&mut self, value: i32, end_exclusive: usize) -> usize {
        assert!(value >= 0, "natural value must be >= 0: {value}");
        if value == 0 {
            let start = end_exclusive
                .checked_sub(1)
                .expect("end_exclusive must be >= 1");
            self.put_u8(start, AsciiEncoding::ZERO);
            return start;
        }
        let digit_count = AsciiEncoding::digit_count_i32(value);
        let start = end_exclusive
            .checked_sub(digit_count)
            .expect("end_exclusive < digit_count");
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
        assert!(value >= 0, "natural value must be >= 0: {value}");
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
    fn put_string_ascii_order(
        &mut self,
        index: usize,
        value: &str,
        byte_order: ByteOrder,
    ) -> usize {
        if value.is_ascii() {
            return self.put_string_utf8_order(index, value, byte_order);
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
            let count = value.chars().skip(value_offset).take(length).count();
            if count == 0 {
                return 0;
            }
            self.ensure_capacity(index, count);
            let ptr = self.as_mut_ptr();
            for (i, ch) in value.chars().skip(value_offset).take(length).enumerate() {
                let b = if (ch as u32) <= 127 { ch as u8 } else { b'?' };
                // SAFETY: `ensure_capacity(index, count)` guaranteed bounds.
                unsafe {
                    *ptr.add(index + i) = b;
                }
            }
            count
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
        self.put_string_utf8_order(index, value.unwrap_or("null"), byte_order)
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
/// All multi-byte atomic operations assert natural alignment on the target address before creating
/// atomic references, preventing Rust undefined behavior on misaligned addresses.
///
/// # Safety
/// Implementors must guarantee:
/// - `capacity()` is `<= isize::MAX as usize` and remains constant across `&self` calls.
/// - `raw_ptr()` returns a non-null pointer valid for concurrent atomic reads (and atomic writes
///   whenever `is_writable()` returns `true`) across `capacity()` bytes for the lifetime of `&self`.
/// - Moving `Self` does not invalidate `raw_ptr()` (stable backing address, e.g., heap/mmap).
pub unsafe trait AtomicBuffer: Send + Sync {
    fn capacity(&self) -> usize;
    fn raw_ptr(&self) -> *mut u8;

    /// Returns `true` if this buffer permits writes (overridden by read-only mappings).
    #[inline(always)]
    fn is_writable(&self) -> bool {
        true
    }

    /// Panics if the backing buffer is read-only.
    #[inline(always)]
    #[track_caller]
    fn assert_writable(&self) {
        assert!(
            self.is_writable(),
            "cannot write to a read-only AtomicBuffer"
        );
    }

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
    #[track_caller]
    fn atomic_bounds_check(&self, index: usize, len: usize) {
        check_bounds(index, len, self.capacity());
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
        unsafe {
            (&*(self.raw_ptr().add(index) as *const AtomicU8)).store(value, AtomicOrd::Relaxed)
        }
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
        self.set_memory_relaxed(index, len, value);
    }

    /// Optimistic seqlock-compatible bulk read using uniform `AtomicU8` `Relaxed` loads
    /// (zero mixed-size data-race UB).
    #[inline]
    fn get_bytes_relaxed(&self, index: usize, dst: &mut [u8]) {
        let len = dst.len();
        self.atomic_bounds_check(index, len);
        if len == 0 {
            return;
        }
        let src_ptr = unsafe { self.raw_ptr().add(index) };
        let dst_ptr = dst.as_mut_ptr();
        for i in 0..len {
            let b = unsafe { (&*(src_ptr.add(i) as *const AtomicU8)).load(AtomicOrd::Relaxed) };
            unsafe { *dst_ptr.add(i) = b };
        }
    }

    /// Optimistic seqlock-compatible bulk write using uniform `AtomicU8` `Relaxed` stores
    /// (zero mixed-size data-race UB).
    #[inline]
    fn put_bytes_relaxed(&self, index: usize, src: &[u8]) {
        self.assert_writable();
        let len = src.len();
        self.atomic_bounds_check(index, len);
        if len == 0 {
            return;
        }
        let dst_ptr = unsafe { self.raw_ptr().add(index) };
        let src_ptr = src.as_ptr();
        for i in 0..len {
            let b = unsafe { *src_ptr.add(i) };
            unsafe { (&*(dst_ptr.add(i) as *const AtomicU8)).store(b, AtomicOrd::Relaxed) };
        }
    }

    /// Fills `length` bytes starting at `index` with `value` using uniform `AtomicU8` `Relaxed`
    /// stores so concurrent readers never observe mixed-size data-race UB.
    #[inline]
    fn set_memory_relaxed(&self, index: usize, length: usize, value: u8) {
        self.assert_writable();
        self.atomic_bounds_check(index, length);
        if length == 0 {
            return;
        }
        let dst_ptr = unsafe { self.raw_ptr().add(index) };
        for i in 0..length {
            unsafe { (&*(dst_ptr.add(i) as *const AtomicU8)).store(value, AtomicOrd::Relaxed) };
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
        if dst_addr > src_addr && (dst_addr - src_addr) < length {
            let mut i = length;
            while i > 0 {
                i -= 1;
                let b = unsafe { (&*(src_ptr.add(i) as *const AtomicU8)).load(AtomicOrd::Relaxed) };
                unsafe { (&*(dst_ptr.add(i) as *const AtomicU8)).store(b, AtomicOrd::Relaxed) };
            }
            return;
        }
        for i in 0..length {
            let b = unsafe { (&*(src_ptr.add(i) as *const AtomicU8)).load(AtomicOrd::Relaxed) };
            unsafe { (&*(dst_ptr.add(i) as *const AtomicU8)).store(b, AtomicOrd::Relaxed) };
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
    fn get_i64_opaque(&self, index: usize) -> i64 {
        atomic_i64_ref(self, index).load(AtomicOrd::Relaxed)
    }

    #[inline]
    fn put_i64_opaque(&self, index: usize, value: i64) {
        atomic_i64_mut_ref(self, index).store(value, AtomicOrd::Relaxed);
    }

    #[inline]
    fn get_i64_acquire(&self, index: usize) -> i64 {
        atomic_i64_ref(self, index).load(AtomicOrd::Acquire)
    }

    #[inline]
    fn put_i64_release(&self, index: usize, value: i64) {
        atomic_i64_mut_ref(self, index).store(value, AtomicOrd::Release);
    }

    #[inline]
    fn put_i64_ordered(&self, index: usize, value: i64) {
        self.put_i64_release(index, value);
    }

    #[inline]
    fn get_i64_volatile(&self, index: usize) -> i64 {
        atomic_i64_ref(self, index).load(AtomicOrd::SeqCst)
    }

    #[inline]
    fn put_i64_volatile(&self, index: usize, value: i64) {
        atomic_i64_mut_ref(self, index).store(value, AtomicOrd::SeqCst);
    }

    /// Non-atomic RMW (`Relaxed` load + wrapping add + `Relaxed` store), matching Java's `addLongOpaque`.
    #[inline]
    fn add_i64_opaque(&self, index: usize, increment: i64) -> i64 {
        let atom = atomic_i64_mut_ref(self, index);
        let prev = atom.load(AtomicOrd::Relaxed);
        atom.store(prev.wrapping_add(increment), AtomicOrd::Relaxed);
        prev
    }

    /// Atomic `fetch_add` with `Release` ordering, matching Java's `addLongRelease`.
    #[inline]
    fn add_i64_release(&self, index: usize, increment: i64) -> i64 {
        atomic_i64_mut_ref(self, index).fetch_add(increment, AtomicOrd::Release)
    }

    #[inline]
    fn add_i64_ordered(&self, index: usize, increment: i64) -> i64 {
        self.add_i64_release(index, increment)
    }

    #[inline]
    fn get_and_add_i64(&self, index: usize, delta: i64) -> i64 {
        atomic_i64_mut_ref(self, index).fetch_add(delta, AtomicOrd::SeqCst)
    }

    #[inline]
    fn get_and_set_i64(&self, index: usize, value: i64) -> i64 {
        atomic_i64_mut_ref(self, index).swap(value, AtomicOrd::SeqCst)
    }

    #[inline]
    fn compare_and_set_i64(&self, index: usize, expected: i64, update: i64) -> bool {
        atomic_i64_mut_ref(self, index)
            .compare_exchange(expected, update, AtomicOrd::SeqCst, AtomicOrd::SeqCst)
            .is_ok()
    }

    #[inline]
    fn compare_and_exchange_i64(&self, index: usize, expected: i64, update: i64) -> i64 {
        match atomic_i64_mut_ref(self, index).compare_exchange(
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
    fn get_i32_opaque(&self, index: usize) -> i32 {
        atomic_i32_ref(self, index).load(AtomicOrd::Relaxed)
    }

    #[inline]
    fn put_i32_opaque(&self, index: usize, value: i32) {
        atomic_i32_mut_ref(self, index).store(value, AtomicOrd::Relaxed);
    }

    #[inline]
    fn get_i32_acquire(&self, index: usize) -> i32 {
        atomic_i32_ref(self, index).load(AtomicOrd::Acquire)
    }

    #[inline]
    fn put_i32_release(&self, index: usize, value: i32) {
        atomic_i32_mut_ref(self, index).store(value, AtomicOrd::Release);
    }

    #[inline]
    fn put_i32_ordered(&self, index: usize, value: i32) {
        self.put_i32_release(index, value);
    }

    #[inline]
    fn get_i32_volatile(&self, index: usize) -> i32 {
        atomic_i32_ref(self, index).load(AtomicOrd::SeqCst)
    }

    #[inline]
    fn put_i32_volatile(&self, index: usize, value: i32) {
        atomic_i32_mut_ref(self, index).store(value, AtomicOrd::SeqCst);
    }

    /// Non-atomic RMW (`Relaxed` load + wrapping add + `Relaxed` store), matching Java's `addIntOpaque`.
    #[inline]
    fn add_i32_opaque(&self, index: usize, increment: i32) -> i32 {
        let atom = atomic_i32_mut_ref(self, index);
        let prev = atom.load(AtomicOrd::Relaxed);
        atom.store(prev.wrapping_add(increment), AtomicOrd::Relaxed);
        prev
    }

    /// Atomic `fetch_add` with `Release` ordering, matching Java's `addIntRelease`.
    #[inline]
    fn add_i32_release(&self, index: usize, increment: i32) -> i32 {
        atomic_i32_mut_ref(self, index).fetch_add(increment, AtomicOrd::Release)
    }

    #[inline]
    fn add_i32_ordered(&self, index: usize, increment: i32) -> i32 {
        self.add_i32_release(index, increment)
    }

    #[inline]
    fn get_and_add_i32(&self, index: usize, delta: i32) -> i32 {
        atomic_i32_mut_ref(self, index).fetch_add(delta, AtomicOrd::SeqCst)
    }

    #[inline]
    fn get_and_set_i32(&self, index: usize, value: i32) -> i32 {
        atomic_i32_mut_ref(self, index).swap(value, AtomicOrd::SeqCst)
    }

    #[inline]
    fn compare_and_set_i32(&self, index: usize, expected: i32, update: i32) -> bool {
        atomic_i32_mut_ref(self, index)
            .compare_exchange(expected, update, AtomicOrd::SeqCst, AtomicOrd::SeqCst)
            .is_ok()
    }

    #[inline]
    fn compare_and_exchange_i32(&self, index: usize, expected: i32, update: i32) -> i32 {
        match atomic_i32_mut_ref(self, index).compare_exchange(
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
        self.get_i16_volatile(index) as u16
    }

    #[inline]
    fn put_u16_volatile(&self, index: usize, value: u16) {
        self.put_i16_volatile(index, value as i16);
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
        unsafe {
            (&*(self.raw_ptr().add(index) as *const AtomicU8)).store(value, AtomicOrd::SeqCst)
        }
    }

    #[inline]
    fn get_i8_volatile(&self, index: usize) -> i8 {
        self.get_u8_volatile(index) as i8
    }

    #[inline]
    fn put_i8_volatile(&self, index: usize, value: i8) {
        self.put_u8_volatile(index, value as u8);
    }
}

#[inline]
#[track_caller]
fn atomic_i64_ref<B: AtomicBuffer + ?Sized>(buf: &B, index: usize) -> &AtomicI64 {
    buf.atomic_bounds_check(index, SIZE_OF_LONG);
    let ptr = unsafe { buf.raw_ptr().add(index) };
    assert_aligned(ptr as usize, SIZE_OF_LONG);
    unsafe { &*(ptr as *const AtomicI64) }
}

#[inline]
#[track_caller]
fn atomic_i64_mut_ref<B: AtomicBuffer + ?Sized>(buf: &B, index: usize) -> &AtomicI64 {
    buf.assert_writable();
    atomic_i64_ref(buf, index)
}

#[inline]
#[track_caller]
fn atomic_i32_ref<B: AtomicBuffer + ?Sized>(buf: &B, index: usize) -> &AtomicI32 {
    buf.atomic_bounds_check(index, SIZE_OF_INT);
    let ptr = unsafe { buf.raw_ptr().add(index) };
    assert_aligned(ptr as usize, SIZE_OF_INT);
    unsafe { &*(ptr as *const AtomicI32) }
}

#[inline]
#[track_caller]
fn atomic_i32_mut_ref<B: AtomicBuffer + ?Sized>(buf: &B, index: usize) -> &AtomicI32 {
    buf.assert_writable();
    atomic_i32_ref(buf, index)
}

unsafe impl DirectBuffer for [u8] {
    #[inline]
    fn capacity(&self) -> usize {
        self.len()
    }

    #[inline]
    fn as_ptr(&self) -> *const u8 {
        self.as_ptr()
    }
}

unsafe impl MutableDirectBuffer for [u8] {
    #[inline]
    fn as_mut_ptr(&mut self) -> *mut u8 {
        self.as_mut_ptr()
    }
}

unsafe impl DirectBuffer for Vec<u8> {
    #[inline]
    fn capacity(&self) -> usize {
        self.len()
    }

    #[inline]
    fn as_ptr(&self) -> *const u8 {
        self.as_ptr()
    }
}

unsafe impl MutableDirectBuffer for Vec<u8> {
    #[inline]
    fn as_mut_ptr(&mut self) -> *mut u8 {
        self.as_mut_ptr()
    }
}

unsafe impl<const N: usize> DirectBuffer for [u8; N] {
    #[inline]
    fn capacity(&self) -> usize {
        N
    }

    #[inline]
    fn as_ptr(&self) -> *const u8 {
        self.as_slice().as_ptr()
    }
}

unsafe impl<const N: usize> MutableDirectBuffer for [u8; N] {
    #[inline]
    fn as_mut_ptr(&mut self) -> *mut u8 {
        self.as_mut_slice().as_mut_ptr()
    }
}

unsafe impl<T: DirectBuffer + ?Sized> DirectBuffer for &T {
    #[inline]
    fn capacity(&self) -> usize {
        (**self).capacity()
    }

    #[inline]
    fn as_ptr(&self) -> *const u8 {
        (**self).as_ptr()
    }
}

unsafe impl<T: AtomicBuffer + ?Sized> AtomicBuffer for &T {
    #[inline]
    fn capacity(&self) -> usize {
        (**self).capacity()
    }

    #[inline]
    fn raw_ptr(&self) -> *mut u8 {
        (**self).raw_ptr()
    }

    #[inline(always)]
    fn is_writable(&self) -> bool {
        (**self).is_writable()
    }

    #[inline(always)]
    fn assert_writable(&self) {
        (**self).assert_writable();
    }
}

unsafe impl<T: DirectBuffer + ?Sized> DirectBuffer for &mut T {
    #[inline]
    fn capacity(&self) -> usize {
        (**self).capacity()
    }

    #[inline]
    fn as_ptr(&self) -> *const u8 {
        (**self).as_ptr()
    }
}

unsafe impl<T: MutableDirectBuffer + ?Sized> MutableDirectBuffer for &mut T {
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

unsafe impl<T: DirectBuffer + ?Sized> DirectBuffer for Box<T> {
    #[inline]
    fn capacity(&self) -> usize {
        (**self).capacity()
    }

    #[inline]
    fn as_ptr(&self) -> *const u8 {
        (**self).as_ptr()
    }
}

unsafe impl<T: MutableDirectBuffer + ?Sized> MutableDirectBuffer for Box<T> {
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

unsafe impl<T: AtomicBuffer + ?Sized> AtomicBuffer for Box<T> {
    #[inline]
    fn capacity(&self) -> usize {
        (**self).capacity()
    }

    #[inline]
    fn raw_ptr(&self) -> *mut u8 {
        (**self).raw_ptr()
    }

    #[inline(always)]
    fn is_writable(&self) -> bool {
        (**self).is_writable()
    }

    #[inline(always)]
    fn assert_writable(&self) {
        (**self).assert_writable();
    }
}

unsafe impl<T: DirectBuffer + ?Sized> DirectBuffer for Arc<T> {
    #[inline]
    fn capacity(&self) -> usize {
        (**self).capacity()
    }

    #[inline]
    fn as_ptr(&self) -> *const u8 {
        (**self).as_ptr()
    }
}

unsafe impl<T: AtomicBuffer + ?Sized> AtomicBuffer for Arc<T> {
    #[inline]
    fn capacity(&self) -> usize {
        (**self).capacity()
    }

    #[inline]
    fn raw_ptr(&self) -> *mut u8 {
        (**self).raw_ptr()
    }

    #[inline(always)]
    fn is_writable(&self) -> bool {
        (**self).is_writable()
    }

    #[inline(always)]
    fn assert_writable(&self) {
        (**self).assert_writable();
    }
}
