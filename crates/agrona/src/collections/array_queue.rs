use alloc::{boxed::Box, format, vec::Vec};
use core::mem::MaybeUninit;

use crate::bit_util::BitUtil;
use crate::collections::PrimitiveInt;
use crate::error::AgronaError;

/// Circular array-backed FIFO queue for primitive integers (`IntArrayQueue` / `LongArrayQueue`).
///
/// Uses monotonic wrapping `head`/`tail` indices so all `capacity` slots are usable without
/// sentinel-value restrictions (any value, including `i32::MIN`, can be stored) and `poll` avoids
/// clearing the slot.
pub struct PrimitiveArrayQueue<T: PrimitiveInt> {
    elements: Box<[MaybeUninit<T>]>,
    head: usize,
    tail: usize,
    mask: usize,
}

impl<T: PrimitiveInt> PrimitiveArrayQueue<T> {
    pub const MIN_CAPACITY: usize = 8;

    fn alloc_uninit(capacity: usize) -> Box<[MaybeUninit<T>]> {
        let mut v = Vec::with_capacity(capacity);
        // SAFETY: `MaybeUninit<T>` requires no initialization.
        unsafe { v.set_len(capacity) };
        v.into_boxed_slice()
    }

    #[inline]
    pub fn new() -> Self {
        Self::with_capacity(Self::MIN_CAPACITY).expect("valid min capacity")
    }

    pub fn with_capacity(initial_capacity: usize) -> Result<Self, AgronaError> {
        if initial_capacity < Self::MIN_CAPACITY {
            return Err(AgronaError::InvalidArgument(format!(
                "initial_capacity={initial_capacity} must be >= {}",
                Self::MIN_CAPACITY
            )));
        }
        let capacity = BitUtil::find_next_positive_power_of_two_usize(initial_capacity)
            .filter(|&c| c <= (i32::MAX as usize))
            .ok_or_else(|| {
                AgronaError::InvalidArgument(format!(
                    "initial_capacity={initial_capacity} overflows power-of-two capacity"
                ))
            })?;
        Ok(Self {
            elements: Self::alloc_uninit(capacity),
            head: 0,
            tail: 0,
            mask: capacity - 1,
        })
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.elements.len()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.tail.wrapping_sub(self.head)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.head == self.tail
    }

    #[inline]
    pub fn offer(&mut self, element: T) -> bool {
        if self.len() == self.elements.len() {
            self.increase_capacity();
        }
        let idx = self.tail & self.mask;
        // SAFETY: `idx <= self.mask == self.elements.len() - 1`.
        unsafe { self.elements.get_unchecked_mut(idx).write(element) };
        self.tail = self.tail.wrapping_add(1);
        true
    }

    #[inline]
    pub fn peek(&self) -> Option<T> {
        if self.head == self.tail {
            None
        } else {
            let idx = self.head & self.mask;
            // SAFETY: slot at `head & mask` is initialized when queue is non-empty.
            Some(unsafe { self.elements.get_unchecked(idx).assume_init() })
        }
    }

    #[inline]
    pub fn poll(&mut self) -> Option<T> {
        if self.head == self.tail {
            None
        } else {
            let idx = self.head & self.mask;
            // SAFETY: slot at `head & mask` is initialized when queue is non-empty.
            let v = unsafe { self.elements.get_unchecked(idx).assume_init() };
            self.head = self.head.wrapping_add(1);
            Some(v)
        }
    }

    #[inline]
    pub fn clear(&mut self) {
        self.head = 0;
        self.tail = 0;
    }

    /// Returns the queue's contents as at most two initialized contiguous slices `(front, back)`.
    #[inline]
    pub fn as_slices(&self) -> (&[T], &[T]) {
        let len = self.len();
        if len == 0 {
            return (&[], &[]);
        }
        let cap = self.elements.len();
        let head_idx = self.head & self.mask;
        let first_len = (cap - head_idx).min(len);
        let second_len = len - first_len;
        // SAFETY: `MaybeUninit<T>` has identical layout to `T`, and all elements in
        // `[head_idx .. head_idx + first_len]` and `[0 .. second_len]` are initialized.
        unsafe {
            let base = self.elements.as_ptr() as *const T;
            let first = core::slice::from_raw_parts(base.add(head_idx), first_len);
            let second = core::slice::from_raw_parts(base, second_len);
            (first, second)
        }
    }

    #[inline]
    pub fn for_each<F: FnMut(T)>(&self, mut consumer: F) {
        let (a, b) = self.as_slices();
        for &v in a {
            consumer(v);
        }
        for &v in b {
            consumer(v);
        }
    }

    #[inline]
    pub fn iter(&self) -> ArrayQueueIter<'_, T> {
        let (a, b) = self.as_slices();
        ArrayQueueIter {
            first: a,
            second: b,
        }
    }

    #[cold]
    #[inline(never)]
    fn increase_capacity(&mut self) {
        let old_cap = self.elements.len();
        let new_cap = old_cap.checked_shl(1).expect("queue capacity overflow");
        let mut new_elements = Self::alloc_uninit(new_cap);
        let head_idx = self.head & self.mask;
        let first_part = old_cap - head_idx;
        unsafe {
            core::ptr::copy_nonoverlapping(
                self.elements.as_ptr().add(head_idx),
                new_elements.as_mut_ptr(),
                first_part,
            );
            if head_idx > 0 {
                core::ptr::copy_nonoverlapping(
                    self.elements.as_ptr(),
                    new_elements.as_mut_ptr().add(first_part),
                    head_idx,
                );
            }
        }
        self.elements = new_elements;
        self.head = 0;
        self.tail = old_cap;
        self.mask = new_cap - 1;
    }
}

impl<T: PrimitiveInt> Default for PrimitiveArrayQueue<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: PrimitiveInt> Clone for PrimitiveArrayQueue<T> {
    fn clone(&self) -> Self {
        let cap = self.capacity();
        let mut new_elements = Self::alloc_uninit(cap);
        let (a, b) = self.as_slices();
        let dst = new_elements.as_mut_ptr() as *mut T;
        // SAFETY: `a.len() + b.len() == self.len() <= cap` and `MaybeUninit<T>` has layout of `T`.
        unsafe {
            if !a.is_empty() {
                core::ptr::copy_nonoverlapping(a.as_ptr(), dst, a.len());
            }
            if !b.is_empty() {
                core::ptr::copy_nonoverlapping(b.as_ptr(), dst.add(a.len()), b.len());
            }
        }
        Self {
            elements: new_elements,
            head: 0,
            tail: a.len() + b.len(),
            mask: cap - 1,
        }
    }
}

impl<T: PrimitiveInt + core::fmt::Debug> core::fmt::Debug for PrimitiveArrayQueue<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl<T: PrimitiveInt> FromIterator<T> for PrimitiveArrayQueue<T> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        let iter = iter.into_iter();
        let (lower, _) = iter.size_hint();
        let cap = lower.max(Self::MIN_CAPACITY);
        let mut q = Self::with_capacity(cap).expect("queue capacity overflow");
        for item in iter {
            q.offer(item);
        }
        q
    }
}

impl<T: PrimitiveInt> Extend<T> for PrimitiveArrayQueue<T> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, iter: I) {
        for item in iter {
            self.offer(item);
        }
    }
}

pub struct ArrayQueueIter<'a, T: PrimitiveInt> {
    first: &'a [T],
    second: &'a [T],
}

impl<T: PrimitiveInt> Iterator for ArrayQueueIter<'_, T> {
    type Item = T;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if let Some((&v, rest)) = self.first.split_first() {
            self.first = rest;
            Some(v)
        } else if let Some((&v, rest)) = self.second.split_first() {
            self.second = rest;
            Some(v)
        } else {
            None
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.first.len() + self.second.len();
        (rem, Some(rem))
    }
}

impl<T: PrimitiveInt> ExactSizeIterator for ArrayQueueIter<'_, T> {}

impl<'a, T: PrimitiveInt> IntoIterator for &'a PrimitiveArrayQueue<T> {
    type Item = T;
    type IntoIter = ArrayQueueIter<'a, T>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}
