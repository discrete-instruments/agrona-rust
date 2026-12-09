use alloc::{boxed::Box, string::ToString, vec};
use core::alloc::Layout;
use core::borrow::Borrow;
use core::fmt;
use core::hash::Hash;
use core::iter::FusedIterator;
use core::mem::MaybeUninit;

use crate::bit_util::BitUtil;
use crate::collections::bitset::{BitSet, BitSetOnesIter};
use crate::collections::hashing::{Hashing, DEFAULT_LOAD_FACTOR};
use crate::collections::{alloc_uninit_slice, table_capacity_for, validate_load_factor};
use crate::error::AgronaError;

/// Open-addressing hash set for owned `T` values supporting 1-byte H2 metadata tags,
/// `Borrow<Q>` lookups, optional resize notification, and branchless backward-shift deletion.
pub struct ObjectHashSet<T: Eq + Hash> {
    occupied: BitSet,
    ctrl: Box<[u8]>,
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
        Self::validate_layouts(cap)?;

        Ok(Self {
            occupied: BitSet::new(cap),
            ctrl: vec![0u8; cap].into_boxed_slice(),
            values: alloc_uninit_slice(cap),
            load_factor,
            resize_threshold: ((cap as f32 * load_factor) as usize).max(1),
            size: 0,
            resize_notifier: None,
        })
    }

    fn validate_layouts(cap: usize) -> Result<(), AgronaError> {
        Layout::array::<u8>(cap)
            .and_then(|_| Layout::array::<MaybeUninit<T>>(cap))
            .map_err(|_| AgronaError::InvalidArgument("capacity layout overflow".to_string()))?;
        Ok(())
    }

    /// Registers a callback invoked with `new_resize_threshold` whenever the set rehashes.
    pub fn set_resize_notifier<F>(&mut self, notifier: F)
    where
        F: FnMut(usize) + Send + Sync + 'static,
    {
        self.resize_notifier = Some(Box::new(notifier));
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
    fn find_slot_tagged_hash<Q>(&self, value: &Q) -> (usize, bool, u8, u64)
    where
        T: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let mask = self.mask();
        let hash = Hashing::hash_object_u64(value);
        let (mut index, tag) = Hashing::slot_and_tag_from_u64(hash, mask);
        loop {
            // SAFETY: `index` is masked to `ctrl.len() - 1 == values.len() - 1`.
            let c = unsafe { *self.ctrl.get_unchecked(index) };
            if c == 0 {
                return (index, false, tag, hash);
            }
            if c == tag
                && unsafe { self.values.get_unchecked(index).assume_init_ref() }.borrow() == value
            {
                return (index, true, tag, hash);
            }
            index = (index + 1) & mask;
        }
    }

    #[inline]
    fn find_slot_tagged<Q>(&self, value: &Q) -> (usize, bool, u8)
    where
        T: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let (idx, found, tag, _) = self.find_slot_tagged_hash(value);
        (idx, found, tag)
    }

    #[inline]
    fn insert_vacant(&mut self, mut idx: usize, mut tag: u8, hash: u64, value: T) {
        if self.size + 1 > self.resize_threshold {
            self.increase_capacity();
            let mask = self.mask();
            let (mut dst, new_tag) = Hashing::slot_and_tag_from_u64(hash, mask);
            while unsafe { *self.ctrl.get_unchecked(dst) } != 0 {
                dst = (dst + 1) & mask;
            }
            idx = dst;
            tag = new_tag;
        }
        unsafe {
            *self.ctrl.get_unchecked_mut(idx) = tag;
            self.values.get_unchecked_mut(idx).write(value);
            self.occupied.set_unchecked(idx);
        }
        self.size += 1;
    }

    #[inline]
    fn remove_at(&mut self, idx: usize) -> T {
        let v = unsafe {
            let v = self.values.get_unchecked(idx).assume_init_read();
            *self.ctrl.get_unchecked_mut(idx) = 0;
            self.occupied.clear_unchecked(idx);
            v
        };
        self.size -= 1;
        self.compact_chain(idx);
        v
    }

    #[inline]
    pub fn contains<Q>(&self, value: &Q) -> bool
    where
        T: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.find_slot_tagged(value).1
    }

    #[inline]
    pub fn get<Q>(&self, value: &Q) -> Option<&T>
    where
        T: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let (idx, found, _) = self.find_slot_tagged(value);
        if found {
            Some(unsafe { self.values.get_unchecked(idx).assume_init_ref() })
        } else {
            None
        }
    }

    #[inline]
    pub fn add(&mut self, value: T) -> bool {
        let (idx, found, tag, hash) = self.find_slot_tagged_hash(&value);
        if found {
            return false;
        }
        self.insert_vacant(idx, tag, hash, value);
        true
    }

    #[inline]
    pub fn remove<Q>(&mut self, value: &Q) -> bool
    where
        T: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let (idx, found, _) = self.find_slot_tagged(value);
        if !found {
            return false;
        }
        let v = self.remove_at(idx);
        drop(v);
        true
    }

    #[inline]
    fn compact_chain(&mut self, mut delete_index: usize) {
        let mask = self.mask();
        let mut index = delete_index;
        loop {
            index = (index + 1) & mask;
            let c = unsafe { *self.ctrl.get_unchecked(index) };
            if c == 0 {
                break;
            }
            let (hash, _) = Hashing::hash_object_slot_and_tag(
                unsafe { self.values.get_unchecked(index).assume_init_ref() },
                mask,
            );
            if (delete_index.wrapping_sub(hash) & mask) < (index.wrapping_sub(hash) & mask) {
                unsafe {
                    let v = self.values.get_unchecked(index).assume_init_read();
                    self.values.get_unchecked_mut(delete_index).write(v);
                    *self.ctrl.get_unchecked_mut(delete_index) = c;
                    *self.ctrl.get_unchecked_mut(index) = 0;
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
        if !core::mem::needs_drop::<T>() {
            self.ctrl.fill(0);
            self.occupied.clear_all();
            self.size = 0;
            return;
        }
        let mut cursor = 0usize;
        while let Some(idx) = self.occupied.take_next_one(&mut cursor) {
            unsafe { *self.ctrl.get_unchecked_mut(idx) = 0 };
            self.size -= 1;
            let v = unsafe { self.values.get_unchecked(idx).assume_init_read() };
            drop(v);
        }
    }

    pub fn reserve(&mut self, additional: usize) {
        let needed = self.size.saturating_add(additional);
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
        let new_cap =
            table_capacity_for(self.size, self.load_factor, Self::DEFAULT_INITIAL_CAPACITY)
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
        Self::validate_layouts(new_capacity).expect("capacity layout overflow");
        struct RehashGuard<'a, T: Eq + Hash> {
            set: &'a mut ObjectHashSet<T>,
            occupied: BitSet,
            ctrl: Box<[u8]>,
            values: Box<[MaybeUninit<T>]>,
            done: bool,
        }
        impl<T: Eq + Hash> Drop for RehashGuard<'_, T> {
            fn drop(&mut self) {
                if self.done {
                    return;
                }
                if core::mem::needs_drop::<T>() {
                    let mut cursor = 0usize;
                    while let Some(idx) = self.occupied.take_next_one(&mut cursor) {
                        unsafe {
                            let v = self.values.get_unchecked(idx).assume_init_read();
                            drop(v);
                        }
                    }
                    self.set.clear();
                } else {
                    self.set.ctrl.fill(0);
                    self.set.occupied.clear_all();
                    self.set.size = 0;
                }
            }
        }

        let occupied = BitSet::new(new_capacity);
        let ctrl = vec![0u8; new_capacity].into_boxed_slice();
        let values = alloc_uninit_slice(new_capacity);
        let mask = new_capacity - 1;
        let total_size = self.size;
        let mut cursor = 0usize;

        let mut guard = RehashGuard {
            set: self,
            occupied,
            ctrl,
            values,
            done: false,
        };

        while let Some(idx) = guard.set.occupied.take_next_one(&mut cursor) {
            unsafe { *guard.set.ctrl.get_unchecked_mut(idx) = 0 };
            guard.set.size -= 1;
            let v = unsafe { guard.set.values.get_unchecked(idx).assume_init_read() };
            let (mut dst, tag) = Hashing::hash_object_slot_and_tag(&v, mask);
            while guard.ctrl[dst] != 0 {
                dst = (dst + 1) & mask;
            }
            guard.ctrl[dst] = tag;
            guard.values[dst].write(v);
            guard.occupied.set(dst);
        }

        guard.set.occupied = core::mem::replace(&mut guard.occupied, BitSet::new(0));
        guard.set.ctrl = core::mem::replace(&mut guard.ctrl, Box::new([]));
        guard.set.values = core::mem::replace(&mut guard.values, Box::new([]));
        guard.set.size = total_size;
        guard.set.resize_threshold =
            ((new_capacity as f32 * guard.set.load_factor) as usize).max(1);
        guard.done = true;
        let new_threshold = guard.set.resize_threshold;
        if let Some(ref mut cb) = guard.set.resize_notifier {
            cb(new_threshold);
        }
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
        let mut remaining = self.size;
        for step in (1..len).rev() {
            let idx = (stop + step) & mask;
            if unsafe { self.occupied.get_unchecked(idx) } {
                remaining -= 1;
                if !predicate(unsafe { self.values.get_unchecked(idx).assume_init_ref() }) {
                    let v = self.remove_at(idx);
                    changed = true;
                    drop(v);
                }
                if remaining == 0 {
                    break;
                }
            }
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
        }
        changed
    }

    pub fn add_all(&mut self, other: &Self) -> bool
    where
        T: Clone,
    {
        if other.is_empty() {
            return false;
        }
        let mut changed = false;
        for v in other.iter() {
            let (idx, found, tag, hash) = self.find_slot_tagged_hash(v);
            if !found {
                self.insert_vacant(idx, tag, hash, v.clone());
                changed = true;
            }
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
                    Self::with_capacity(
                        self.size.max(Self::DEFAULT_INITIAL_CAPACITY),
                        self.load_factor,
                    )
                    .expect("valid set")
                });
                d.add(v.clone());
            }
        }
        diff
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
        if core::mem::needs_drop::<T>() {
            self.clear();
        }
    }
}

/// Clones elements and capacity config; any registered resize notifier is reset to `None`.
impl<T: Eq + Hash + Clone> Clone for ObjectHashSet<T> {
    fn clone(&self) -> Self {
        let mut cloned =
            Self::with_capacity(self.capacity(), self.load_factor).expect("valid clone config");
        for idx in self.occupied.iter_ones() {
            let v = unsafe { self.values[idx].assume_init_ref() }.clone();
            cloned.ctrl[idx] = self.ctrl[idx];
            cloned.values[idx].write(v);
            cloned.occupied.set(idx);
            cloned.size += 1;
            if cloned.size == self.size {
                break;
            }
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
impl<T: Eq + Hash> FusedIterator for ObjectHashSetIter<'_, T> {}

impl<T: Eq + Hash> FromIterator<T> for ObjectHashSet<T> {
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

impl<T: Eq + Hash> Extend<T> for ObjectHashSet<T> {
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

impl<'a, T: Eq + Hash> IntoIterator for &'a ObjectHashSet<T> {
    type Item = &'a T;
    type IntoIter = ObjectHashSetIter<'a, T>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

pub struct ObjectHashSetIntoIter<T: Eq + Hash> {
    occupied: BitSet,
    values: Box<[MaybeUninit<T>]>,
    word_cursor: usize,
    remaining: usize,
}

impl<T: Eq + Hash> Iterator for ObjectHashSetIntoIter<T> {
    type Item = T;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let idx = self.occupied.take_next_one(&mut self.word_cursor)?;
        self.remaining -= 1;
        Some(unsafe { self.values.get_unchecked(idx).assume_init_read() })
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl<T: Eq + Hash> ExactSizeIterator for ObjectHashSetIntoIter<T> {}
impl<T: Eq + Hash> FusedIterator for ObjectHashSetIntoIter<T> {}

impl<T: Eq + Hash> Drop for ObjectHashSetIntoIter<T> {
    fn drop(&mut self) {
        if core::mem::needs_drop::<T>() {
            while let Some(idx) = self.occupied.take_next_one(&mut self.word_cursor) {
                self.remaining -= 1;
                let v = unsafe { self.values.get_unchecked(idx).assume_init_read() };
                drop(v);
            }
        }
    }
}

impl<T: Eq + Hash> IntoIterator for ObjectHashSet<T> {
    type Item = T;
    type IntoIter = ObjectHashSetIntoIter<T>;

    fn into_iter(mut self) -> Self::IntoIter {
        let occupied = core::mem::replace(&mut self.occupied, BitSet::new(0));
        self.ctrl = Box::new([]);
        let values = core::mem::replace(&mut self.values, Box::new([]));
        let remaining = self.size;
        self.size = 0;
        ObjectHashSetIntoIter {
            occupied,
            values,
            word_cursor: 0,
            remaining,
        }
    }
}
