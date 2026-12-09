use alloc::{format, vec::IntoIter, vec::Vec};
use core::hash::{Hash, Hasher};
use core::ops::{Index, IndexMut};

use crate::collections::{ArrayUtil, PrimitiveInt};
use crate::error::AgronaError;

/// Unboxed resizable array list for primitive integers with optional `null_value` semantics,
/// matching `org.agrona.collections.IntArrayList` / `LongArrayList`.
#[derive(Debug, Clone)]
pub struct PrimitiveArrayList<T: PrimitiveInt> {
    elements: Vec<T>,
    null_value: T,
}

impl<T: PrimitiveInt> PrimitiveArrayList<T> {
    pub const INITIAL_CAPACITY: usize = 10;

    #[inline]
    pub fn new() -> Self {
        Self::with_capacity(Self::INITIAL_CAPACITY, T::DEFAULT_NULL_VALUE)
    }

    #[inline]
    pub fn with_capacity(initial_capacity: usize, null_value: T) -> Self {
        let cap = initial_capacity.max(Self::INITIAL_CAPACITY);
        Self {
            elements: Vec::with_capacity(cap),
            null_value,
        }
    }

    #[inline]
    pub fn from_vec(elements: Vec<T>, null_value: T) -> Self {
        Self {
            elements,
            null_value,
        }
    }

    #[inline]
    pub fn null_value(&self) -> T {
        self.null_value
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.elements.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.elements.is_empty()
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.elements.capacity()
    }

    #[inline]
    pub fn as_slice(&self) -> &[T] {
        &self.elements
    }

    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [T] {
        &mut self.elements
    }

    #[inline]
    pub fn get(&self, index: usize) -> Option<T> {
        self.elements.get(index).copied()
    }

    #[inline]
    pub fn get_unchecked_val(&self, index: usize) -> T {
        self.elements[index]
    }

    #[inline]
    pub fn set(&mut self, index: usize, element: T) -> T {
        let prev = self.elements[index];
        self.elements[index] = element;
        prev
    }

    #[inline]
    pub fn add(&mut self, element: T) -> bool {
        let len = self.elements.len();
        if len == self.elements.capacity() {
            self.grow_1_5x(len + 1);
        }
        // SAFETY: `grow_1_5x` ensured `capacity > len`.
        unsafe {
            self.elements.as_mut_ptr().add(len).write(element);
            self.elements.set_len(len + 1);
        }
        true
    }

    #[inline]
    pub fn insert(&mut self, index: usize, element: T) {
        assert!(
            index <= self.elements.len(),
            "insertion index (is {index}) should be <= len (is {})",
            self.elements.len()
        );
        if self.elements.len() == self.elements.capacity() {
            self.grow_1_5x(self.elements.len() + 1);
        }
        self.elements.insert(index, element);
    }

    #[inline]
    pub fn push(&mut self, element: T) {
        self.add(element);
    }

    #[inline]
    pub fn pop(&mut self) -> Option<T> {
        self.elements.pop()
    }

    #[inline]
    pub fn remove_at(&mut self, index: usize) -> T {
        self.elements.remove(index)
    }

    #[inline]
    pub fn fast_unordered_remove(&mut self, index: usize) -> T {
        self.elements.swap_remove(index)
    }

    pub fn remove_value(&mut self, value: T) -> bool {
        if let Some(pos) = self.index_of(value) {
            self.elements.remove(pos);
            true
        } else {
            false
        }
    }

    pub fn fast_unordered_remove_value(&mut self, value: T) -> bool {
        if let Some(pos) = self.index_of(value) {
            self.elements.swap_remove(pos);
            true
        } else {
            false
        }
    }

    #[inline]
    pub fn index_of(&self, value: T) -> Option<usize> {
        self.elements.iter().position(|&v| v == value)
    }

    #[inline]
    pub fn last_index_of(&self, value: T) -> Option<usize> {
        self.elements.iter().rposition(|&v| v == value)
    }

    #[inline]
    pub fn contains(&self, value: T) -> bool {
        self.elements.contains(&value)
    }

    /// In-place retention without temporary allocation (faster than Java's `Arrays.copyOf`).
    #[inline]
    pub fn retain<F: FnMut(T) -> bool>(&mut self, mut predicate: F) -> usize {
        let before = self.elements.len();
        self.elements.retain(|&v| predicate(v));
        before - self.elements.len()
    }

    /// Appends all elements from `other`, remapping `other.null_value` to `self.null_value`.
    pub fn add_all(&mut self, other: &Self) -> bool {
        if other.is_empty() {
            return false;
        }
        let start = self.elements.len();
        self.ensure_capacity(start.saturating_add(other.len()));
        self.elements.extend_from_slice(&other.elements);
        if self.null_value != other.null_value {
            for elem in &mut self.elements[start..] {
                if *elem == other.null_value {
                    *elem = self.null_value;
                }
            }
        }
        true
    }

    pub fn trim_to_size(&mut self) {
        let target = self.elements.len().max(Self::INITIAL_CAPACITY);
        if self.elements.capacity() > target {
            self.elements.shrink_to(target);
        }
    }

    pub fn ensure_capacity(&mut self, required_capacity: usize) {
        if required_capacity > self.elements.capacity() {
            self.grow_1_5x(required_capacity);
        }
    }

    pub fn try_ensure_capacity(&mut self, required_capacity: usize) -> Result<(), AgronaError> {
        if required_capacity > ArrayUtil::MAX_CAPACITY {
            return Err(AgronaError::InvalidState(format!(
                "required_capacity={required_capacity} exceeds MAX_CAPACITY={}",
                ArrayUtil::MAX_CAPACITY
            )));
        }
        self.ensure_capacity(required_capacity);
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn grow_1_5x(&mut self, required: usize) {
        assert!(
            required <= ArrayUtil::MAX_CAPACITY,
            "required={required} exceeds MAX_CAPACITY={}",
            ArrayUtil::MAX_CAPACITY
        );
        let mut new_cap = self.elements.capacity().max(Self::INITIAL_CAPACITY);
        while new_cap < required {
            new_cap = new_cap
                .saturating_add(new_cap >> 1)
                .min(ArrayUtil::MAX_CAPACITY);
        }
        self.elements.reserve_exact(new_cap - self.elements.len());
    }

    #[inline]
    pub fn clear(&mut self) {
        self.elements.clear();
    }

    #[inline]
    pub fn for_each<F: FnMut(T)>(&self, mut consumer: F) {
        for &v in &self.elements {
            consumer(v);
        }
    }

    #[inline]
    pub fn iter(&self) -> core::slice::Iter<'_, T> {
        self.elements.iter()
    }

    #[inline]
    pub fn to_vec(&self) -> Vec<T> {
        self.elements.clone()
    }
}

impl<T: PrimitiveInt> Default for PrimitiveArrayList<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: PrimitiveInt> PartialEq for PrimitiveArrayList<T> {
    fn eq(&self, other: &Self) -> bool {
        if self.elements.len() != other.elements.len() {
            return false;
        }
        if self.null_value == other.null_value {
            return self.elements == other.elements;
        }
        self.elements
            .iter()
            .zip(other.elements.iter())
            .all(|(&a, &b)| {
                let a_null = a == self.null_value;
                let b_null = b == other.null_value;
                (a_null && b_null) || (!a_null && !b_null && a == b)
            })
    }
}

impl<T: PrimitiveInt> Eq for PrimitiveArrayList<T> {}

impl<T: PrimitiveInt> Hash for PrimitiveArrayList<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.elements.len().hash(state);
        for &v in &self.elements {
            (v != self.null_value).then_some(v).hash(state);
        }
    }
}

impl<T: PrimitiveInt> Index<usize> for PrimitiveArrayList<T> {
    type Output = T;

    #[inline]
    fn index(&self, index: usize) -> &Self::Output {
        &self.elements[index]
    }
}

impl<T: PrimitiveInt> IndexMut<usize> for PrimitiveArrayList<T> {
    #[inline]
    fn index_mut(&mut self, index: usize) -> &mut Self::Output {
        &mut self.elements[index]
    }
}

impl<T: PrimitiveInt> FromIterator<T> for PrimitiveArrayList<T> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        let iter = iter.into_iter();
        let (lower, _) = iter.size_hint();
        let mut list = Self::with_capacity(lower, T::DEFAULT_NULL_VALUE);
        for item in iter {
            list.add(item);
        }
        list
    }
}

impl<T: PrimitiveInt> Extend<T> for PrimitiveArrayList<T> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, iter: I) {
        let iter = iter.into_iter();
        let (lower, _) = iter.size_hint();
        if lower > 0 && lower <= ArrayUtil::MAX_CAPACITY {
            self.ensure_capacity(
                self.elements
                    .len()
                    .saturating_add(lower)
                    .min(ArrayUtil::MAX_CAPACITY),
            );
        }
        for item in iter {
            self.add(item);
        }
    }
}

impl<'a, T: PrimitiveInt> IntoIterator for &'a PrimitiveArrayList<T> {
    type Item = &'a T;
    type IntoIter = core::slice::Iter<'a, T>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.elements.iter()
    }
}

impl<T: PrimitiveInt> IntoIterator for PrimitiveArrayList<T> {
    type Item = T;
    type IntoIter = IntoIter<T>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.elements.into_iter()
    }
}
