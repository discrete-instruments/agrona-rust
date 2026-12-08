use core::cmp::Ordering;
use core::marker::PhantomData;
use core::ptr::NonNull;

use crate::buffer::{check_bounds, AtomicBuffer, DirectBuffer, MutableDirectBuffer};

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
    /// Creates an empty zero-capacity buffer.
    #[inline]
    pub const fn empty() -> Self {
        Self {
            ptr: NonNull::dangling(),
            capacity: 0,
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
            inner: Self {
                ptr: NonNull::new(slice.as_ptr() as *mut u8).unwrap_or(NonNull::dangling()),
                capacity: slice.len(),
            },
            _marker: PhantomData,
        }
    }

    #[inline]
    pub fn wrap_slice_mut(slice: &mut [u8]) -> UnsafeBufferMut<'_> {
        UnsafeBufferMut {
            inner: Self {
                ptr: NonNull::new(slice.as_mut_ptr()).unwrap_or(NonNull::dangling()),
                capacity: slice.len(),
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
        self.compare_signed(other)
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
