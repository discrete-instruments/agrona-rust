use core::cmp::Ordering;
use core::hash::{Hash, Hasher};
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
use core::ptr::NonNull;

use crate::buffer::{
    check_bounds, compare_slices_signed, AtomicBuffer, DirectBuffer, MutableDirectBuffer,
    ATOMIC_ALIGNMENT,
};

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
        // SAFETY: `Self::ALIGNMENT` is 8 (non-zero).
        let aligned_dangling = unsafe { NonNull::new_unchecked(Self::ALIGNMENT as *mut u8) };
        Self {
            ptr: aligned_dangling,
            capacity: 0,
        }
    }

    /// Re-wraps this handle over `[0 .. buf.capacity()]` of another buffer.
    ///
    /// # Safety
    /// Caller must ensure `buf` outlives all uses of this `UnsafeBuffer` and respects Rust aliasing.
    #[inline]
    pub unsafe fn wrap_buffer(&mut self, buf: &dyn DirectBuffer) {
        self.wrap_raw(buf.as_ptr() as *mut u8, buf.capacity());
    }

    /// Re-wraps this handle over `[offset .. offset + length]` of another buffer.
    ///
    /// # Safety
    /// Caller must ensure `buf` outlives all uses of this `UnsafeBuffer` and respects Rust aliasing.
    #[inline]
    pub unsafe fn wrap_buffer_range(&mut self, buf: &dyn DirectBuffer, offset: usize, length: usize) {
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
    /// If `capacity > 0`, `ptr` must be non-null and valid for reads/writes (and concurrent atomic
    /// accesses if used via [`AtomicBuffer`]) for `capacity` bytes for the lifetime of this handle.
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
            // SAFETY: `offset + length <= self.capacity` checked above.
            unsafe { Self::from_raw_parts(self.ptr.as_ptr().add(offset), length) }
        }
    }

    #[inline]
    pub fn wrap_slice(slice: &[u8]) -> UnsafeBufferRef<'_> {
        UnsafeBufferRef {
            inner: if slice.is_empty() {
                Self::empty()
            } else {
                Self {
                    // SAFETY: non-empty slice has non-null pointer.
                    ptr: unsafe { NonNull::new_unchecked(slice.as_ptr() as *mut u8) },
                    capacity: slice.len(),
                }
            },
            _marker: PhantomData,
        }
    }

    #[inline]
    pub fn wrap_slice_mut(slice: &mut [u8]) -> UnsafeBufferMut<'_> {
        UnsafeBufferMut {
            inner: if slice.is_empty() {
                Self::empty()
            } else {
                Self {
                    // SAFETY: non-empty slice has non-null pointer.
                    ptr: unsafe { NonNull::new_unchecked(slice.as_mut_ptr()) },
                    capacity: slice.len(),
                }
            },
            _marker: PhantomData,
        }
    }
}

impl Default for UnsafeBuffer {
    #[inline]
    fn default() -> Self {
        Self::empty()
    }
}

impl DirectBuffer for UnsafeBuffer {
    #[inline]
    fn capacity(&self) -> usize {
        self.capacity
    }

    #[inline]
    fn as_ptr(&self) -> *const u8 {
        self.ptr.as_ptr()
    }
}

impl MutableDirectBuffer for UnsafeBuffer {
    #[inline]
    fn as_mut_ptr(&mut self) -> *mut u8 {
        self.ptr.as_ptr()
    }
}

impl AtomicBuffer for UnsafeBuffer {
    #[inline]
    fn raw_ptr(&self) -> *mut u8 {
        self.ptr.as_ptr()
    }
}

impl PartialEq for UnsafeBuffer {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl Eq for UnsafeBuffer {}

impl PartialOrd for UnsafeBuffer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for UnsafeBuffer {
    fn cmp(&self, other: &Self) -> Ordering {
        compare_slices_signed(self.as_slice(), other.as_slice())
    }
}

impl Hash for UnsafeBuffer {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_slice().hash(state);
    }
}

/// Lifetime-bound read-only wrapper around `&'a [u8]`.
#[derive(Debug, Clone, Copy)]
pub struct UnsafeBufferRef<'a> {
    inner: UnsafeBuffer,
    _marker: PhantomData<&'a [u8]>,
}

impl<'a> UnsafeBufferRef<'a> {
    #[inline]
    pub fn new(slice: &'a [u8]) -> Self {
        UnsafeBuffer::wrap_slice(slice)
    }
}

impl DirectBuffer for UnsafeBufferRef<'_> {
    #[inline]
    fn capacity(&self) -> usize {
        self.inner.capacity()
    }

    #[inline]
    fn as_ptr(&self) -> *const u8 {
        self.inner.as_ptr()
    }
}

impl PartialEq for UnsafeBufferRef<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl Eq for UnsafeBufferRef<'_> {}

impl PartialOrd for UnsafeBufferRef<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for UnsafeBufferRef<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        compare_slices_signed(self.as_slice(), other.as_slice())
    }
}

impl Hash for UnsafeBufferRef<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_slice().hash(state);
    }
}

impl AsRef<[u8]> for UnsafeBufferRef<'_> {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl Deref for UnsafeBufferRef<'_> {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl<'a> From<&'a [u8]> for UnsafeBufferRef<'a> {
    #[inline]
    fn from(slice: &'a [u8]) -> Self {
        Self::new(slice)
    }
}

/// Lifetime-bound mutable wrapper around `&'a mut [u8]`.
#[derive(Debug)]
pub struct UnsafeBufferMut<'a> {
    inner: UnsafeBuffer,
    _marker: PhantomData<&'a mut [u8]>,
}

impl<'a> UnsafeBufferMut<'a> {
    #[inline]
    pub fn new(slice: &'a mut [u8]) -> Self {
        UnsafeBuffer::wrap_slice_mut(slice)
    }
}

impl DirectBuffer for UnsafeBufferMut<'_> {
    #[inline]
    fn capacity(&self) -> usize {
        DirectBuffer::capacity(&self.inner)
    }

    #[inline]
    fn as_ptr(&self) -> *const u8 {
        self.inner.as_ptr()
    }
}

impl MutableDirectBuffer for UnsafeBufferMut<'_> {
    #[inline]
    fn as_mut_ptr(&mut self) -> *mut u8 {
        self.inner.as_mut_ptr()
    }
}

impl AtomicBuffer for UnsafeBufferMut<'_> {
    #[inline]
    fn raw_ptr(&self) -> *mut u8 {
        self.inner.raw_ptr()
    }
}

impl PartialEq for UnsafeBufferMut<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl Eq for UnsafeBufferMut<'_> {}

impl PartialOrd for UnsafeBufferMut<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for UnsafeBufferMut<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        compare_slices_signed(self.as_slice(), other.as_slice())
    }
}

impl Hash for UnsafeBufferMut<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_slice().hash(state);
    }
}

impl AsRef<[u8]> for UnsafeBufferMut<'_> {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl AsMut<[u8]> for UnsafeBufferMut<'_> {
    #[inline]
    fn as_mut(&mut self) -> &mut [u8] {
        self.as_mut_slice()
    }
}

impl Deref for UnsafeBufferMut<'_> {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl DerefMut for UnsafeBufferMut<'_> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8] {
        self.as_mut_slice()
    }
}

impl<'a> From<&'a mut [u8]> for UnsafeBufferMut<'a> {
    #[inline]
    fn from(slice: &'a mut [u8]) -> Self {
        Self::new(slice)
    }
}
