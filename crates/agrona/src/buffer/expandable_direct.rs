use alloc::alloc::{alloc_zeroed, dealloc, realloc, Layout};
use core::cmp::Ordering;
use core::hash::{Hash, Hasher};
use core::ops::{Deref, DerefMut};
use core::ptr::NonNull;

use crate::bit_util::CACHE_LINE_LENGTH;
use crate::buffer::{compare_slices_signed, DirectBuffer, MutableDirectBuffer};

/// Cache-line aligned expandable off-heap buffer growing by 1.5× matching
/// `org.agrona.ExpandableDirectByteBuffer`, freeing old allocations immediately via RAII.
#[derive(Debug)]
pub struct ExpandableDirectByteBuffer {
    ptr: NonNull<u8>,
    capacity: usize,
}

unsafe impl Send for ExpandableDirectByteBuffer {}
unsafe impl Sync for ExpandableDirectByteBuffer {}

impl ExpandableDirectByteBuffer {
    pub const MAX_BUFFER_LENGTH: usize = i32::MAX as usize - 8;
    pub const INITIAL_CAPACITY: usize = 128;
    const ALIGNMENT: usize = CACHE_LINE_LENGTH;

    #[inline]
    pub fn new() -> Self {
        Self::with_capacity(Self::INITIAL_CAPACITY)
    }

    pub fn with_capacity(initial_capacity: usize) -> Self {
        if initial_capacity == 0 {
            // SAFETY: `Self::ALIGNMENT` is 64 (non-zero).
            let dangling = unsafe { NonNull::new_unchecked(Self::ALIGNMENT as *mut u8) };
            return Self {
                ptr: dangling,
                capacity: 0,
            };
        }
        assert!(
            initial_capacity <= Self::MAX_BUFFER_LENGTH,
            "initial_capacity={initial_capacity} exceeds MAX_BUFFER_LENGTH={}",
            Self::MAX_BUFFER_LENGTH
        );
        let layout =
            Layout::from_size_align(initial_capacity, Self::ALIGNMENT).expect("valid layout");
        let raw = unsafe { alloc_zeroed(layout) };
        let ptr = NonNull::new(raw).expect("OOM allocating ExpandableDirectByteBuffer");
        Self {
            ptr,
            capacity: initial_capacity,
        }
    }

    #[cold]
    #[inline(never)]
    fn grow(&mut self, index: usize, length: usize) {
        let required = index.checked_add(length).unwrap_or_else(|| {
            panic!("index={index} + length={length} overflows capacity")
        });
        if required > Self::MAX_BUFFER_LENGTH {
            panic!(
                "index={index} length={length} exceeds MAX_BUFFER_LENGTH={}",
                Self::MAX_BUFFER_LENGTH
            );
        }
        let mut new_cap = self.capacity.max(2);
        while new_cap < required {
            new_cap = new_cap
                .saturating_add(new_cap >> 1)
                .min(Self::MAX_BUFFER_LENGTH);
        }
        let new_ptr = if self.capacity == 0 {
            let layout = Layout::from_size_align(new_cap, Self::ALIGNMENT).expect("valid layout");
            unsafe { alloc_zeroed(layout) }
        } else {
            let old_layout =
                Layout::from_size_align(self.capacity, Self::ALIGNMENT).expect("valid layout");
            let raw = unsafe { realloc(self.ptr.as_ptr(), old_layout, new_cap) };
            if !raw.is_null() {
                unsafe {
                    core::ptr::write_bytes(raw.add(self.capacity), 0, new_cap - self.capacity);
                }
            }
            raw
        };
        self.ptr = NonNull::new(new_ptr).expect("OOM growing ExpandableDirectByteBuffer");
        self.capacity = new_cap;
    }
}

impl Default for ExpandableDirectByteBuffer {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for ExpandableDirectByteBuffer {
    fn drop(&mut self) {
        if self.capacity > 0 {
            unsafe {
                let layout = Layout::from_size_align_unchecked(self.capacity, Self::ALIGNMENT);
                dealloc(self.ptr.as_ptr(), layout);
            }
        }
    }
}

impl Clone for ExpandableDirectByteBuffer {
    fn clone(&self) -> Self {
        let mut copy = Self::with_capacity(self.capacity);
        if self.capacity > 0 {
            copy.as_mut_slice().copy_from_slice(self.as_slice());
        }
        copy
    }
}

impl DirectBuffer for ExpandableDirectByteBuffer {
    #[inline]
    fn capacity(&self) -> usize {
        self.capacity
    }

    #[inline]
    fn as_ptr(&self) -> *const u8 {
        self.ptr.as_ptr()
    }
}

impl MutableDirectBuffer for ExpandableDirectByteBuffer {
    #[inline]
    fn is_expandable(&self) -> bool {
        true
    }

    #[inline]
    fn as_mut_ptr(&mut self) -> *mut u8 {
        self.ptr.as_ptr()
    }

    #[inline]
    fn ensure_capacity(&mut self, index: usize, length: usize) {
        match index.checked_add(length) {
            Some(end) if end <= self.capacity => {}
            _ => self.grow(index, length),
        }
    }
}

impl PartialEq for ExpandableDirectByteBuffer {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl Eq for ExpandableDirectByteBuffer {}

impl PartialOrd for ExpandableDirectByteBuffer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ExpandableDirectByteBuffer {
    fn cmp(&self, other: &Self) -> Ordering {
        compare_slices_signed(self.as_slice(), other.as_slice())
    }
}

impl Hash for ExpandableDirectByteBuffer {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_slice().hash(state);
    }
}

impl AsRef<[u8]> for ExpandableDirectByteBuffer {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl AsMut<[u8]> for ExpandableDirectByteBuffer {
    #[inline]
    fn as_mut(&mut self) -> &mut [u8] {
        self.as_mut_slice()
    }
}

impl Deref for ExpandableDirectByteBuffer {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl DerefMut for ExpandableDirectByteBuffer {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8] {
        self.as_mut_slice()
    }
}
