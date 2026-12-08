use alloc::vec;
use alloc::vec::Vec;
use core::cmp::Ordering;
use core::hash::{Hash, Hasher};
use core::ops::{Deref, DerefMut};

use crate::buffer::{compare_slices_signed, DirectBuffer, MutableDirectBuffer};

/// Heap-backed expandable buffer growing by 1.5× matching `org.agrona.ExpandableArrayBuffer`.
#[derive(Debug, Clone)]
pub struct ExpandableArrayBuffer {
    data: Vec<u8>,
}

impl ExpandableArrayBuffer {
    pub const MAX_ARRAY_LENGTH: usize = i32::MAX as usize - 8;
    pub const INITIAL_CAPACITY: usize = 128;

    #[inline]
    pub fn new() -> Self {
        Self::with_capacity(Self::INITIAL_CAPACITY)
    }

    #[inline]
    pub fn with_capacity(initial_capacity: usize) -> Self {
        assert!(
            initial_capacity <= Self::MAX_ARRAY_LENGTH,
            "initial_capacity={initial_capacity} exceeds MAX_ARRAY_LENGTH={}",
            Self::MAX_ARRAY_LENGTH
        );
        Self {
            data: vec![0u8; initial_capacity],
        }
    }

    #[inline]
    pub fn into_vec(self) -> Vec<u8> {
        self.data
    }

    #[inline]
    pub fn byte_array(&self) -> &[u8] {
        &self.data
    }

    #[inline]
    pub fn byte_array_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }

    #[cold]
    #[inline(never)]
    fn grow(&mut self, index: usize, length: usize) {
        let required = index.checked_add(length).unwrap_or_else(|| {
            panic!("index={index} + length={length} overflows capacity")
        });
        if required > Self::MAX_ARRAY_LENGTH {
            panic!(
                "index={index} length={length} exceeds MAX_ARRAY_LENGTH={}",
                Self::MAX_ARRAY_LENGTH
            );
        }
        let mut new_cap = self.data.len().max(2);
        while new_cap < required {
            new_cap = new_cap.saturating_add(new_cap >> 1).min(Self::MAX_ARRAY_LENGTH);
        }
        self.data.resize(new_cap, 0);
    }
}

impl Default for ExpandableArrayBuffer {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl DirectBuffer for ExpandableArrayBuffer {
    #[inline]
    fn capacity(&self) -> usize {
        self.data.len()
    }

    #[inline]
    fn as_ptr(&self) -> *const u8 {
        self.data.as_ptr()
    }

    #[inline]
    fn check_limit(&self, limit: usize) {
        if limit > self.data.len() {
            // Read-only `check_limit` on DirectBuffer checks without expanding; mutable
            // callers use `ensure_capacity(limit, 0)` or `check_limit_mut`.
            super::panic_oob(limit, 0, self.data.len());
        }
    }
}

impl MutableDirectBuffer for ExpandableArrayBuffer {
    #[inline]
    fn is_expandable(&self) -> bool {
        true
    }

    #[inline]
    fn as_mut_ptr(&mut self) -> *mut u8 {
        self.data.as_mut_ptr()
    }

    #[inline]
    fn ensure_capacity(&mut self, index: usize, length: usize) {
        match index.checked_add(length) {
            Some(end) if end <= self.data.len() => {}
            _ => self.grow(index, length),
        }
    }
}

impl PartialEq for ExpandableArrayBuffer {
    fn eq(&self, other: &Self) -> bool {
        self.data == other.data
    }
}

impl Eq for ExpandableArrayBuffer {}

impl PartialOrd for ExpandableArrayBuffer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ExpandableArrayBuffer {
    fn cmp(&self, other: &Self) -> Ordering {
        compare_slices_signed(&self.data, &other.data)
    }
}

impl Hash for ExpandableArrayBuffer {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.data.hash(state);
    }
}

impl AsRef<[u8]> for ExpandableArrayBuffer {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        &self.data
    }
}

impl AsMut<[u8]> for ExpandableArrayBuffer {
    #[inline]
    fn as_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }
}

impl Deref for ExpandableArrayBuffer {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        &self.data
    }
}

impl DerefMut for ExpandableArrayBuffer {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }
}

impl From<Vec<u8>> for ExpandableArrayBuffer {
    #[inline]
    fn from(data: Vec<u8>) -> Self {
        assert!(
            data.len() <= Self::MAX_ARRAY_LENGTH,
            "data length={} exceeds MAX_ARRAY_LENGTH={}",
            data.len(),
            Self::MAX_ARRAY_LENGTH
        );
        Self { data }
    }
}

impl From<ExpandableArrayBuffer> for Vec<u8> {
    #[inline]
    fn from(buf: ExpandableArrayBuffer) -> Self {
        buf.data
    }
}
