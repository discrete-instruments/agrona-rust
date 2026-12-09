use alloc::vec;
use alloc::vec::Vec;
use core::ops::{Deref, DerefMut};

use crate::buffer::{calculate_expansion, impl_buffer_cmp_hash, DirectBuffer, MutableDirectBuffer};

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
        let new_cap = calculate_expansion(self.data.len(), index, length, Self::MAX_ARRAY_LENGTH);
        self.data.reserve_exact(new_cap - self.data.len());
        self.data.resize(new_cap, 0);
    }
}

impl Default for ExpandableArrayBuffer {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

unsafe impl DirectBuffer for ExpandableArrayBuffer {
    #[inline]
    fn capacity(&self) -> usize {
        self.data.len()
    }

    #[inline]
    fn as_ptr(&self) -> *const u8 {
        self.data.as_ptr()
    }
}

unsafe impl MutableDirectBuffer for ExpandableArrayBuffer {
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

impl_buffer_cmp_hash!(ExpandableArrayBuffer);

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
