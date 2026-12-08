use core::borrow::Borrow;
use core::fmt;
use core::hash::Hash;
use core::mem::MaybeUninit;

use crate::bit_util::BitUtil;
use crate::collections::bitset::{BitSet, BitSetOnesIter};
use crate::collections::hashing::{Hashing, DEFAULT_LOAD_FACTOR};
use crate::collections::validate_load_factor;
use crate::error::AgronaError;

/// Open-addressing hash set for owned `T` values supporting `Borrow<Q>` lookups, optional resize
/// notification, and backward-shift deletion.
pub struct ObjectHashSet<T: Eq + Hash> {
    occupied: BitSet,
    values: Box<[MaybeUninit<T>]>,
    load_factor: f32,
    resize_threshold: usize,
    size: usize,
    resize_notifier: Option<Box<dyn FnMut(usize) + Send + Sync>>,
}

impl<T: Eq + Hash> ObjectHashSet<T> {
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
        .ok_or_else(|| AgronaError::InvalidArgument("initial_capacity overflow".to_string()))?;

        Ok(Self {
            occupied: BitSet::new(cap),
            values: Self::alloc_uninit(cap),
            load_factor,
            resize_threshold: (cap as f32 * load_factor) as usize,
            size: 0,
            resize_notifier: None,
        })
    }

    pub fn set_resize_notifier<F>(&mut self, notifier: F)
    where
        F: FnMut(usize) + Send + Sync + 'static,
    {
        self.resize_notifier = Some(Box::new(notifier));
    }

    fn alloc_uninit(cap: usize) -> Box<[MaybeUninit<T>]> {
        let mut v = Vec::with_capacity(cap);
        unsafe { v.set_len(cap) };
        v.into_boxed_slice()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.size
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.size == 0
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
    fn find_slot<Q>(&self, value: &Q) -> (usize, bool)
    where
        T: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let mask = self.mask();
        let mut index = Hashing::hash_object_masked(value, mask);
        loop {
            // SAFETY: `index` is masked to `values.len() - 1`.
            if unsafe { !self.occupied.get_unchecked(index) } {
                return (index, false);
            }
            if unsafe { self.values.get_unchecked(index).assume_init_ref() }.borrow() == value {
                return (index, true);
            }
            index = (index + 1) & mask;
        }
    }

    #[inline]
    pub fn contains<Q>(&self, value: &Q) -> bool
    where
        T: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.find_slot(value).1
    }

    #[inline]
    pub fn get<Q>(&self, value: &Q) -> Option<&T>
    where
        T: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let (idx, found) = self.find_slot(value);
        if found {
            Some(unsafe { self.values.get_unchecked(idx).assume_init_ref() })
        } else {
            None
        }
    }

    #[inline]
    pub fn add(&mut self, value: T) -> bool {
        let (idx, found) = self.find_slot(&value);
        if found {
            return false;
        }
        unsafe {
            self.values.get_unchecked_mut(idx).write(value);
            self.occupied.set_unchecked(idx);
        }
        self.size += 1;
        if self.size > self.resize_threshold {
            self.increase_capacity();
            if let Some(ref mut cb) = self.resize_notifier {
                cb(self.resize_threshold);
            }
        }
        true
    }

    #[inline]
    pub fn remove<Q>(&mut self, value: &Q) -> bool
    where
        T: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let (idx, found) = self.find_slot(value);
        if !found {
            return false;
        }
        unsafe {
            self.values.get_unchecked_mut(idx).assume_init_drop();
            self.occupied.clear_unchecked(idx);
        }
        self.size -= 1;
        self.compact_chain(idx);
        true
    }

    #[inline]
    fn compact_chain(&mut self, mut delete_index: usize) {
        let mask = self.mask();
        let mut index = delete_index;
        loop {
            index = (index + 1) & mask;
            if unsafe { !self.occupied.get_unchecked(index) } {
                break;
            }
            let hash = Hashing::hash_object_masked(
                unsafe { self.values.get_unchecked(index).assume_init_ref() },
                mask,
            );
            if (index < hash && (hash <= delete_index || delete_index <= index))
                || (hash <= delete_index && delete_index <= index)
            {
                unsafe {
                    let v = self.values.get_unchecked(index).assume_init_read();
                    self.values.get_unchecked_mut(delete_index).write(v);
                    self.occupied.set_unchecked(delete_index);
                    self.occupied.clear_unchecked(index);
                }
                delete_index = index;
            }
        }
    }

    pub fn clear(&mut self) {
        if self.size == 0 {
            return;
        }
        for idx in self.occupied.iter_ones() {
            unsafe { self.values[idx].assume_init_drop() };
        }
        self.occupied.clear_all();
        self.size = 0;
    }

    pub fn compact(&mut self) {
        let ideal = ((self.size as f64) * (1.0_f64 / self.load_factor as f64)).round() as usize;
        let new_cap = BitUtil::find_next_positive_power_of_two_usize(
            ideal.max(Self::DEFAULT_INITIAL_CAPACITY),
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
        let mut new_occupied = BitSet::new(new_capacity);
        let mut new_values = Self::alloc_uninit(new_capacity);
        let mask = new_capacity - 1;

        for idx in self.occupied.iter_ones() {
            let v = unsafe { self.values[idx].assume_init_read() };
            let mut dst = Hashing::hash_object_masked(&v, mask);
            while new_occupied.get(dst) {
                dst = (dst + 1) & mask;
            }
            new_values[dst].write(v);
            new_occupied.set(dst);
        }

        self.occupied.clear_all();
        self.occupied = new_occupied;
        self.values = new_values;
        self.resize_threshold = (new_capacity as f32 * self.load_factor) as usize;
    }

    pub fn retain<F: FnMut(&T) -> bool>(&mut self, mut predicate: F) -> bool {
        if self.size == 0 {
            return false;
        }
        let mut changed = false;
        let len = self.values.len();
        let mask = len - 1;
        let stop = (0..len)
            .find(|&i| !self.occupied.get(i))
            .expect("open-addressing set always has an empty slot");
        for step in (1..len).rev() {
            let idx = (stop + step) & mask;
            if unsafe { self.occupied.get_unchecked(idx) }
                && !predicate(unsafe { self.values.get_unchecked(idx).assume_init_ref() })
            {
                unsafe {
                    self.values.get_unchecked_mut(idx).assume_init_drop();
                    self.occupied.clear_unchecked(idx);
                }
                self.size -= 1;
                self.compact_chain(idx);
                changed = true;
            }
        }
        changed
    }

    pub fn contains_all(&self, other: &Self) -> bool {
        other.iter().all(|v| self.contains(v))
    }

    pub fn remove_all(&mut self, other: &Self) -> bool {
        let mut changed = false;
        for v in other.iter() {
            changed |= self.remove(v);
        }
        changed
    }

    pub fn add_all(&mut self, other: &Self) -> bool
    where
        T: Clone,
    {
        let mut changed = false;
        for v in other.iter() {
            changed |= self.add(v.clone());
        }
        changed
    }

    pub fn difference(&self, other: &Self) -> Option<Self>
    where
        T: Clone,
    {
        let mut diff: Option<Self> = None;
        for v in self.iter() {
            if !other.contains(v) {
                let d = diff.get_or_insert_with(|| {
                    Self::with_capacity(self.size.max(Self::DEFAULT_INITIAL_CAPACITY), self.load_factor)
                        .expect("valid set")
                });
                d.add(v.clone());
            }
        }
        diff
    }

    #[inline]
    pub fn iter(&self) -> ObjectHashSetIter<'_, T> {
        ObjectHashSetIter {
            ones: self.occupied.iter_ones(),
            values: &self.values,
            remaining: self.size,
        }
    }
}

impl<T: Eq + Hash> Default for ObjectHashSet<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Eq + Hash> Drop for ObjectHashSet<T> {
    fn drop(&mut self) {
        self.clear();
    }
}

impl<T: Eq + Hash + Clone> Clone for ObjectHashSet<T> {
    fn clone(&self) -> Self {
        let mut cloned =
            Self::with_capacity(self.capacity(), self.load_factor).expect("valid clone config");
        for idx in self.occupied.iter_ones() {
            let v = unsafe { self.values[idx].assume_init_ref() }.clone();
            cloned.values[idx].write(v);
            cloned.occupied.set(idx);
            cloned.size += 1;
        }
        cloned
    }
}

impl<T: Eq + Hash> PartialEq for ObjectHashSet<T> {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.contains_all(other)
    }
}

impl<T: Eq + Hash> Eq for ObjectHashSet<T> {}

impl<T: Eq + Hash + fmt::Debug> fmt::Debug for ObjectHashSet<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

pub struct ObjectHashSetIter<'a, T: Eq + Hash> {
    ones: BitSetOnesIter<'a>,
    values: &'a [MaybeUninit<T>],
    remaining: usize,
}

impl<'a, T: Eq + Hash> Iterator for ObjectHashSetIter<'a, T> {
    type Item = &'a T;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let idx = self.ones.next()?;
        self.remaining -= 1;
        Some(unsafe { self.values[idx].assume_init_ref() })
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl<T: Eq + Hash> ExactSizeIterator for ObjectHashSetIter<'_, T> {}
