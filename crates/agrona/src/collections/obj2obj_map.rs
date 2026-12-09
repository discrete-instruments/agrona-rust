use alloc::{boxed::Box, string::ToString, vec};
use core::alloc::Layout;
use core::borrow::Borrow;
use core::fmt;
use core::hash::Hash;
use core::iter::FusedIterator;
use core::marker::PhantomData;
use core::mem::MaybeUninit;
use core::ops::Index;

use crate::bit_util::BitUtil;
use crate::collections::bitset::{BitSet, BitSetOnesIter};
use crate::collections::hashing::{Hashing, DEFAULT_LOAD_FACTOR};
use crate::collections::{alloc_uninit_slice, table_capacity_for, validate_load_factor};
use crate::error::AgronaError;

/// Open-addressing hash map from owned `K` keys to inline `V` values with 1-byte H2 metadata tags,
/// `Borrow<Q>` lookup, and branchless backward-shift deletion.
pub struct Object2ObjectHashMap<K: Eq + Hash, V> {
    occupied: BitSet,
    ctrl: Box<[u8]>,
    keys: Box<[MaybeUninit<K>]>,
    values: Box<[MaybeUninit<V>]>,
    load_factor: f32,
    resize_threshold: usize,
    size: usize,
}

impl<K: Eq + Hash, V> Object2ObjectHashMap<K, V> {
    pub const MIN_CAPACITY: usize = 8;

    #[inline]
    pub fn new() -> Self {
        Self::with_capacity(Self::MIN_CAPACITY, DEFAULT_LOAD_FACTOR)
            .expect("valid default map config")
    }

    pub fn with_capacity(initial_capacity: usize, load_factor: f32) -> Result<Self, AgronaError> {
        validate_load_factor(load_factor)?;
        let cap = BitUtil::find_next_positive_power_of_two_usize(
            initial_capacity.max(Self::MIN_CAPACITY),
        )
        .ok_or_else(|| AgronaError::InvalidArgument("initial_capacity overflow".to_string()))?;
        Self::validate_layouts(cap)?;

        Ok(Self {
            occupied: BitSet::new(cap),
            ctrl: vec![0u8; cap].into_boxed_slice(),
            keys: alloc_uninit_slice(cap),
            values: alloc_uninit_slice(cap),
            load_factor,
            resize_threshold: ((cap as f32 * load_factor) as usize).max(1),
            size: 0,
        })
    }

    fn validate_layouts(cap: usize) -> Result<(), AgronaError> {
        Layout::array::<u8>(cap)
            .and_then(|_| Layout::array::<MaybeUninit<K>>(cap))
            .and_then(|_| Layout::array::<MaybeUninit<V>>(cap))
            .map_err(|_| AgronaError::InvalidArgument("capacity layout overflow".to_string()))?;
        Ok(())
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
        self.keys.len()
    }

    #[inline(always)]
    fn mask(&self) -> usize {
        self.keys.len() - 1
    }

    #[inline]
    fn find_slot_tagged_hash<Q>(&self, key: &Q) -> (usize, bool, u8, u64)
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let mask = self.mask();
        let hash = Hashing::hash_object_u64(key);
        let (mut index, tag) = Hashing::slot_and_tag_from_u64(hash, mask);
        loop {
            // SAFETY: `index` is masked to `ctrl.len() - 1 == keys.len() - 1`.
            let c = unsafe { *self.ctrl.get_unchecked(index) };
            if c == 0 {
                return (index, false, tag, hash);
            }
            if c == tag
                && unsafe { self.keys.get_unchecked(index).assume_init_ref() }.borrow() == key
            {
                return (index, true, tag, hash);
            }
            index = (index + 1) & mask;
        }
    }

    #[inline]
    fn find_slot_tagged<Q>(&self, key: &Q) -> (usize, bool, u8)
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let (idx, found, tag, _) = self.find_slot_tagged_hash(key);
        (idx, found, tag)
    }

    #[inline]
    fn insert_vacant(&mut self, mut idx: usize, mut tag: u8, hash: u64, key: K, value: V) -> usize {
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
            self.keys.get_unchecked_mut(idx).write(key);
            self.values.get_unchecked_mut(idx).write(value);
            self.occupied.set_unchecked(idx);
        }
        self.size += 1;
        idx
    }

    #[inline]
    fn remove_at(&mut self, idx: usize) -> (K, V) {
        let (k, v) = unsafe {
            let k = self.keys.get_unchecked(idx).assume_init_read();
            let v = self.values.get_unchecked(idx).assume_init_read();
            *self.ctrl.get_unchecked_mut(idx) = 0;
            self.occupied.clear_unchecked(idx);
            (k, v)
        };
        self.size -= 1;
        self.compact_chain(idx);
        (k, v)
    }

    #[inline]
    pub fn contains_key<Q>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.find_slot_tagged(key).1
    }

    #[inline]
    pub fn get<Q>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let (idx, found, _) = self.find_slot_tagged(key);
        if found {
            Some(unsafe { self.values.get_unchecked(idx).assume_init_ref() })
        } else {
            None
        }
    }

    #[inline]
    pub fn get_mut<Q>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let (idx, found, _) = self.find_slot_tagged(key);
        if found {
            Some(unsafe { self.values.get_unchecked_mut(idx).assume_init_mut() })
        } else {
            None
        }
    }

    #[inline]
    pub fn entry(&mut self, key: K) -> Object2ObjectEntry<'_, K, V> {
        let (idx, found, tag, hash) = self.find_slot_tagged_hash(&key);
        if found {
            drop(key);
            Object2ObjectEntry::Occupied(Object2ObjectOccupiedEntry {
                map: self,
                index: idx,
            })
        } else {
            Object2ObjectEntry::Vacant(Object2ObjectVacantEntry {
                map: self,
                index: idx,
                tag,
                hash,
                key,
            })
        }
    }

    #[inline]
    pub fn put(&mut self, key: K, value: V) -> Option<V> {
        let (idx, found, tag, hash) = self.find_slot_tagged_hash(&key);
        if found {
            let old = unsafe { self.values.get_unchecked(idx).assume_init_read() };
            unsafe { self.values.get_unchecked_mut(idx).write(value) };
            Some(old)
        } else {
            self.insert_vacant(idx, tag, hash, key, value);
            None
        }
    }

    pub fn compute_if_absent<F: FnOnce(&K) -> V>(&mut self, key: K, mapping_fn: F) -> &mut V {
        self.entry(key).or_insert_with_key(mapping_fn)
    }

    #[inline]
    pub fn remove<Q>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let (idx, found, _) = self.find_slot_tagged(key);
        if !found {
            return None;
        }
        let (k, old) = self.remove_at(idx);
        drop(k);
        Some(old)
    }

    #[inline]
    pub fn remove_key<Q>(&mut self, key: &Q) -> bool
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.remove(key).is_some()
    }

    pub fn retain<F: FnMut(&K, &mut V) -> bool>(&mut self, mut predicate: F) {
        if self.size == 0 {
            return;
        }
        let len = self.keys.len();
        let mask = len - 1;
        let stop = (0..len)
            .find(|&i| !self.occupied.get(i))
            .expect("open-addressing table always has an empty slot");
        let mut remaining = self.size;
        for step in (1..len).rev() {
            let idx = (stop + step) & mask;
            if unsafe { self.occupied.get_unchecked(idx) } {
                remaining -= 1;
                let keep = unsafe {
                    predicate(
                        self.keys.get_unchecked(idx).assume_init_ref(),
                        self.values.get_unchecked_mut(idx).assume_init_mut(),
                    )
                };
                if !keep {
                    let (k, v) = self.remove_at(idx);
                    drop(k);
                    drop(v);
                }
                if remaining == 0 {
                    break;
                }
            }
        }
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
                unsafe { self.keys.get_unchecked(index).assume_init_ref() },
                mask,
            );
            if (delete_index.wrapping_sub(hash) & mask) < (index.wrapping_sub(hash) & mask) {
                unsafe {
                    let k = self.keys.get_unchecked(index).assume_init_read();
                    let v = self.values.get_unchecked(index).assume_init_read();
                    self.keys.get_unchecked_mut(delete_index).write(k);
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
        if !core::mem::needs_drop::<K>() && !core::mem::needs_drop::<V>() {
            self.ctrl.fill(0);
            self.occupied.clear_all();
            self.size = 0;
            return;
        }
        let mut cursor = 0usize;
        while let Some(idx) = self.occupied.take_next_one(&mut cursor) {
            unsafe { *self.ctrl.get_unchecked_mut(idx) = 0 };
            self.size -= 1;
            let k = unsafe { self.keys.get_unchecked(idx).assume_init_read() };
            let v = unsafe { self.values.get_unchecked(idx).assume_init_read() };
            drop(k);
            drop(v);
        }
    }

    pub fn reserve(&mut self, additional: usize) {
        let needed = self.size.saturating_add(additional);
        if needed > self.resize_threshold {
            let new_cap = table_capacity_for(needed, self.load_factor, Self::MIN_CAPACITY)
                .expect("capacity overflow");
            if new_cap > self.keys.len() {
                self.rehash(new_cap);
            }
        }
    }

    pub fn compact(&mut self) {
        let new_cap = table_capacity_for(self.size, self.load_factor, Self::MIN_CAPACITY)
            .expect("capacity overflow");
        if new_cap < self.keys.len() {
            self.rehash(new_cap);
        }
    }

    #[cold]
    #[inline(never)]
    fn increase_capacity(&mut self) {
        let new_cap = self.keys.len().checked_shl(1).expect("capacity overflow");
        self.rehash(new_cap);
    }

    fn rehash(&mut self, new_capacity: usize) {
        Self::validate_layouts(new_capacity).expect("capacity layout overflow");
        struct RehashGuard<'a, K: Eq + Hash, V> {
            map: &'a mut Object2ObjectHashMap<K, V>,
            occupied: BitSet,
            ctrl: Box<[u8]>,
            keys: Box<[MaybeUninit<K>]>,
            values: Box<[MaybeUninit<V>]>,
            done: bool,
        }
        impl<K: Eq + Hash, V> Drop for RehashGuard<'_, K, V> {
            fn drop(&mut self) {
                if self.done {
                    return;
                }
                if core::mem::needs_drop::<K>() || core::mem::needs_drop::<V>() {
                    let mut cursor = 0usize;
                    while let Some(idx) = self.occupied.take_next_one(&mut cursor) {
                        unsafe {
                            let k = self.keys.get_unchecked(idx).assume_init_read();
                            let v = self.values.get_unchecked(idx).assume_init_read();
                            drop(k);
                            drop(v);
                        }
                    }
                    self.map.clear();
                } else {
                    self.map.ctrl.fill(0);
                    self.map.occupied.clear_all();
                    self.map.size = 0;
                }
            }
        }

        let occupied = BitSet::new(new_capacity);
        let ctrl = vec![0u8; new_capacity].into_boxed_slice();
        let keys = alloc_uninit_slice(new_capacity);
        let values = alloc_uninit_slice(new_capacity);
        let mask = new_capacity - 1;
        let total_size = self.size;
        let mut cursor = 0usize;

        let mut guard = RehashGuard::<K, V> {
            map: self,
            occupied,
            ctrl,
            keys,
            values,
            done: false,
        };

        while let Some(idx) = guard.map.occupied.take_next_one(&mut cursor) {
            unsafe { *guard.map.ctrl.get_unchecked_mut(idx) = 0 };
            guard.map.size -= 1;
            let k = unsafe { guard.map.keys.get_unchecked(idx).assume_init_read() };
            let v = unsafe { guard.map.values.get_unchecked(idx).assume_init_read() };
            let (mut dst, tag) = Hashing::hash_object_slot_and_tag(&k, mask);
            while guard.ctrl[dst] != 0 {
                dst = (dst + 1) & mask;
            }
            guard.ctrl[dst] = tag;
            guard.keys[dst].write(k);
            guard.values[dst].write(v);
            guard.occupied.set(dst);
        }

        guard.map.occupied = core::mem::replace(&mut guard.occupied, BitSet::new(0));
        guard.map.ctrl = core::mem::replace(&mut guard.ctrl, Box::new([]));
        guard.map.keys = core::mem::replace(&mut guard.keys, Box::new([]));
        guard.map.values = core::mem::replace(&mut guard.values, Box::new([]));
        guard.map.size = total_size;
        guard.map.resize_threshold =
            ((new_capacity as f32 * guard.map.load_factor) as usize).max(1);
        guard.done = true;
    }

    #[inline]
    pub fn iter(&self) -> Object2ObjectIter<'_, K, V> {
        Object2ObjectIter {
            ones: self.occupied.iter_ones(),
            keys: &self.keys,
            values: &self.values,
            remaining: self.size,
        }
    }

    #[inline]
    pub fn iter_mut(&mut self) -> Object2ObjectIterMut<'_, K, V> {
        Object2ObjectIterMut {
            ones: self.occupied.iter_ones(),
            keys: &self.keys,
            values_ptr: self.values.as_mut_ptr(),
            remaining: self.size,
            _marker: PhantomData,
        }
    }

    #[inline]
    pub fn keys(&self) -> impl ExactSizeIterator<Item = &K> + '_ {
        self.iter().map(|(k, _)| k)
    }

    #[inline]
    pub fn values(&self) -> impl ExactSizeIterator<Item = &V> + '_ {
        self.iter().map(|(_, v)| v)
    }

    #[inline]
    pub fn values_mut(&mut self) -> impl ExactSizeIterator<Item = &mut V> + '_ {
        self.iter_mut().map(|(_, v)| v)
    }
}

impl<K: Eq + Hash, V> Default for Object2ObjectHashMap<K, V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: Eq + Hash, V> Drop for Object2ObjectHashMap<K, V> {
    fn drop(&mut self) {
        if core::mem::needs_drop::<K>() || core::mem::needs_drop::<V>() {
            self.clear();
        }
    }
}

impl<K: Eq + Hash + Clone, V: Clone> Clone for Object2ObjectHashMap<K, V> {
    fn clone(&self) -> Self {
        let mut cloned =
            Self::with_capacity(self.capacity(), self.load_factor).expect("valid clone config");
        for idx in self.occupied.iter_ones() {
            let k = unsafe { self.keys[idx].assume_init_ref() }.clone();
            let v = unsafe { self.values[idx].assume_init_ref() }.clone();
            cloned.ctrl[idx] = self.ctrl[idx];
            cloned.keys[idx].write(k);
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

impl<K: Eq + Hash, V: PartialEq> PartialEq for Object2ObjectHashMap<K, V> {
    fn eq(&self, other: &Self) -> bool {
        if self.size != other.size {
            return false;
        }
        for (k, v) in self.iter() {
            if other.get(k) != Some(v) {
                return false;
            }
        }
        true
    }
}

impl<K: Eq + Hash, V: Eq> Eq for Object2ObjectHashMap<K, V> {}

impl<K: Eq + Hash + fmt::Debug, V: fmt::Debug> fmt::Debug for Object2ObjectHashMap<K, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

pub struct Object2ObjectIter<'a, K: Eq + Hash, V> {
    ones: BitSetOnesIter<'a>,
    keys: &'a [MaybeUninit<K>],
    values: &'a [MaybeUninit<V>],
    remaining: usize,
}

impl<'a, K: Eq + Hash, V> Iterator for Object2ObjectIter<'a, K, V> {
    type Item = (&'a K, &'a V);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let idx = self.ones.next()?;
        self.remaining -= 1;
        Some((unsafe { self.keys[idx].assume_init_ref() }, unsafe {
            self.values[idx].assume_init_ref()
        }))
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl<K: Eq + Hash, V> ExactSizeIterator for Object2ObjectIter<'_, K, V> {}
impl<K: Eq + Hash, V> FusedIterator for Object2ObjectIter<'_, K, V> {}

pub struct Object2ObjectIterMut<'a, K: Eq + Hash, V> {
    ones: BitSetOnesIter<'a>,
    keys: &'a [MaybeUninit<K>],
    values_ptr: *mut MaybeUninit<V>,
    remaining: usize,
    _marker: PhantomData<&'a mut V>,
}

// SAFETY: `keys` shares `&K` (`K: Sync`) and `values_ptr` yields disjoint `&mut V` per iteration.
unsafe impl<K: Eq + Hash + Sync, V: Send> Send for Object2ObjectIterMut<'_, K, V> {}
unsafe impl<K: Eq + Hash + Sync, V: Sync> Sync for Object2ObjectIterMut<'_, K, V> {}

impl<'a, K: Eq + Hash, V> Iterator for Object2ObjectIterMut<'a, K, V> {
    type Item = (&'a K, &'a mut V);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let idx = self.ones.next()?;
        self.remaining -= 1;
        unsafe {
            let k = self.keys.get_unchecked(idx).assume_init_ref();
            let v = (*self.values_ptr.add(idx)).assume_init_mut();
            Some((k, v))
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl<K: Eq + Hash, V> ExactSizeIterator for Object2ObjectIterMut<'_, K, V> {}
impl<K: Eq + Hash, V> FusedIterator for Object2ObjectIterMut<'_, K, V> {}

impl<K, Q, V> Index<&Q> for Object2ObjectHashMap<K, V>
where
    K: Eq + Hash + Borrow<Q>,
    Q: Eq + Hash + ?Sized,
{
    type Output = V;

    #[inline]
    fn index(&self, key: &Q) -> &Self::Output {
        self.get(key).expect("no entry found for key")
    }
}

impl<K: Eq + Hash, V> FromIterator<(K, V)> for Object2ObjectHashMap<K, V> {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(iter: I) -> Self {
        let iter = iter.into_iter();
        let (lower, _) = iter.size_hint();
        let cap = table_capacity_for(lower, DEFAULT_LOAD_FACTOR, Self::MIN_CAPACITY)
            .expect("capacity overflow");
        let mut map = Self::with_capacity(cap, DEFAULT_LOAD_FACTOR).expect("valid map config");
        for (k, v) in iter {
            map.put(k, v);
        }
        map
    }
}

impl<K: Eq + Hash, V> Extend<(K, V)> for Object2ObjectHashMap<K, V> {
    fn extend<I: IntoIterator<Item = (K, V)>>(&mut self, iter: I) {
        let iter = iter.into_iter();
        let (lower, _) = iter.size_hint();
        if lower > 0 {
            self.reserve(lower);
        }
        for (k, v) in iter {
            self.put(k, v);
        }
    }
}

impl<'a, K: Eq + Hash, V> IntoIterator for &'a Object2ObjectHashMap<K, V> {
    type Item = (&'a K, &'a V);
    type IntoIter = Object2ObjectIter<'a, K, V>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a, K: Eq + Hash, V> IntoIterator for &'a mut Object2ObjectHashMap<K, V> {
    type Item = (&'a K, &'a mut V);
    type IntoIter = Object2ObjectIterMut<'a, K, V>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

pub struct Object2ObjectIntoIter<K: Eq + Hash, V> {
    occupied: BitSet,
    keys: Box<[MaybeUninit<K>]>,
    values: Box<[MaybeUninit<V>]>,
    word_cursor: usize,
    remaining: usize,
}

impl<K: Eq + Hash, V> Iterator for Object2ObjectIntoIter<K, V> {
    type Item = (K, V);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let idx = self.occupied.take_next_one(&mut self.word_cursor)?;
        self.remaining -= 1;
        let k = unsafe { self.keys.get_unchecked(idx).assume_init_read() };
        let v = unsafe { self.values.get_unchecked(idx).assume_init_read() };
        Some((k, v))
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl<K: Eq + Hash, V> ExactSizeIterator for Object2ObjectIntoIter<K, V> {}
impl<K: Eq + Hash, V> FusedIterator for Object2ObjectIntoIter<K, V> {}

impl<K: Eq + Hash, V> Drop for Object2ObjectIntoIter<K, V> {
    fn drop(&mut self) {
        if core::mem::needs_drop::<K>() || core::mem::needs_drop::<V>() {
            while let Some(idx) = self.occupied.take_next_one(&mut self.word_cursor) {
                self.remaining -= 1;
                let k = unsafe { self.keys.get_unchecked(idx).assume_init_read() };
                let v = unsafe { self.values.get_unchecked(idx).assume_init_read() };
                drop(k);
                drop(v);
            }
        }
    }
}

impl<K: Eq + Hash, V> IntoIterator for Object2ObjectHashMap<K, V> {
    type Item = (K, V);
    type IntoIter = Object2ObjectIntoIter<K, V>;

    fn into_iter(mut self) -> Self::IntoIter {
        let occupied = core::mem::replace(&mut self.occupied, BitSet::new(0));
        self.ctrl = Box::new([]);
        let keys = core::mem::replace(&mut self.keys, Box::new([]));
        let values = core::mem::replace(&mut self.values, Box::new([]));
        let remaining = self.size;
        self.size = 0;
        Object2ObjectIntoIter {
            occupied,
            keys,
            values,
            word_cursor: 0,
            remaining,
        }
    }
}

/// Entry view into an [`Object2ObjectHashMap`] for single-probe inspect/insert/update.
pub enum Object2ObjectEntry<'a, K: Eq + Hash, V> {
    Occupied(Object2ObjectOccupiedEntry<'a, K, V>),
    Vacant(Object2ObjectVacantEntry<'a, K, V>),
}

/// Occupied entry handle for [`Object2ObjectHashMap`].
pub struct Object2ObjectOccupiedEntry<'a, K: Eq + Hash, V> {
    map: &'a mut Object2ObjectHashMap<K, V>,
    index: usize,
}

/// Vacant entry handle for [`Object2ObjectHashMap`].
pub struct Object2ObjectVacantEntry<'a, K: Eq + Hash, V> {
    map: &'a mut Object2ObjectHashMap<K, V>,
    index: usize,
    tag: u8,
    hash: u64,
    key: K,
}

impl<'a, K: Eq + Hash, V> Object2ObjectEntry<'a, K, V> {
    #[inline]
    pub fn key(&self) -> &K {
        match self {
            Self::Occupied(e) => e.key(),
            Self::Vacant(e) => e.key(),
        }
    }

    #[inline]
    pub fn or_insert(self, default: V) -> &'a mut V {
        match self {
            Self::Occupied(e) => e.into_mut(),
            Self::Vacant(e) => e.insert(default),
        }
    }

    #[inline]
    pub fn or_insert_with<F: FnOnce() -> V>(self, default: F) -> &'a mut V {
        match self {
            Self::Occupied(e) => e.into_mut(),
            Self::Vacant(e) => e.insert(default()),
        }
    }

    #[inline]
    pub fn or_insert_with_key<F: FnOnce(&K) -> V>(self, default: F) -> &'a mut V {
        match self {
            Self::Occupied(e) => e.into_mut(),
            Self::Vacant(e) => {
                let v = default(e.key());
                e.insert(v)
            }
        }
    }

    #[inline]
    pub fn or_default(self) -> &'a mut V
    where
        V: Default,
    {
        match self {
            Self::Occupied(e) => e.into_mut(),
            Self::Vacant(e) => e.insert(V::default()),
        }
    }

    #[inline]
    pub fn and_modify<F: FnOnce(&mut V)>(mut self, f: F) -> Self {
        if let Self::Occupied(ref mut e) = self {
            f(e.get_mut());
        }
        self
    }
}

impl<'a, K: Eq + Hash, V> Object2ObjectOccupiedEntry<'a, K, V> {
    #[inline]
    pub fn key(&self) -> &K {
        unsafe { self.map.keys.get_unchecked(self.index).assume_init_ref() }
    }

    #[inline]
    pub fn get(&self) -> &V {
        unsafe { self.map.values.get_unchecked(self.index).assume_init_ref() }
    }

    #[inline]
    pub fn get_mut(&mut self) -> &mut V {
        unsafe {
            self.map
                .values
                .get_unchecked_mut(self.index)
                .assume_init_mut()
        }
    }

    #[inline]
    pub fn into_mut(self) -> &'a mut V {
        unsafe {
            self.map
                .values
                .get_unchecked_mut(self.index)
                .assume_init_mut()
        }
    }

    #[inline]
    pub fn insert(&mut self, value: V) -> V {
        let old = unsafe { self.map.values.get_unchecked(self.index).assume_init_read() };
        unsafe { self.map.values.get_unchecked_mut(self.index).write(value) };
        old
    }

    #[inline]
    pub fn remove(self) -> V {
        self.remove_entry().1
    }

    #[inline]
    pub fn remove_entry(self) -> (K, V) {
        self.map.remove_at(self.index)
    }
}

impl<'a, K: Eq + Hash, V> Object2ObjectVacantEntry<'a, K, V> {
    #[inline]
    pub fn key(&self) -> &K {
        &self.key
    }

    #[inline]
    pub fn into_key(self) -> K {
        self.key
    }

    #[inline]
    pub fn insert(self, value: V) -> &'a mut V {
        let idx = self
            .map
            .insert_vacant(self.index, self.tag, self.hash, self.key, value);
        unsafe { self.map.values.get_unchecked_mut(idx).assume_init_mut() }
    }
}
