use core::borrow::Borrow;
use core::fmt;
use core::hash::Hash;
use core::mem::MaybeUninit;
use std::alloc::{alloc_zeroed, Layout};

use crate::bit_util::BitUtil;
use crate::collections::hashing::{Hashing, DEFAULT_LOAD_FACTOR};
use crate::collections::{validate_load_factor, PrimitiveInt};
use crate::error::AgronaError;

/// Open-addressing hash map from owned `K` keys to primitive integer values (`Object2IntHashMap` /
/// `Object2LongHashMap`), supporting `Borrow<Q>` zero-allocation lookups.
pub struct Object2PrimHashMap<K: Eq + Hash, V: PrimitiveInt> {
    keys: Box<[MaybeUninit<K>]>,
    values: Box<[V]>,
    load_factor: f32,
    missing_value: V,
    resize_threshold: usize,
    size: usize,
}

impl<K: Eq + Hash, V: PrimitiveInt> Object2PrimHashMap<K, V> {
    pub const MIN_CAPACITY: usize = 8;

    #[inline]
    pub fn new(missing_value: V) -> Self {
        Self::with_capacity(Self::MIN_CAPACITY, DEFAULT_LOAD_FACTOR, missing_value)
            .expect("valid default map config")
    }

    pub fn with_capacity(
        initial_capacity: usize,
        load_factor: f32,
        missing_value: V,
    ) -> Result<Self, AgronaError> {
        validate_load_factor(load_factor)?;
        let cap = BitUtil::find_next_positive_power_of_two_usize(
            initial_capacity.max(Self::MIN_CAPACITY),
        )
        .ok_or_else(|| AgronaError::InvalidArgument("initial_capacity overflow".to_string()))?;

        Ok(Self {
            keys: Self::alloc_uninit_keys(cap),
            values: Self::alloc_values(cap, missing_value),
            load_factor,
            missing_value,
            resize_threshold: (cap as f32 * load_factor) as usize,
            size: 0,
        })
    }

    fn alloc_uninit_keys(cap: usize) -> Box<[MaybeUninit<K>]> {
        let mut v = Vec::with_capacity(cap);
        unsafe { v.set_len(cap) };
        v.into_boxed_slice()
    }

    fn alloc_values(cap: usize, missing_value: V) -> Box<[V]> {
        if missing_value == V::ZERO {
            let layout = Layout::array::<V>(cap).expect("map values layout overflow");
            let ptr = unsafe { alloc_zeroed(layout) as *mut V };
            assert!(!ptr.is_null(), "OOM allocating Object2PrimHashMap values");
            unsafe { Box::from_raw(core::ptr::slice_from_raw_parts_mut(ptr, cap)) }
        } else {
            vec![missing_value; cap].into_boxed_slice()
        }
    }

    #[inline]
    pub fn missing_value(&self) -> V {
        self.missing_value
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
    fn find_slot<Q>(&self, key: &Q) -> (usize, bool)
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let mask = self.mask();
        let mut index = Hashing::hash_object_masked(key, mask);
        loop {
            // SAFETY: `index` is masked to `values.len() - 1` which equals `keys.len() - 1`.
            if unsafe { *self.values.get_unchecked(index) } == self.missing_value {
                return (index, false);
            }
            if unsafe { self.keys.get_unchecked(index).assume_init_ref() }.borrow() == key {
                return (index, true);
            }
            index = (index + 1) & mask;
        }
    }

    #[inline]
    pub fn get_value<Q>(&self, key: &Q) -> V
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let (idx, found) = self.find_slot(key);
        if found {
            // SAFETY: `idx < values.len()`.
            unsafe { *self.values.get_unchecked(idx) }
        } else {
            self.missing_value
        }
    }

    #[inline]
    pub fn get<Q>(&self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let (idx, found) = self.find_slot(key);
        if found {
            // SAFETY: `idx < values.len()`.
            Some(unsafe { *self.values.get_unchecked(idx) })
        } else {
            None
        }
    }

    #[inline]
    pub fn get_or_default<Q>(&self, key: &Q, default_value: V) -> V
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.get(key).unwrap_or(default_value)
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
        if value == self.missing_value {
            return false;
        }
        self.values.contains(&value)
    }

    pub fn try_put(&mut self, key: K, value: V) -> Result<Option<V>, AgronaError> {
        if value == self.missing_value {
            return Err(AgronaError::InvalidArgument(
                "cannot accept missing_value as a mapped value".to_string(),
            ));
        }
        Ok(self.put(key, value))
    }

    #[inline]
    pub fn put(&mut self, key: K, value: V) -> Option<V> {
        assert!(
            value != self.missing_value,
            "cannot accept missing_value as a mapped value"
        );
        let (idx, found) = self.find_slot(&key);
        if found {
            unsafe {
                let old = *self.values.get_unchecked(idx);
                *self.values.get_unchecked_mut(idx) = value;
                Some(old)
            }
        } else {
            unsafe {
                self.keys.get_unchecked_mut(idx).write(key);
                *self.values.get_unchecked_mut(idx) = value;
            }
            self.size += 1;
            if self.size > self.resize_threshold {
                self.increase_capacity();
            }
            None
        }
    }

    pub fn put_if_absent(&mut self, key: K, value: V) -> Option<V> {
        assert!(value != self.missing_value);
        let (idx, found) = self.find_slot(&key);
        if found {
            Some(unsafe { *self.values.get_unchecked(idx) })
        } else {
            unsafe {
                self.keys.get_unchecked_mut(idx).write(key);
                *self.values.get_unchecked_mut(idx) = value;
            }
            self.size += 1;
            if self.size > self.resize_threshold {
                self.increase_capacity();
            }
            None
        }
    }

    pub fn compute_if_absent<F: FnOnce(&K) -> V>(&mut self, key: K, mapping_fn: F) -> Option<V> {
        let (idx, found) = self.find_slot(&key);
        if found {
            return Some(unsafe { *self.values.get_unchecked(idx) });
        }
        let val = mapping_fn(&key);
        if val != self.missing_value {
            unsafe {
                self.keys.get_unchecked_mut(idx).write(key);
                *self.values.get_unchecked_mut(idx) = val;
            }
            self.size += 1;
            if self.size > self.resize_threshold {
                self.increase_capacity();
            }
            Some(val)
        } else {
            None
        }
    }

    #[inline]
    pub fn remove<Q>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let (idx, found) = self.find_slot(key);
        if !found {
            return None;
        }
        let old = unsafe { *self.values.get_unchecked(idx) };
        unsafe {
            self.keys.get_unchecked_mut(idx).assume_init_drop();
            *self.values.get_unchecked_mut(idx) = self.missing_value;
        }
        self.size -= 1;
        self.compact_chain(idx);
        Some(old)
    }

    pub fn retain<F: FnMut(&K, V) -> bool>(&mut self, mut predicate: F) {
        if self.size == 0 {
            return;
        }
        let len = self.values.len();
        let mask = len - 1;
        let stop = self
            .values
            .iter()
            .position(|&v| v == self.missing_value)
            .expect("open-addressing table always has an empty slot");
        for step in (1..len).rev() {
            let idx = (stop + step) & mask;
            let v = unsafe { *self.values.get_unchecked(idx) };
            if v != self.missing_value {
                let keep = predicate(unsafe { self.keys.get_unchecked(idx).assume_init_ref() }, v);
                if !keep {
                    unsafe {
                        self.keys.get_unchecked_mut(idx).assume_init_drop();
                        *self.values.get_unchecked_mut(idx) = self.missing_value;
                    }
                    self.size -= 1;
                    self.compact_chain(idx);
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
            let v = unsafe { *self.values.get_unchecked(index) };
            if v == self.missing_value {
                break;
            }
            let hash = Hashing::hash_object_masked(
                unsafe { self.keys.get_unchecked(index).assume_init_ref() },
                mask,
            );
            if (index < hash && (hash <= delete_index || delete_index <= index))
                || (hash <= delete_index && delete_index <= index)
            {
                unsafe {
                    let k = self.keys.get_unchecked(index).assume_init_read();
                    self.keys.get_unchecked_mut(delete_index).write(k);
                    *self.values.get_unchecked_mut(delete_index) = v;
                    *self.values.get_unchecked_mut(index) = self.missing_value;
                }
                delete_index = index;
            }
        }
    }

    pub fn clear(&mut self) {
        if self.size == 0 {
            return;
        }
        for i in 0..self.values.len() {
            if self.values[i] != self.missing_value {
                unsafe { self.keys[i].assume_init_drop() };
                self.values[i] = self.missing_value;
            }
        }
        self.size = 0;
    }

    pub fn compact(&mut self) {
        let ideal = ((self.size as f64) * (1.0_f64 / self.load_factor as f64)).round() as usize;
        let new_cap = BitUtil::find_next_positive_power_of_two_usize(ideal.max(Self::MIN_CAPACITY))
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
        let mut new_keys = Self::alloc_uninit_keys(new_capacity);
        let mut new_values = Self::alloc_values(new_capacity, self.missing_value);
        let mask = new_capacity - 1;

        for i in 0..self.values.len() {
            let v = self.values[i];
            if v != self.missing_value {
                let k = unsafe { self.keys[i].assume_init_read() };
                self.values[i] = self.missing_value;
                let mut dst = Hashing::hash_object_masked(&k, mask);
                while new_values[dst] != self.missing_value {
                    dst = (dst + 1) & mask;
                }
                new_keys[dst].write(k);
                new_values[dst] = v;
            }
        }

        self.keys = new_keys;
        self.values = new_values;
        self.resize_threshold = (new_capacity as f32 * self.load_factor) as usize;
    }

    #[inline]
    pub fn iter(&self) -> Object2PrimIter<'_, K, V> {
        Object2PrimIter {
            keys: &self.keys,
            values: &self.values,
            missing_value: self.missing_value,
            index: 0,
            remaining: self.size,
        }
    }

    #[inline]
    pub fn keys(&self) -> impl Iterator<Item = &K> + '_ {
        self.iter().map(|(k, _)| k)
    }

    #[inline]
    pub fn values(&self) -> impl Iterator<Item = V> + '_ {
        self.iter().map(|(_, v)| v)
    }
}

impl<K: Eq + Hash, V: PrimitiveInt> Default for Object2PrimHashMap<K, V> {
    fn default() -> Self {
        Self::new(V::DEFAULT_NULL_VALUE)
    }
}

impl<K: Eq + Hash, V: PrimitiveInt> Drop for Object2PrimHashMap<K, V> {
    fn drop(&mut self) {
        self.clear();
    }
}

impl<K: Eq + Hash + Clone, V: PrimitiveInt> Clone for Object2PrimHashMap<K, V> {
    fn clone(&self) -> Self {
        let mut cloned =
            Self::with_capacity(self.capacity(), self.load_factor, self.missing_value)
                .expect("valid clone config");
        for i in 0..self.values.len() {
            let v = self.values[i];
            if v != self.missing_value {
                let k = unsafe { self.keys[i].assume_init_ref() }.clone();
                cloned.keys[i].write(k);
                cloned.values[i] = v;
                cloned.size += 1;
            }
        }
        cloned
    }
}

impl<K: Eq + Hash, V: PrimitiveInt> PartialEq for Object2PrimHashMap<K, V> {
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

impl<K: Eq + Hash, V: PrimitiveInt> Eq for Object2PrimHashMap<K, V> {}

impl<K: Eq + Hash + fmt::Debug, V: PrimitiveInt + fmt::Debug> fmt::Debug
    for Object2PrimHashMap<K, V>
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

pub struct Object2PrimIter<'a, K: Eq + Hash, V: PrimitiveInt> {
    keys: &'a [MaybeUninit<K>],
    values: &'a [V],
    missing_value: V,
    index: usize,
    remaining: usize,
}

impl<'a, K: Eq + Hash, V: PrimitiveInt> Iterator for Object2PrimIter<'a, K, V> {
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
            if v != self.missing_value {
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

impl<K: Eq + Hash, V: PrimitiveInt> ExactSizeIterator for Object2PrimIter<'_, K, V> {}
