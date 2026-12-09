use alloc::alloc::{alloc, alloc_zeroed, dealloc, Layout};
use alloc::{format, string::ToString};
use core::ops::{Deref, DerefMut};
use core::ptr::NonNull;

use crate::bit_util::{BitUtil, CACHE_LINE_LENGTH};
use crate::buffer::{
    impl_buffer_cmp_hash, AtomicBuffer, DirectBuffer, MutableDirectBuffer, UnsafeBuffer,
};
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
        Self::with_alignment(capacity, Self::DEFAULT_ALIGNMENT).expect("valid default alignment")
    }

    /// Allocates `capacity` zeroed bytes aligned to `alignment` (must be power of two >= 8).
    pub fn with_alignment(capacity: usize, alignment: usize) -> Result<Self, AgronaError> {
        Self::alloc_internal(capacity, alignment, true)
    }

    fn alloc_internal(
        capacity: usize,
        alignment: usize,
        zeroed: bool,
    ) -> Result<Self, AgronaError> {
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
        let raw = unsafe {
            if zeroed {
                alloc_zeroed(layout)
            } else {
                alloc(layout)
            }
        };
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
        let buf = Self::alloc_internal(data.len(), Self::DEFAULT_ALIGNMENT, false)
            .expect("valid default alignment");
        if !data.is_empty() {
            // SAFETY: `buf` has `data.len()` uninitialized writable bytes; `copy_nonoverlapping`
            // initializes all of them before returning.
            unsafe {
                core::ptr::copy_nonoverlapping(data.as_ptr(), buf.ptr.as_ptr(), data.len());
            }
        }
        buf
    }

    /// Converts this exclusive buffer into a thread-safe [`AtomicAlignedBuffer`].
    #[inline]
    pub fn into_atomic(self) -> AtomicAlignedBuffer {
        AtomicAlignedBuffer(self)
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
        let copy = Self::alloc_internal(self.capacity, self.alignment, false)
            .expect("valid existing alignment");
        if self.capacity > 0 {
            // SAFETY: `copy` has `self.capacity` writable bytes; `self.ptr` is distinct.
            unsafe {
                core::ptr::copy_nonoverlapping(self.ptr.as_ptr(), copy.ptr.as_ptr(), self.capacity);
            }
        }
        copy
    }
}

unsafe impl DirectBuffer for AlignedBuffer {
    #[inline]
    fn capacity(&self) -> usize {
        self.capacity
    }

    #[inline]
    fn as_ptr(&self) -> *const u8 {
        self.ptr.as_ptr()
    }
}

unsafe impl MutableDirectBuffer for AlignedBuffer {
    #[inline]
    fn as_mut_ptr(&mut self) -> *mut u8 {
        self.ptr.as_ptr()
    }
}

impl_buffer_cmp_hash!(AlignedBuffer);

impl Default for AlignedBuffer {
    fn default() -> Self {
        Self::new(0)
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

/// Shared, cache-line aligned off-heap buffer implementing [`AtomicBuffer`] without exposing
/// `&self` plain `&[u8]` aliasing.
#[derive(Debug)]
pub struct AtomicAlignedBuffer(AlignedBuffer);

unsafe impl Send for AtomicAlignedBuffer {}
unsafe impl Sync for AtomicAlignedBuffer {}

impl AtomicAlignedBuffer {
    pub const DEFAULT_ALIGNMENT: usize = AlignedBuffer::DEFAULT_ALIGNMENT;

    #[inline]
    pub fn new(capacity: usize) -> Self {
        Self(AlignedBuffer::new(capacity))
    }

    #[inline]
    pub fn with_alignment(capacity: usize, alignment: usize) -> Result<Self, AgronaError> {
        AlignedBuffer::with_alignment(capacity, alignment).map(Self)
    }

    #[inline]
    pub fn from_slice(data: &[u8]) -> Self {
        Self(AlignedBuffer::from_slice(data))
    }

    #[inline]
    pub fn from_aligned(buf: AlignedBuffer) -> Self {
        Self(buf)
    }

    #[inline]
    pub fn into_aligned(self) -> AlignedBuffer {
        self.0
    }

    #[inline]
    pub fn alignment(&self) -> usize {
        self.0.alignment()
    }

    #[inline]
    pub fn as_slice_mut(&mut self) -> &[u8] {
        self.0.as_slice()
    }

    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        self.0.as_mut_slice()
    }

    /// Returns a non-owning [`UnsafeBuffer`] view over this buffer's memory.
    ///
    /// # Safety
    /// Caller must ensure `self` outlives all uses of the returned `UnsafeBuffer` and respects Rust
    /// aliasing and atomic concurrency rules.
    #[inline]
    pub unsafe fn as_unsafe_buffer(&self) -> UnsafeBuffer {
        self.0.as_unsafe_buffer()
    }
}

impl Default for AtomicAlignedBuffer {
    #[inline]
    fn default() -> Self {
        Self::new(0)
    }
}

impl Clone for AtomicAlignedBuffer {
    fn clone(&self) -> Self {
        let copy = AlignedBuffer::alloc_internal(self.0.capacity, self.0.alignment, false)
            .expect("valid existing alignment");
        if copy.capacity > 0 {
            let src = self.0.ptr.as_ptr() as *const core::sync::atomic::AtomicU8;
            let dst = copy.ptr.as_ptr();
            // SAFETY: `src` is valid for `copy.capacity` initialized bytes and read atomically;
            // `dst` is a distinct, freshly allocated region of `copy.capacity` writable bytes.
            // Raw pointer writes avoid constructing `&mut [u8]` over uninitialized memory.
            unsafe {
                for i in 0..copy.capacity {
                    dst.add(i)
                        .write((&*src.add(i)).load(core::sync::atomic::Ordering::Relaxed));
                }
            }
        }
        Self(copy)
    }
}

unsafe impl AtomicBuffer for AtomicAlignedBuffer {
    #[inline]
    fn capacity(&self) -> usize {
        self.0.capacity
    }

    #[inline]
    fn raw_ptr(&self) -> *mut u8 {
        self.0.ptr.as_ptr()
    }
}

impl From<AlignedBuffer> for AtomicAlignedBuffer {
    #[inline]
    fn from(buf: AlignedBuffer) -> Self {
        Self(buf)
    }
}

impl From<AtomicAlignedBuffer> for AlignedBuffer {
    #[inline]
    fn from(buf: AtomicAlignedBuffer) -> Self {
        buf.0
    }
}
