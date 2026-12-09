use alloc::{boxed::Box, string::ToString, vec};
use core::alloc::Layout;
use core::borrow::Borrow;
use core::fmt;
use core::hash::Hash;
use core::iter::FusedIterator;
use core::mem::MaybeUninit;

use crate::bit_util::BitUtil;
use crate::collections::hashing::{Hashing, DEFAULT_LOAD_FACTOR};
use crate::collections::{
    alloc_uninit_slice, table_capacity_for, validate_load_factor, PrimitiveInt,
};
use crate::error::AgronaError;

/// Open-addressing counter map with owned `K` keys and primitive counter values
/// (`Object2IntCounterMap` / `Object2LongCounterMap`).
///
/// Properly drops `K` whenever a counter returns to `initial_value` (fixing Java's key-retention
/// bug) and checks capacity overflow on resize.
pub struct Object2PrimCounterMap<K: Eq + Hash, V: PrimitiveInt> {
    keys: Box<[MaybeUninit<K>]>,
    values: Box<[V]>,
    load_factor: f32,
    initial_value: V,
    resize_threshold: usize,
    size: usize,
}

impl<K: Eq + Hash, V: PrimitiveInt> Object2PrimCounterMap<K, V> {
    pub const MIN_CAPACITY: usize = 8;

    #[inline]
    pub fn new(initial_value: V) -> Self {
        Self::with_capacity(Self::MIN_CAPACITY, DEFAULT_LOAD_FACTOR, initial_value)
            .expect("valid default counter map config")
    }

    pub fn with_capacity(
        initial_capacity: usize,
        load_factor: f32,
        initial_value: V,
    ) -> Result<Self, AgronaError> {
        validate_load_factor(load_factor)?;
        let cap = BitUtil::find_next_positive_power_of_two_usize(
            initial_capacity.max(Self::MIN_CAPACITY),
        )
        .ok_or_else(|| AgronaError::InvalidArgument("initial_capacity overflow".to_string()))?;
        Self::validate_layouts(cap)?;

        Ok(Self {
            keys: alloc_uninit_slice(cap),
            values: vec![initial_value; cap].into_boxed_slice(),
            load_factor,
            initial_value,
            resize_threshold: ((cap as f32 * load_factor) as usize).max(1),
            size: 0,
        })
    }

    fn validate_layouts(cap: usize) -> Result<(), AgronaError> {
        Layout::array::<MaybeUninit<K>>(cap)
            .and_then(|_| Layout::array::<V>(cap))
            .map_err(|_| AgronaError::InvalidArgument("capacity layout overflow".to_string()))?;
        Ok(())
    }

    #[inline]
    pub fn initial_value(&self) -> V {
        self.initial_value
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
    fn find_slot_hash<Q>(&self, key: &Q) -> (usize, bool, u64)
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let mask = self.mask();
        let hash = Hashing::hash_object_u64(key);
        let (mut index, _) = Hashing::slot_and_tag_from_u64(hash, mask);
        loop {
            // SAFETY: `index` is masked to `values.len() - 1`.
            if unsafe { *self.values.get_unchecked(index) } == self.initial_value {
                return (index, false, hash);
            }
            if unsafe { self.keys.get_unchecked(index).assume_init_ref() }.borrow() == key {
                return (index, true, hash);
            }
            index = (index + 1) & mask;
        }
    }

    #[inline]
    fn find_slot<Q>(&self, key: &Q) -> (usize, bool)
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let (idx, found, _) = self.find_slot_hash(key);
        (idx, found)
    }

    #[inline]
    fn insert_vacant(&mut self, mut idx: usize, hash: u64, key: K, value: V) {
        if self.size + 1 > self.resize_threshold {
            self.increase_capacity();
            let mask = self.mask();
            let (mut dst, _) = Hashing::slot_and_tag_from_u64(hash, mask);
            while unsafe { *self.values.get_unchecked(dst) } != self.initial_value {
                dst = (dst + 1) & mask;
            }
            idx = dst;
        }
        unsafe {
            self.keys.get_unchecked_mut(idx).write(key);
            *self.values.get_unchecked_mut(idx) = value;
        }
        self.size += 1;
    }

    #[inline]
    pub fn get<Q>(&self, key: &Q) -> V
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let (idx, found) = self.find_slot(key);
        if found {
            unsafe { *self.values.get_unchecked(idx) }
        } else {
            self.initial_value
        }
    }

    #[inline]
    pub fn contains_key<Q>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.find_slot(key).1
    }

    pub fn contains_value(&self, value: V) -> bool {
        self.size != 0 && value != self.initial_value && self.values.contains(&value)
    }

    pub fn put(&mut self, key: K, value: V) -> V {
        assert!(
            value != self.initial_value,
            "cannot accept initial_value as a mapped value"
        );
        let (idx, found, hash) = self.find_slot_hash(&key);
        if found {
            let old = unsafe { *self.values.get_unchecked(idx) };
            unsafe { *self.values.get_unchecked_mut(idx) = value };
            old
        } else {
            self.insert_vacant(idx, hash, key, value);
            self.initial_value
        }
    }

    #[inline]
    pub fn increment_and_get(&mut self, key: K) -> V {
        self.add_and_get(key, V::ONE)
    }

    #[inline]
    pub fn get_and_increment(&mut self, key: K) -> V {
        self.get_and_add(key, V::ONE)
    }

    #[inline]
    pub fn decrement_and_get(&mut self, key: K) -> V {
        self.add_and_get(key, V::NEG_ONE)
    }

    #[inline]
    pub fn get_and_decrement(&mut self, key: K) -> V {
        self.get_and_add(key, V::NEG_ONE)
    }

    #[inline]
    pub fn add_and_get(&mut self, key: K, amount: V) -> V {
        self.get_and_add(key, amount).wrapping_add_prim(amount)
    }

    #[inline]
    pub fn get_and_add(&mut self, key: K, amount: V) -> V {
        if amount == V::ZERO {
            return self.get(&key);
        }
        let (idx, found, hash) = self.find_slot_hash(&key);
        if !found {
            let new_val = self.initial_value.wrapping_add_prim(amount);
            self.insert_vacant(idx, hash, key, new_val);
            self.initial_value
        } else {
            let old_val = unsafe { *self.values.get_unchecked(idx) };
            let new_val = old_val.wrapping_add_prim(amount);
            if new_val == self.initial_value {
                let k = unsafe { self.keys.get_unchecked(idx).assume_init_read() };
                unsafe { *self.values.get_unchecked_mut(idx) = self.initial_value };
                self.size -= 1;
                self.compact_chain(idx);
                drop(k);
            } else {
                unsafe { *self.values.get_unchecked_mut(idx) = new_val };
            }
            old_val
        }
    }

    pub fn remove<Q>(&mut self, key: &Q) -> V
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let (idx, found) = self.find_slot(key);
        if !found {
            return self.initial_value;
        }
        let old = unsafe { *self.values.get_unchecked(idx) };
        let k = unsafe { self.keys.get_unchecked(idx).assume_init_read() };
        unsafe { *self.values.get_unchecked_mut(idx) = self.initial_value };
        self.size -= 1;
        self.compact_chain(idx);
        drop(k);
        old
    }

    #[inline]
    fn compact_chain(&mut self, mut delete_index: usize) {
        let mask = self.mask();
        let mut index = delete_index;
        loop {
            index = (index + 1) & mask;
            let v = unsafe { *self.values.get_unchecked(index) };
            if v == self.initial_value {
                break;
            }
            let (hash, _) = Hashing::hash_object_slot_and_tag(
                unsafe { self.keys.get_unchecked(index).assume_init_ref() },
                mask,
            );
            if (delete_index.wrapping_sub(hash) & mask) < (index.wrapping_sub(hash) & mask) {
                unsafe {
                    let k = self.keys.get_unchecked(index).assume_init_read();
                    self.keys.get_unchecked_mut(delete_index).write(k);
                    *self.values.get_unchecked_mut(delete_index) = v;
                    *self.values.get_unchecked_mut(index) = self.initial_value;
                }
                delete_index = index;
            }
        }
    }

    pub fn clear(&mut self) {
        if self.size == 0 {
            return;
        }
        if !core::mem::needs_drop::<K>() {
            self.values.fill(self.initial_value);
            self.size = 0;
            return;
        }
        for i in 0..self.values.len() {
            if self.values[i] != self.initial_value {
                self.values[i] = self.initial_value;
                self.size -= 1;
                let k = unsafe { self.keys[i].assume_init_read() };
                drop(k);
                if self.size == 0 {
                    break;
                }
            }
        }
    }

    pub fn reserve(&mut self, additional: usize) {
        let needed = self.size.saturating_add(additional);
        if needed > self.resize_threshold {
            let new_cap = table_capacity_for(needed, self.load_factor, Self::MIN_CAPACITY)
                .expect("capacity overflow");
            if new_cap > self.values.len() {
                self.rehash(new_cap);
            }
        }
    }

    pub fn compact(&mut self) {
        let new_cap = table_capacity_for(self.size, self.load_factor, Self::MIN_CAPACITY)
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
        struct RehashGuard<'a, K: Eq + Hash, V: PrimitiveInt> {
            map: &'a mut Object2PrimCounterMap<K, V>,
            keys: Box<[MaybeUninit<K>]>,
            values: Box<[V]>,
            done: bool,
        }
        impl<K: Eq + Hash, V: PrimitiveInt> Drop for RehashGuard<'_, K, V> {
            fn drop(&mut self) {
                if self.done {
                    return;
                }
                let init = self.map.initial_value;
                if core::mem::needs_drop::<K>() {
                    for i in 0..self.values.len() {
                        if self.values[i] != init {
                            self.values[i] = init;
                            let k = unsafe { self.keys[i].assume_init_read() };
                            drop(k);
                        }
                    }
                    self.map.clear();
                } else {
                    self.map.values.fill(init);
                    self.map.size = 0;
                }
            }
        }

        let keys = alloc_uninit_slice(new_capacity);
        let values = vec![self.initial_value; new_capacity].into_boxed_slice();
        let mask = new_capacity - 1;
        let total_size = self.size;
        let init = self.initial_value;

        let mut guard = RehashGuard {
            map: self,
            keys,
            values,
            done: false,
        };

        for i in 0..guard.map.values.len() {
            let v = guard.map.values[i];
            if v != init {
                let k = unsafe { guard.map.keys[i].assume_init_read() };
                guard.map.values[i] = init;
                guard.map.size -= 1;
                let (mut dst, _) = Hashing::hash_object_slot_and_tag(&k, mask);
                while guard.values[dst] != init {
                    dst = (dst + 1) & mask;
                }
                guard.keys[dst].write(k);
                guard.values[dst] = v;
            }
        }

        guard.map.keys = core::mem::replace(&mut guard.keys, Box::new([]));
        guard.map.values = core::mem::replace(&mut guard.values, Box::new([]));
        guard.map.size = total_size;
        guard.map.resize_threshold =
            ((new_capacity as f32 * guard.map.load_factor) as usize).max(1);
        guard.done = true;
    }

    pub fn min_value(&self) -> Option<V> {
        if self.size == 0 {
            return None;
        }
        let mut min: Option<V> = None;
        for &v in self.values.iter() {
            if v != self.initial_value {
                min = Some(match min {
                    Some(cur) if cur <= v => cur,
                    _ => v,
                });
            }
        }
        min
    }

    pub fn max_value(&self) -> Option<V> {
        if self.size == 0 {
            return None;
        }
        let mut max: Option<V> = None;
        for &v in self.values.iter() {
            if v != self.initial_value {
                max = Some(match max {
                    Some(cur) if cur >= v => cur,
                    _ => v,
                });
            }
        }
        max
    }

    #[inline]
    pub fn iter(&self) -> Object2PrimCounterIter<'_, K, V> {
        Object2PrimCounterIter {
            keys: &self.keys,
            values: &self.values,
            initial_value: self.initial_value,
            index: 0,
            remaining: self.size,
        }
    }
}

impl<K: Eq + Hash, V: PrimitiveInt> Default for Object2PrimCounterMap<K, V> {
    fn default() -> Self {
        Self::new(V::ZERO)
    }
}

impl<K: Eq + Hash, V: PrimitiveInt> Drop for Object2PrimCounterMap<K, V> {
    fn drop(&mut self) {
        if core::mem::needs_drop::<K>() {
            self.clear();
        }
    }
}

impl<K: Eq + Hash + Clone, V: PrimitiveInt> Clone for Object2PrimCounterMap<K, V> {
    fn clone(&self) -> Self {
        let mut cloned = Self::with_capacity(self.capacity(), self.load_factor, self.initial_value)
            .expect("valid clone config");
        for i in 0..self.values.len() {
            let v = self.values[i];
            if v != self.initial_value {
                let k = unsafe { self.keys[i].assume_init_ref() }.clone();
                cloned.keys[i].write(k);
                cloned.values[i] = v;
                cloned.size += 1;
                if cloned.size == self.size {
                    break;
                }
            }
        }
        cloned
    }
}

pub struct Object2PrimCounterIter<'a, K: Eq + Hash, V: PrimitiveInt> {
    keys: &'a [MaybeUninit<K>],
    values: &'a [V],
    initial_value: V,
    index: usize,
    remaining: usize,
}

impl<'a, K: Eq + Hash, V: PrimitiveInt> Iterator for Object2PrimCounterIter<'a, K, V> {
    type Item = (&'a K, V);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        while self.index < self.values.len() {
            let idx = self.index;
            self.index += 1;
            let v = self.values[idx];
            if v != self.initial_value {
                self.remaining -= 1;
                return Some((unsafe { self.keys[idx].assume_init_ref() }, v));
            }
        }
        None
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl<K: Eq + Hash, V: PrimitiveInt> ExactSizeIterator for Object2PrimCounterIter<'_, K, V> {}
impl<K: Eq + Hash, V: PrimitiveInt> FusedIterator for Object2PrimCounterIter<'_, K, V> {}

impl<K: Eq + Hash, V: PrimitiveInt> PartialEq for Object2PrimCounterMap<K, V> {
    fn eq(&self, other: &Self) -> bool {
        self.size == other.size
            && self.initial_value == other.initial_value
            && self.iter().all(|(k, v)| other.get(k) == v)
    }
}

impl<K: Eq + Hash, V: PrimitiveInt> Eq for Object2PrimCounterMap<K, V> {}

impl<K: Eq + Hash + fmt::Debug, V: PrimitiveInt + fmt::Debug> fmt::Debug
    for Object2PrimCounterMap<K, V>
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}
