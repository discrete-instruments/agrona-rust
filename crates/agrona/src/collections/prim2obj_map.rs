use alloc::alloc::Layout;
use alloc::{boxed::Box, string::ToString, vec};
use core::fmt;
use core::iter::FusedIterator;
use core::marker::PhantomData;
use core::mem::MaybeUninit;
use core::ops::Index;

use crate::bit_util::BitUtil;
use crate::collections::bitset::{BitSet, BitSetOnesIter};
use crate::collections::hashing::DEFAULT_LOAD_FACTOR;
use crate::collections::{
    alloc_uninit_slice, table_capacity_for, validate_load_factor, PrimitiveInt,
};
use crate::error::AgronaError;

/// Open-addressing hash map from primitive integer keys to inline Rust values `V`.
///
/// Uses a 1-bit-per-slot `BitSet` + SoA `keys`/`values` arrays so `Option<V>` can also be stored
/// directly (`Int2NullableObjectHashMap<T> = Prim2ObjectHashMap<i32, Option<T>>`), eliminating
/// `NullReference` bugs (#418, #423) by construction.
pub struct Prim2ObjectHashMap<K: PrimitiveInt, V> {
    occupied: BitSet,
    keys: Box<[K]>,
    values: Box<[MaybeUninit<V>]>,
    load_factor: f32,
    resize_threshold: usize,
    size: usize,
}

impl<K: PrimitiveInt, V> Prim2ObjectHashMap<K, V> {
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
        .filter(|&c| {
            Layout::array::<K>(c).is_ok()
                && Layout::array::<MaybeUninit<V>>(c).is_ok()
                && Layout::array::<u64>(c.div_ceil(64)).is_ok()
        })
        .ok_or_else(|| AgronaError::InvalidArgument("initial_capacity overflow".to_string()))?;

        let values = alloc_uninit_slice(cap);
        Ok(Self {
            occupied: BitSet::new(cap),
            keys: vec![K::ZERO; cap].into_boxed_slice(),
            values,
            load_factor,
            resize_threshold: ((cap as f32 * load_factor) as usize).max(1),
            size: 0,
        })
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

    #[inline]
    pub fn load_factor(&self) -> f32 {
        self.load_factor
    }

    #[inline(always)]
    fn mask(&self) -> usize {
        self.keys.len() - 1
    }

    #[inline]
    fn find_slot(&self, key: K) -> (usize, bool) {
        let mask = self.mask();
        let mut index = key.hash_masked(mask);
        loop {
            // SAFETY: `index` is masked to `keys.len() - 1` which matches `occupied` bit length.
            if unsafe { !self.occupied.get_unchecked(index) } {
                return (index, false);
            }
            if unsafe { *self.keys.get_unchecked(index) } == key {
                return (index, true);
            }
            index = (index + 1) & mask;
        }
    }

    #[inline]
    fn find_empty_slot(&self, key: K) -> usize {
        let mask = self.mask();
        let mut index = key.hash_masked(mask);
        while unsafe { self.occupied.get_unchecked(index) } {
            index = (index + 1) & mask;
        }
        index
    }

    #[inline]
    fn insert_vacant(&mut self, mut idx: usize, key: K, value: V) -> usize {
        if self.size + 1 > self.resize_threshold {
            self.increase_capacity();
            idx = self.find_empty_slot(key);
        }
        // SAFETY: `idx` is in bounds and currently vacant.
        unsafe {
            *self.keys.get_unchecked_mut(idx) = key;
            self.values.get_unchecked_mut(idx).write(value);
            self.occupied.set_unchecked(idx);
        }
        self.size += 1;
        idx
    }

    #[inline]
    fn remove_at(&mut self, idx: usize) -> V {
        // SAFETY: `idx` is occupied.
        let old = unsafe { self.values.get_unchecked(idx).assume_init_read() };
        unsafe { self.occupied.clear_unchecked(idx) };
        self.size -= 1;
        self.compact_chain(idx);
        old
    }

    #[inline]
    pub fn contains_key(&self, key: K) -> bool {
        self.find_slot(key).1
    }

    #[inline]
    pub fn get(&self, key: K) -> Option<&V> {
        let (idx, found) = self.find_slot(key);
        if found {
            // SAFETY: `occupied.get(idx)` is true.
            Some(unsafe { self.values.get_unchecked(idx).assume_init_ref() })
        } else {
            None
        }
    }

    #[inline]
    pub fn get_mut(&mut self, key: K) -> Option<&mut V> {
        let (idx, found) = self.find_slot(key);
        if found {
            // SAFETY: `occupied.get(idx)` is true.
            Some(unsafe { self.values.get_unchecked_mut(idx).assume_init_mut() })
        } else {
            None
        }
    }

    pub fn contains_value(&self, value: &V) -> bool
    where
        V: PartialEq,
    {
        for idx in self.occupied.iter_ones() {
            // SAFETY: `idx` is occupied.
            if unsafe { self.values.get_unchecked(idx).assume_init_ref() } == value {
                return true;
            }
        }
        false
    }

    #[inline]
    pub fn entry(&mut self, key: K) -> Prim2ObjectEntry<'_, K, V> {
        let (idx, found) = self.find_slot(key);
        if found {
            Prim2ObjectEntry::Occupied(Prim2ObjectOccupiedEntry {
                map: self,
                index: idx,
                key,
            })
        } else {
            Prim2ObjectEntry::Vacant(Prim2ObjectVacantEntry {
                map: self,
                index: idx,
                key,
            })
        }
    }

    #[inline]
    pub fn put(&mut self, key: K, value: V) -> Option<V> {
        let (idx, found) = self.find_slot(key);
        if found {
            // SAFETY: `idx` is occupied.
            let old = unsafe { self.values.get_unchecked(idx).assume_init_read() };
            unsafe { self.values.get_unchecked_mut(idx).write(value) };
            Some(old)
        } else {
            self.insert_vacant(idx, key, value);
            None
        }
    }

    #[inline]
    pub fn put_if_absent(&mut self, key: K, value: V) -> Option<&V> {
        let (idx, found) = self.find_slot(key);
        if found {
            Some(unsafe { self.values.get_unchecked(idx).assume_init_ref() })
        } else {
            self.insert_vacant(idx, key, value);
            None
        }
    }

    #[inline]
    pub fn compute_if_absent<F: FnOnce(K) -> V>(&mut self, key: K, mapping_fn: F) -> &mut V {
        let (idx, found) = self.find_slot(key);
        if found {
            return unsafe { self.values.get_unchecked_mut(idx).assume_init_mut() };
        }
        let val = mapping_fn(key);
        let inserted = self.insert_vacant(idx, key, val);
        unsafe { self.values.get_unchecked_mut(inserted).assume_init_mut() }
    }

    pub fn replace(&mut self, key: K, value: V) -> Option<V> {
        let (idx, found) = self.find_slot(key);
        if found {
            let old = unsafe { self.values[idx].assume_init_read() };
            self.values[idx].write(value);
            Some(old)
        } else {
            None
        }
    }

    pub fn replace_if(&mut self, key: K, old_value: &V, new_value: V) -> bool
    where
        V: PartialEq,
    {
        let (idx, found) = self.find_slot(key);
        if found && unsafe { self.values[idx].assume_init_ref() } == old_value {
            let old = unsafe { self.values[idx].assume_init_read() };
            self.values[idx].write(new_value);
            drop(old);
            true
        } else {
            false
        }
    }

    #[inline]
    pub fn remove(&mut self, key: K) -> Option<V> {
        let (idx, found) = self.find_slot(key);
        if !found {
            return None;
        }
        Some(self.remove_at(idx))
    }

    /// Removes `key`, returning `true` if `key` was present (including when `V = Option<T>` and
    /// the stored value is `None` — matching commit #418).
    #[inline]
    pub fn remove_key(&mut self, key: K) -> bool {
        self.remove(key).is_some()
    }

    pub fn remove_entry(&mut self, key: K, value: &V) -> bool
    where
        V: PartialEq,
    {
        let (idx, found) = self.find_slot(key);
        if found && unsafe { self.values.get_unchecked(idx).assume_init_ref() } == value {
            let old = self.remove_at(idx);
            drop(old);
            true
        } else {
            false
        }
    }

    pub fn retain<F: FnMut(K, &mut V) -> bool>(&mut self, mut predicate: F) {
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
            if remaining == 0 {
                break;
            }
            let idx = (stop + step) & mask;
            if unsafe { self.occupied.get_unchecked(idx) } {
                remaining -= 1;
                let k = unsafe { *self.keys.get_unchecked(idx) };
                let keep = predicate(k, unsafe {
                    self.values.get_unchecked_mut(idx).assume_init_mut()
                });
                if !keep {
                    let old = self.remove_at(idx);
                    drop(old);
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
            if unsafe { !self.occupied.get_unchecked(index) } {
                break;
            }
            let k = unsafe { *self.keys.get_unchecked(index) };
            let hash = k.hash_masked(mask);
            if (delete_index.wrapping_sub(hash) & mask) < (index.wrapping_sub(hash) & mask) {
                unsafe {
                    *self.keys.get_unchecked_mut(delete_index) = k;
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
        struct ClearGuard<'a, K: PrimitiveInt, V> {
            map: &'a mut Prim2ObjectHashMap<K, V>,
            cursor: usize,
        }
        impl<K: PrimitiveInt, V> Drop for ClearGuard<'_, K, V> {
            fn drop(&mut self) {
                while let Some(idx) = self.map.occupied.take_next_one(&mut self.cursor) {
                    self.map.size -= 1;
                    if core::mem::needs_drop::<V>() {
                        unsafe { self.map.values.get_unchecked_mut(idx).assume_init_drop() };
                    }
                }
            }
        }
        if !core::mem::needs_drop::<V>() {
            self.occupied.clear_all();
            self.size = 0;
            return;
        }
        let mut guard = ClearGuard {
            map: self,
            cursor: 0,
        };
        while let Some(idx) = guard.map.occupied.take_next_one(&mut guard.cursor) {
            guard.map.size -= 1;
            // SAFETY: bit was set in `occupied` and cleared before drop.
            unsafe { guard.map.values.get_unchecked_mut(idx).assume_init_drop() };
        }
        core::mem::forget(guard);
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
        assert!(
            Layout::array::<K>(new_capacity).is_ok()
                && Layout::array::<MaybeUninit<V>>(new_capacity).is_ok()
                && Layout::array::<u64>(new_capacity.div_ceil(64)).is_ok(),
            "capacity layout overflow"
        );
        let mut new_occupied = BitSet::new(new_capacity);
        let mut new_keys = vec![K::ZERO; new_capacity].into_boxed_slice();
        let mut new_values = alloc_uninit_slice(new_capacity);
        let mask = new_capacity - 1;

        for idx in self.occupied.iter_ones() {
            let k = unsafe { *self.keys.get_unchecked(idx) };
            let v = unsafe { self.values.get_unchecked(idx).assume_init_read() };
            let mut dst = k.hash_masked(mask);
            while unsafe { new_occupied.get_unchecked(dst) } {
                dst = (dst + 1) & mask;
            }
            unsafe {
                *new_keys.get_unchecked_mut(dst) = k;
                new_values.get_unchecked_mut(dst).write(v);
                new_occupied.set_unchecked(dst);
            }
        }

        self.occupied = new_occupied;
        self.keys = new_keys;
        self.values = new_values;
        self.resize_threshold = ((new_capacity as f32 * self.load_factor) as usize).max(1);
    }

    #[inline]
    pub fn iter(&self) -> Prim2ObjectIter<'_, K, V> {
        Prim2ObjectIter {
            ones: self.occupied.iter_ones(),
            keys: &self.keys,
            values: &self.values,
            remaining: self.size,
        }
    }

    #[inline]
    pub fn iter_mut(&mut self) -> Prim2ObjectIterMut<'_, K, V> {
        Prim2ObjectIterMut {
            ones: self.occupied.iter_ones(),
            keys: &self.keys,
            values_ptr: self.values.as_mut_ptr(),
            remaining: self.size,
            _marker: PhantomData,
        }
    }

    #[inline]
    pub fn keys(&self) -> impl Iterator<Item = K> + '_ {
        self.iter().map(|(k, _)| k)
    }

    #[inline]
    pub fn values(&self) -> impl Iterator<Item = &V> + '_ {
        self.iter().map(|(_, v)| v)
    }

    #[inline]
    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut V> + '_ {
        self.iter_mut().map(|(_, v)| v)
    }
}

impl<K: PrimitiveInt, V> Default for Prim2ObjectHashMap<K, V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: PrimitiveInt, V> Drop for Prim2ObjectHashMap<K, V> {
    fn drop(&mut self) {
        if core::mem::needs_drop::<V>() {
            self.clear();
        }
    }
}

impl<K: PrimitiveInt, V: Clone> Clone for Prim2ObjectHashMap<K, V> {
    fn clone(&self) -> Self {
        let cap = self.capacity();
        let mut cloned = Self::with_capacity(cap, self.load_factor).expect("valid clone config");
        for idx in self.occupied.iter_ones() {
            cloned.keys[idx] = self.keys[idx];
            // If `V::clone()` panics, `cloned` drops only slots already marked in `cloned.occupied`.
            let v = unsafe { self.values[idx].assume_init_ref() }.clone();
            cloned.values[idx].write(v);
            cloned.occupied.set(idx);
            cloned.size += 1;
        }
        cloned
    }
}

impl<K: PrimitiveInt, V: PartialEq> PartialEq for Prim2ObjectHashMap<K, V> {
    fn eq(&self, other: &Self) -> bool {
        if self.size != other.size {
            return false;
        }
        // Commit #423: `other.get(k)` distinguishes `None` (absent) from `Some(&None)` (present null).
        for (k, v) in self.iter() {
            if other.get(k) != Some(v) {
                return false;
            }
        }
        true
    }
}

impl<K: PrimitiveInt, V: Eq> Eq for Prim2ObjectHashMap<K, V> {}

impl<K: PrimitiveInt + fmt::Debug, V: fmt::Debug> fmt::Debug for Prim2ObjectHashMap<K, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

pub struct Prim2ObjectIter<'a, K: PrimitiveInt, V> {
    ones: BitSetOnesIter<'a>,
    keys: &'a [K],
    values: &'a [MaybeUninit<V>],
    remaining: usize,
}

impl<'a, K: PrimitiveInt, V> Iterator for Prim2ObjectIter<'a, K, V> {
    type Item = (K, &'a V);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let idx = self.ones.next()?;
        self.remaining -= 1;
        Some((self.keys[idx], unsafe {
            self.values[idx].assume_init_ref()
        }))
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl<K: PrimitiveInt, V> ExactSizeIterator for Prim2ObjectIter<'_, K, V> {}
impl<K: PrimitiveInt, V> FusedIterator for Prim2ObjectIter<'_, K, V> {}

pub struct Prim2ObjectIterMut<'a, K: PrimitiveInt, V> {
    ones: BitSetOnesIter<'a>,
    keys: &'a [K],
    values_ptr: *mut MaybeUninit<V>,
    remaining: usize,
    _marker: PhantomData<&'a mut V>,
}

impl<'a, K: PrimitiveInt, V> Iterator for Prim2ObjectIterMut<'a, K, V> {
    type Item = (K, &'a mut V);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let idx = self.ones.next()?;
        self.remaining -= 1;
        // SAFETY: `idx` is valid, occupied, and yielded strictly once in ascending order.
        unsafe {
            let k = *self.keys.get_unchecked(idx);
            let v_ref = (*self.values_ptr.add(idx)).assume_init_mut();
            Some((k, v_ref))
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl<K: PrimitiveInt, V> ExactSizeIterator for Prim2ObjectIterMut<'_, K, V> {}
impl<K: PrimitiveInt, V> FusedIterator for Prim2ObjectIterMut<'_, K, V> {}

impl<K: PrimitiveInt, V> Index<K> for Prim2ObjectHashMap<K, V> {
    type Output = V;

    #[inline]
    fn index(&self, key: K) -> &Self::Output {
        self.get(key).expect("no entry found for key")
    }
}

impl<K: PrimitiveInt, V> FromIterator<(K, V)> for Prim2ObjectHashMap<K, V> {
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

impl<K: PrimitiveInt, V> Extend<(K, V)> for Prim2ObjectHashMap<K, V> {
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

impl<'a, K: PrimitiveInt, V> IntoIterator for &'a Prim2ObjectHashMap<K, V> {
    type Item = (K, &'a V);
    type IntoIter = Prim2ObjectIter<'a, K, V>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a, K: PrimitiveInt, V> IntoIterator for &'a mut Prim2ObjectHashMap<K, V> {
    type Item = (K, &'a mut V);
    type IntoIter = Prim2ObjectIterMut<'a, K, V>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

pub struct Prim2ObjectIntoIter<K: PrimitiveInt, V> {
    occupied: BitSet,
    keys: Box<[K]>,
    values: Box<[MaybeUninit<V>]>,
    word_cursor: usize,
    remaining: usize,
}

impl<K: PrimitiveInt, V> Iterator for Prim2ObjectIntoIter<K, V> {
    type Item = (K, V);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let idx = self.occupied.take_next_one(&mut self.word_cursor)?;
        self.remaining -= 1;
        // SAFETY: bit was set and cleared just now.
        let k = unsafe { *self.keys.get_unchecked(idx) };
        let v = unsafe { self.values.get_unchecked(idx).assume_init_read() };
        Some((k, v))
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl<K: PrimitiveInt, V> ExactSizeIterator for Prim2ObjectIntoIter<K, V> {}
impl<K: PrimitiveInt, V> FusedIterator for Prim2ObjectIntoIter<K, V> {}

impl<K: PrimitiveInt, V> Drop for Prim2ObjectIntoIter<K, V> {
    fn drop(&mut self) {
        if !core::mem::needs_drop::<V>() {
            return;
        }
        struct DropGuard<'a, K: PrimitiveInt, V>(&'a mut Prim2ObjectIntoIter<K, V>);
        impl<K: PrimitiveInt, V> Drop for DropGuard<'_, K, V> {
            fn drop(&mut self) {
                while let Some(idx) = self.0.occupied.take_next_one(&mut self.0.word_cursor) {
                    unsafe { self.0.values.get_unchecked_mut(idx).assume_init_drop() };
                }
            }
        }
        let guard = DropGuard(self);
        while let Some(idx) = guard.0.occupied.take_next_one(&mut guard.0.word_cursor) {
            unsafe { guard.0.values.get_unchecked_mut(idx).assume_init_drop() };
        }
        core::mem::forget(guard);
    }
}

impl<K: PrimitiveInt, V> IntoIterator for Prim2ObjectHashMap<K, V> {
    type Item = (K, V);
    type IntoIter = Prim2ObjectIntoIter<K, V>;

    fn into_iter(mut self) -> Self::IntoIter {
        let occupied = core::mem::replace(&mut self.occupied, BitSet::new(0));
        let keys = core::mem::replace(&mut self.keys, Box::new([]));
        let values = core::mem::replace(&mut self.values, Box::new([]));
        let remaining = self.size;
        self.size = 0;
        Prim2ObjectIntoIter {
            occupied,
            keys,
            values,
            word_cursor: 0,
            remaining,
        }
    }
}

/// Entry view into a [`Prim2ObjectHashMap`] for single-probe inspect/insert/update.
pub enum Prim2ObjectEntry<'a, K: PrimitiveInt, V> {
    Occupied(Prim2ObjectOccupiedEntry<'a, K, V>),
    Vacant(Prim2ObjectVacantEntry<'a, K, V>),
}

/// Occupied entry handle for [`Prim2ObjectHashMap`].
pub struct Prim2ObjectOccupiedEntry<'a, K: PrimitiveInt, V> {
    map: &'a mut Prim2ObjectHashMap<K, V>,
    index: usize,
    key: K,
}

/// Vacant entry handle for [`Prim2ObjectHashMap`].
pub struct Prim2ObjectVacantEntry<'a, K: PrimitiveInt, V> {
    map: &'a mut Prim2ObjectHashMap<K, V>,
    index: usize,
    key: K,
}

impl<'a, K: PrimitiveInt, V> Prim2ObjectEntry<'a, K, V> {
    #[inline]
    pub fn key(&self) -> K {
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
    pub fn or_insert_with_key<F: FnOnce(K) -> V>(self, default: F) -> &'a mut V {
        match self {
            Self::Occupied(e) => e.into_mut(),
            Self::Vacant(e) => {
                let k = e.key();
                e.insert(default(k))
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

impl<'a, K: PrimitiveInt, V> Prim2ObjectOccupiedEntry<'a, K, V> {
    #[inline]
    pub fn key(&self) -> K {
        self.key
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
        self.map.remove_at(self.index)
    }

    #[inline]
    pub fn remove_entry(self) -> (K, V) {
        let key = self.key;
        (key, self.remove())
    }
}

impl<'a, K: PrimitiveInt, V> Prim2ObjectVacantEntry<'a, K, V> {
    #[inline]
    pub fn key(&self) -> K {
        self.key
    }

    #[inline]
    pub fn insert(self, value: V) -> &'a mut V {
        let idx = self.map.insert_vacant(self.index, self.key, value);
        unsafe { self.map.values.get_unchecked_mut(idx).assume_init_mut() }
    }
}
