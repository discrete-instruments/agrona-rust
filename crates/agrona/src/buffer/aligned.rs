use alloc::alloc::{alloc_zeroed, dealloc, Layout};
use alloc::{format, string::ToString};
use core::cmp::Ordering;
use core::hash::{Hash, Hasher};
use core::ops::{Deref, DerefMut};
use core::ptr::NonNull;

use crate::bit_util::{BitUtil, CACHE_LINE_LENGTH};
use crate::buffer::{compare_slices_signed, AtomicBuffer, DirectBuffer, MutableDirectBuffer, UnsafeBuffer};
use crate::error::AgronaError;

/// Exact-size, zero-initialized, cache-line aligned off-heap buffer with RAII deallocation.
///
/// Unlike Java's `BufferUtil.allocateDirectAligned`, this allocates exact `capacity` bytes at
/// `alignment` without wasting an extra `alignment` bytes of padding.
///
/// # Example
/// ```
/// use agrona::buffer::{AlignedBuffer, DirectBuffer, MutableDirectBuffer};
///
/// let mut buf = AlignedBuffer::new(64);
/// buf.put_i64(0, 0x0102_0304_0506_0708);
/// assert_eq!(buf.get_i64(0), 0x0102_0304_0506_0708);
/// ```
#[derive(Debug)]
pub struct AlignedBuffer {
    ptr: NonNull<u8>,
    capacity: usize,
    alignment: usize,
}

unsafe impl Send for AlignedBuffer {}
unsafe impl Sync for AlignedBuffer {}

impl AlignedBuffer {
    pub const DEFAULT_ALIGNMENT: usize = CACHE_LINE_LENGTH;

    /// Allocates `capacity` zeroed bytes aligned to 64 bytes (cache-line aligned).
    pub fn new(capacity: usize) -> Self {
        Self::with_alignment(capacity, Self::DEFAULT_ALIGNMENT)
            .expect("valid default alignment")
    }

    /// Allocates `capacity` zeroed bytes aligned to `alignment` (must be power of two >= 8).
    pub fn with_alignment(capacity: usize, alignment: usize) -> Result<Self, AgronaError> {
        if !BitUtil::is_power_of_two_usize(alignment) || alignment < 8 {
            return Err(AgronaError::InvalidArgument(format!(
                "alignment must be a power of 2 >= 8: alignment={alignment}"
            )));
        }
        if capacity == 0 {
            // SAFETY: `alignment` is a non-zero power of two >= 8.
            let dangling = unsafe { NonNull::new_unchecked(alignment as *mut u8) };
            return Ok(Self {
                ptr: dangling,
                capacity: 0,
                alignment,
            });
        }
        let layout = Layout::from_size_align(capacity, alignment)
            .map_err(|e| AgronaError::InvalidArgument(e.to_string()))?;
        // SAFETY: layout size > 0 and alignment is valid power of 2.
        let raw = unsafe { alloc_zeroed(layout) };
        let ptr = NonNull::new(raw).ok_or_else(|| {
            AgronaError::InvalidState(format!(
                "failed to allocate aligned buffer of {capacity} bytes"
            ))
        })?;
        Ok(Self {
            ptr,
            capacity,
            alignment,
        })
    }

    /// Creates an aligned copy of `data` with 64-byte alignment.
    pub fn from_slice(data: &[u8]) -> Self {
        let mut buf = Self::new(data.len());
        if !data.is_empty() {
            buf.as_mut_slice().copy_from_slice(data);
        }
        buf
    }

    #[inline]
    pub fn alignment(&self) -> usize {
        self.alignment
    }

    /// Returns a non-owning [`UnsafeBuffer`] view over this buffer's memory.
    ///
    /// # Safety
    ///
    /// The returned `UnsafeBuffer` does not carry a lifetime tying it to `self`.
    /// Caller must ensure `self` outlives all uses of the returned `UnsafeBuffer`,
    /// and must not create aliasing mutable/immutable references across the view
    /// that violate Rust's aliasing rules.
    #[inline]
    pub unsafe fn as_unsafe_buffer(&self) -> UnsafeBuffer {
        // SAFETY: `self.ptr` is valid for `self.capacity` bytes.
        UnsafeBuffer::from_raw_parts(self.ptr.as_ptr(), self.capacity)
    }
}

impl Drop for AlignedBuffer {
    fn drop(&mut self) {
        if self.capacity > 0 {
            // SAFETY: layout matches allocation in `with_alignment`.
            unsafe {
                let layout = Layout::from_size_align_unchecked(self.capacity, self.alignment);
                dealloc(self.ptr.as_ptr(), layout);
            }
        }
    }
}

impl Clone for AlignedBuffer {
    fn clone(&self) -> Self {
        let mut copy = Self::with_alignment(self.capacity, self.alignment)
            .expect("valid existing alignment");
        if self.capacity > 0 {
            copy.as_mut_slice().copy_from_slice(self.as_slice());
        }
        copy
    }
}

impl DirectBuffer for AlignedBuffer {
    #[inline]
    fn capacity(&self) -> usize {
        self.capacity
    }

    #[inline]
    fn as_ptr(&self) -> *const u8 {
        self.ptr.as_ptr()
    }
}

impl MutableDirectBuffer for AlignedBuffer {
    #[inline]
    fn as_mut_ptr(&mut self) -> *mut u8 {
        self.ptr.as_ptr()
    }
}

impl AtomicBuffer for AlignedBuffer {
    #[inline]
    fn raw_ptr(&self) -> *mut u8 {
        self.ptr.as_ptr()
    }
}

impl PartialEq for AlignedBuffer {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl Eq for AlignedBuffer {}

impl PartialOrd for AlignedBuffer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Default for AlignedBuffer {
    fn default() -> Self {
        Self::new(0)
    }
}

impl Hash for AlignedBuffer {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_slice().hash(state);
    }
}

impl AsRef<[u8]> for AlignedBuffer {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl AsMut<[u8]> for AlignedBuffer {
    #[inline]
    fn as_mut(&mut self) -> &mut [u8] {
        self.as_mut_slice()
    }
}

impl Deref for AlignedBuffer {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl DerefMut for AlignedBuffer {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8] {
        self.as_mut_slice()
    }
}

impl From<&[u8]> for AlignedBuffer {
    fn from(slice: &[u8]) -> Self {
        Self::from_slice(slice)
    }
}

impl Ord for AlignedBuffer {
    fn cmp(&self, other: &Self) -> Ordering {
        compare_slices_signed(self.as_slice(), other.as_slice())
    }
}
