use alloc::alloc::Layout;
use alloc::{boxed::Box, format, string::ToString, vec};
use core::fmt;
use core::iter::FusedIterator;

use crate::bit_util::BitUtil;
use crate::collections::hashing::DEFAULT_LOAD_FACTOR;
use crate::collections::{table_capacity_for, validate_load_factor, PrimitiveInt};
use crate::error::AgronaError;

/// Open-addressing hash set for primitive integers (`IntHashSet` / `LongHashSet`).
///
/// Uses `0` as the internal table sentinel while supporting storing `0` via `contains_missing_value`,
/// matching Java Agrona's zero-overhead design and including commit #420 `copy_into_slice` null
/// termination.
#[derive(Clone)]
pub struct PrimitiveHashSet<T: PrimitiveInt> {
    values: Box<[T]>,
    load_factor: f32,
    resize_threshold: usize,
    size_of_array_values: usize,
    contains_missing_value: bool,
}

impl<T: PrimitiveInt> PrimitiveHashSet<T> {
    pub const DEFAULT_INITIAL_CAPACITY: usize = 8;

    #[inline]
    pub fn new() -> Self {
        Self::with_capacity(Self::DEFAULT_INITIAL_CAPACITY, DEFAULT_LOAD_FACTOR)
            .expect("valid default set config")
    }

    pub fn with_capacity(initial_capacity: usize, load_factor: f32) -> Result<Self, AgronaError> {
        validate_load_factor(load_factor)?;
        let cap = BitUtil::find_next_positive_power_of_two_usize(
            initial_capacity.max(Self::DEFAULT_INITIAL_CAPACITY),
        )
        .filter(|&c| Layout::array::<T>(c).is_ok())
        .ok_or_else(|| AgronaError::InvalidArgument("initial_capacity overflow".to_string()))?;

        Ok(Self {
            values: vec![T::ZERO; cap].into_boxed_slice(),
            load_factor,
            resize_threshold: ((cap as f32 * load_factor) as usize).max(1),
            size_of_array_values: 0,
            contains_missing_value: false,
        })
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.size_of_array_values + usize::from(self.contains_missing_value)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.size_of_array_values == 0 && !self.contains_missing_value
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.values.len()
    }

    #[inline(always)]
    fn mask(&self) -> usize {
        self.values.len() - 1
    }

    #[inline]
    pub fn contains(&self, value: T) -> bool {
        if value == T::ZERO {
            return self.contains_missing_value;
        }
        let mask = self.mask();
        let mut index = value.hash_masked(mask);
        loop {
            // SAFETY: `index` is masked to `values.len() - 1`.
            let entry = unsafe { *self.values.get_unchecked(index) };
            if entry == T::ZERO {
                return false;
            }
            if entry == value {
                return true;
            }
            index = (index + 1) & mask;
        }
    }

    #[inline]
    pub fn add(&mut self, value: T) -> bool {
        if value == T::ZERO {
            let old = self.contains_missing_value;
            self.contains_missing_value = true;
            return !old;
        }
        let mut mask = self.mask();
        let mut index = value.hash_masked(mask);
        loop {
            // SAFETY: `index` is masked to `values.len() - 1`.
            let entry = unsafe { *self.values.get_unchecked(index) };
            if entry == T::ZERO {
                if self.size_of_array_values + 1 > self.resize_threshold {
                    self.increase_capacity();
                    mask = self.mask();
                    index = value.hash_masked(mask);
                    while unsafe { *self.values.get_unchecked(index) } != T::ZERO {
                        index = (index + 1) & mask;
                    }
                }
                unsafe { *self.values.get_unchecked_mut(index) = value };
                self.size_of_array_values += 1;
                return true;
            }
            if entry == value {
                return false;
            }
            index = (index + 1) & mask;
        }
    }

    #[inline]
    pub fn remove(&mut self, value: T) -> bool {
        if value == T::ZERO {
            let old = self.contains_missing_value;
            self.contains_missing_value = false;
            return old;
        }
        let mask = self.mask();
        let mut index = value.hash_masked(mask);
        loop {
            // SAFETY: `index` is masked to `values.len() - 1`.
            let entry = unsafe { *self.values.get_unchecked(index) };
            if entry == T::ZERO {
                return false;
            }
            if entry == value {
                unsafe { *self.values.get_unchecked_mut(index) = T::ZERO };
                self.size_of_array_values -= 1;
                self.compact_chain(index);
                return true;
            }
            index = (index + 1) & mask;
        }
    }

    #[inline]
    fn compact_chain(&mut self, mut delete_index: usize) {
        let mask = self.mask();
        let mut index = delete_index;
        loop {
            index = (index + 1) & mask;
            // SAFETY: `index` is masked to `values.len() - 1`.
            let entry = unsafe { *self.values.get_unchecked(index) };
            if entry == T::ZERO {
                break;
            }
            let hash = entry.hash_masked(mask);
            if (delete_index.wrapping_sub(hash) & mask) < (index.wrapping_sub(hash) & mask) {
                unsafe {
                    *self.values.get_unchecked_mut(delete_index) = entry;
                    *self.values.get_unchecked_mut(index) = T::ZERO;
                }
                delete_index = index;
            }
        }
    }

    pub fn clear(&mut self) {
        if self.size_of_array_values > 0 {
            self.values.fill(T::ZERO);
            self.size_of_array_values = 0;
        }
        self.contains_missing_value = false;
    }

    pub fn reserve(&mut self, additional: usize) {
        let needed = self.size_of_array_values.saturating_add(additional);
        if needed > self.resize_threshold {
            let new_cap =
                table_capacity_for(needed, self.load_factor, Self::DEFAULT_INITIAL_CAPACITY)
                    .expect("capacity overflow");
            if new_cap > self.values.len() {
                self.rehash(new_cap);
            }
        }
    }

    pub fn compact(&mut self) {
        let new_cap = table_capacity_for(
            self.size_of_array_values,
            self.load_factor,
            Self::DEFAULT_INITIAL_CAPACITY,
        )
        .expect("capacity overflow");
        if new_cap < self.values.len() {
            self.rehash(new_cap);
        }
    }

    #[cold]
    #[inline(never)]
    fn increase_capacity(&mut self) {
        let new_cap = self.values.len().checked_shl(1).expect("capacity overflow");
        self.rehash(new_cap);
    }

    fn rehash(&mut self, new_capacity: usize) {
        assert!(
            Layout::array::<T>(new_capacity).is_ok(),
            "capacity layout overflow"
        );
        let mut new_values = vec![T::ZERO; new_capacity].into_boxed_slice();
        if self.size_of_array_values > 0 {
            let mask = new_capacity - 1;
            let mut remaining = self.size_of_array_values;
            for &v in self.values.iter() {
                if v != T::ZERO {
                    let mut dst = v.hash_masked(mask);
                    while unsafe { *new_values.get_unchecked(dst) } != T::ZERO {
                        dst = (dst + 1) & mask;
                    }
                    unsafe { *new_values.get_unchecked_mut(dst) = v };
                    remaining -= 1;
                    if remaining == 0 {
                        break;
                    }
                }
            }
        }
        self.values = new_values;
        self.resize_threshold = ((new_capacity as f32 * self.load_factor) as usize).max(1);
    }

    pub fn add_all(&mut self, other: &Self) -> bool {
        let mut changed = false;
        for v in other.iter() {
            changed |= self.add(v);
        }
        changed
    }

    pub fn contains_all(&self, other: &Self) -> bool {
        if other.len() > self.len() {
            return false;
        }
        other.iter().all(|v| self.contains(v))
    }

    pub fn remove_all(&mut self, other: &Self) -> bool {
        if self.is_empty() || other.is_empty() {
            return false;
        }
        let mut changed = false;
        for v in other.iter() {
            changed |= self.remove(v);
            if self.is_empty() {
                break;
            }
        }
        changed
    }

    pub fn retain<F: FnMut(T) -> bool>(&mut self, mut predicate: F) -> bool {
        let mut changed = false;
        if self.contains_missing_value && !predicate(T::ZERO) {
            self.contains_missing_value = false;
            changed = true;
        }
        if self.size_of_array_values == 0 {
            return changed;
        }
        let len = self.values.len();
        let mask = len - 1;
        let stop = self
            .values
            .iter()
            .position(|&v| v == T::ZERO)
            .expect("open-addressing set always has an empty slot");
        let mut remaining = self.size_of_array_values;
        for step in (1..len).rev() {
            if remaining == 0 {
                break;
            }
            let idx = (stop + step) & mask;
            // SAFETY: `idx` is masked to `values.len() - 1`.
            let v = unsafe { *self.values.get_unchecked(idx) };
            if v != T::ZERO {
                remaining -= 1;
                if !predicate(v) {
                    unsafe { *self.values.get_unchecked_mut(idx) = T::ZERO };
                    self.size_of_array_values -= 1;
                    self.compact_chain(idx);
                    changed = true;
                }
            }
        }
        changed
    }

    pub fn retain_all(&mut self, other: &Self) -> bool {
        self.retain(|v| other.contains(v))
    }

    #[inline]
    pub fn is_subset(&self, other: &Self) -> bool {
        self.len() <= other.len() && other.contains_all(self)
    }

    #[inline]
    pub fn is_superset(&self, other: &Self) -> bool {
        other.is_subset(self)
    }

    #[inline]
    pub fn is_disjoint(&self, other: &Self) -> bool {
        if self.len() <= other.len() {
            self.iter().all(|v| !other.contains(v))
        } else {
            other.iter().all(|v| !self.contains(v))
        }
    }

    /// Computes one-sided set difference `self \ other`, returning `None` if empty.
    pub fn difference(&self, other: &Self) -> Option<Self> {
        let mut diff: Option<Self> = None;
        for v in self.iter() {
            if !other.contains(v) {
                let d = diff.get_or_insert_with(|| {
                    Self::with_capacity(Self::DEFAULT_INITIAL_CAPACITY, self.load_factor)
                        .expect("valid set")
                });
                d.add(v);
            }
        }
        diff
    }

    pub fn copy_from(&mut self, source: &Self) -> Result<(), AgronaError> {
        if self.values.len() != source.values.len() {
            return Err(AgronaError::InvalidArgument(format!(
                "source capacity {} != target capacity {}",
                source.values.len(),
                self.values.len()
            )));
        }
        self.values.copy_from_slice(&source.values);
        self.size_of_array_values = source.size_of_array_values;
        self.contains_missing_value = source.contains_missing_value;
        Ok(())
    }

    /// Copies elements into `dst` (matching Java #420: sets `dst[len] = None` when `dst.len() > len`).
    pub fn copy_into_slice(&self, dst: &mut [Option<T>]) -> usize {
        let len = self.len();
        for (slot, val) in dst.iter_mut().zip(self.iter()) {
            *slot = Some(val);
        }
        if dst.len() > len {
            dst[len] = None;
        }
        len.min(dst.len())
    }

    #[inline]
    pub fn for_each<F: FnMut(T)>(&self, mut consumer: F) {
        if self.size_of_array_values > 0 {
            for &v in self.values.iter() {
                if v != T::ZERO {
                    consumer(v);
                }
            }
        }
        if self.contains_missing_value {
            consumer(T::ZERO);
        }
    }

    /// Iterates elements, yielding `0` last if present.
    #[inline]
    pub fn iter(&self) -> PrimHashSetIter<'_, T> {
        PrimHashSetIter {
            values: &self.values,
            index: 0,
            remaining: self.size_of_array_values,
            yield_zero: self.contains_missing_value,
        }
    }
}

impl<T: PrimitiveInt> Default for PrimitiveHashSet<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: PrimitiveInt> PartialEq for PrimitiveHashSet<T> {
    fn eq(&self, other: &Self) -> bool {
        self.contains_missing_value == other.contains_missing_value
            && self.len() == other.len()
            && self.contains_all(other)
    }
}

impl<T: PrimitiveInt> Eq for PrimitiveHashSet<T> {}

impl<T: PrimitiveInt + fmt::Debug> fmt::Debug for PrimitiveHashSet<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

pub struct PrimHashSetIter<'a, T: PrimitiveInt> {
    values: &'a [T],
    index: usize,
    remaining: usize,
    yield_zero: bool,
}

impl<T: PrimitiveInt> Iterator for PrimHashSetIter<'_, T> {
    type Item = T;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining > 0 {
            while self.index < self.values.len() {
                let v = self.values[self.index];
                self.index += 1;
                if v != T::ZERO {
                    self.remaining -= 1;
                    return Some(v);
                }
            }
        }
        if self.yield_zero {
            self.yield_zero = false;
            return Some(T::ZERO);
        }
        None
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let total = self.remaining + usize::from(self.yield_zero);
        (total, Some(total))
    }
}

impl<T: PrimitiveInt> ExactSizeIterator for PrimHashSetIter<'_, T> {}
impl<T: PrimitiveInt> FusedIterator for PrimHashSetIter<'_, T> {}

impl<T: PrimitiveInt> FromIterator<T> for PrimitiveHashSet<T> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        let iter = iter.into_iter();
        let (lower, _) = iter.size_hint();
        let cap = table_capacity_for(lower, DEFAULT_LOAD_FACTOR, Self::DEFAULT_INITIAL_CAPACITY)
            .expect("capacity overflow");
        let mut set = Self::with_capacity(cap, DEFAULT_LOAD_FACTOR).expect("valid set config");
        for item in iter {
            set.add(item);
        }
        set
    }
}

impl<T: PrimitiveInt> Extend<T> for PrimitiveHashSet<T> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, iter: I) {
        let iter = iter.into_iter();
        let (lower, _) = iter.size_hint();
        if lower > 0 {
            self.reserve(lower);
        }
        for item in iter {
            self.add(item);
        }
    }
}

impl<'a, T: PrimitiveInt> IntoIterator for &'a PrimitiveHashSet<T> {
    type Item = T;
    type IntoIter = PrimHashSetIter<'a, T>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}
