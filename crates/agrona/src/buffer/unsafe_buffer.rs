use core::ops::{Deref, DerefMut};
use core::ptr::NonNull;

use crate::buffer::{
    check_bounds, impl_buffer_cmp_hash, AtomicBuffer, DirectBuffer, MutableDirectBuffer,
    ATOMIC_ALIGNMENT,
};

#[repr(align(8))]
struct Align8;

/// Raw pointer-backed non-owning view implementing [`DirectBuffer`], [`MutableDirectBuffer`], and
/// [`AtomicBuffer`].
#[derive(Debug, Clone, Copy)]
pub struct UnsafeBuffer {
    ptr: NonNull<u8>,
    capacity: usize,
}

unsafe impl Send for UnsafeBuffer {}
unsafe impl Sync for UnsafeBuffer {}

impl UnsafeBuffer {
    pub const ALIGNMENT: usize = ATOMIC_ALIGNMENT;

    /// Creates an empty zero-capacity buffer (aligned to `Self::ALIGNMENT`).
    #[inline]
    pub const fn empty() -> Self {
        Self {
            ptr: NonNull::<Align8>::dangling().cast(),
            capacity: 0,
        }
    }

    /// Re-wraps this handle over `[0 .. buf.capacity()]` of another buffer.
    ///
    /// # Safety
    /// Caller must ensure `buf` outlives all uses of this `UnsafeBuffer`, has writable provenance
    /// if mutated or written atomically (this wrapper does not preserve `assert_writable`), and
    /// respects Rust aliasing across any `Copy`/`slice` duplicates.
    #[inline]
    pub unsafe fn wrap_buffer(&mut self, buf: &dyn DirectBuffer) {
        self.wrap_raw(buf.as_ptr() as *mut u8, buf.capacity());
    }

    /// Re-wraps this handle over `[offset .. offset + length]` of another buffer.
    ///
    /// # Safety
    /// Same safety invariants as [`Self::wrap_buffer`].
    #[inline]
    pub unsafe fn wrap_buffer_range(
        &mut self,
        buf: &dyn DirectBuffer,
        offset: usize,
        length: usize,
    ) {
        check_bounds(offset, length, buf.capacity());
        if length == 0 {
            *self = Self::empty();
        } else {
            self.wrap_raw(buf.as_ptr().add(offset) as *mut u8, length);
        }
    }

    /// Wraps a raw memory region of `capacity` bytes.
    ///
    /// # Safety
    /// If `capacity > 0`, `ptr` must be non-null, have writable provenance for any mutating or
    /// atomic write operations, and remain valid for `capacity` bytes for the lifetime of this
    /// handle and all `Copy`/`slice` duplicates while upholding Rust aliasing rules.
    #[inline]
    pub unsafe fn from_raw_parts(ptr: *mut u8, capacity: usize) -> Self {
        if capacity == 0 {
            Self::empty()
        } else {
            Self {
                ptr: NonNull::new(ptr).expect("non-null pointer required for non-zero capacity"),
                capacity,
            }
        }
    }

    /// Re-wraps this handle over a raw memory region.
    ///
    /// # Safety
    /// Same safety invariants as [`Self::from_raw_parts`].
    #[inline]
    pub unsafe fn wrap_raw(&mut self, ptr: *mut u8, capacity: usize) {
        *self = Self::from_raw_parts(ptr, capacity);
    }

    /// Returns a sub-view `[offset .. offset + length]`.
    #[inline]
    pub fn slice(&self, offset: usize, length: usize) -> Self {
        check_bounds(offset, length, self.capacity);
        if length == 0 {
            Self::empty()
        } else {
            Self {
                // SAFETY: `offset + length <= self.capacity` and `self.ptr` is non-null.
                ptr: unsafe { NonNull::new_unchecked(self.ptr.as_ptr().add(offset)) },
                capacity: length,
            }
        }
    }

    #[inline]
    pub const fn wrap_slice(slice: &[u8]) -> UnsafeBufferRef<'_> {
        UnsafeBufferRef { slice }
    }

    #[inline]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    #[inline]
    pub fn wrap_slice_mut(slice: &mut [u8]) -> UnsafeBufferMut<'_> {
        UnsafeBufferMut { slice }
    }
}

impl Default for UnsafeBuffer {
    #[inline]
    fn default() -> Self {
        Self::empty()
    }
}

unsafe impl DirectBuffer for UnsafeBuffer {
    #[inline]
    fn capacity(&self) -> usize {
        self.capacity
    }

    #[inline]
    fn as_ptr(&self) -> *const u8 {
        self.ptr.as_ptr()
    }
}

unsafe impl MutableDirectBuffer for UnsafeBuffer {
    #[inline]
    fn as_mut_ptr(&mut self) -> *mut u8 {
        self.ptr.as_ptr()
    }
}

unsafe impl AtomicBuffer for UnsafeBuffer {
    #[inline]
    fn capacity(&self) -> usize {
        self.capacity
    }

    #[inline]
    fn raw_ptr(&self) -> *mut u8 {
        self.ptr.as_ptr()
    }
}

impl_buffer_cmp_hash!(UnsafeBuffer);

/// Lifetime-bound read-only wrapper around `&'a [u8]`.
#[derive(Debug, Clone, Copy)]
pub struct UnsafeBufferRef<'a> {
    slice: &'a [u8],
}

impl<'a> UnsafeBufferRef<'a> {
    #[inline]
    pub const fn empty() -> Self {
        Self { slice: &[] }
    }

    #[inline]
    pub const fn new(slice: &'a [u8]) -> Self {
        Self { slice }
    }
}

unsafe impl DirectBuffer for UnsafeBufferRef<'_> {
    #[inline]
    fn capacity(&self) -> usize {
        self.slice.len()
    }

    #[inline]
    fn as_ptr(&self) -> *const u8 {
        self.slice.as_ptr()
    }
}

impl_buffer_cmp_hash!(UnsafeBufferRef<'_>);

impl AsRef<[u8]> for UnsafeBufferRef<'_> {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.slice
    }
}

impl Deref for UnsafeBufferRef<'_> {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        self.slice
    }
}

impl<'a> From<&'a [u8]> for UnsafeBufferRef<'a> {
    #[inline]
    fn from(slice: &'a [u8]) -> Self {
        Self::new(slice)
    }
}

/// Lifetime-bound exclusive mutable wrapper around `&'a mut [u8]`.
#[derive(Debug)]
pub struct UnsafeBufferMut<'a> {
    slice: &'a mut [u8],
}

impl<'a> UnsafeBufferMut<'a> {
    #[inline]
    pub fn new(slice: &'a mut [u8]) -> Self {
        Self { slice }
    }
}

unsafe impl DirectBuffer for UnsafeBufferMut<'_> {
    #[inline]
    fn capacity(&self) -> usize {
        self.slice.len()
    }

    #[inline]
    fn as_ptr(&self) -> *const u8 {
        self.slice.as_ptr()
    }
}

unsafe impl MutableDirectBuffer for UnsafeBufferMut<'_> {
    #[inline]
    fn as_mut_ptr(&mut self) -> *mut u8 {
        self.slice.as_mut_ptr()
    }
}

impl_buffer_cmp_hash!(UnsafeBufferMut<'_>);

impl AsRef<[u8]> for UnsafeBufferMut<'_> {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.slice
    }
}

impl AsMut<[u8]> for UnsafeBufferMut<'_> {
    #[inline]
    fn as_mut(&mut self) -> &mut [u8] {
        self.slice
    }
}

impl Deref for UnsafeBufferMut<'_> {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        self.slice
    }
}

impl DerefMut for UnsafeBufferMut<'_> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8] {
        self.slice
    }
}

impl<'a> From<&'a mut [u8]> for UnsafeBufferMut<'a> {
    #[inline]
    fn from(slice: &'a mut [u8]) -> Self {
        Self::new(slice)
    }
}
