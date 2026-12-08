use alloc::alloc::{alloc_zeroed, Layout};
use alloc::{boxed::Box, string::ToString, vec, vec::Vec};
use core::borrow::Borrow;
use core::fmt;
use core::hash::Hash;
use core::mem::MaybeUninit;

use crate::bit_util::BitUtil;
use crate::collections::hashing::{Hashing, DEFAULT_LOAD_FACTOR};
use crate::collections::{validate_load_factor, PrimitiveInt};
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

        Ok(Self {
            keys: Self::alloc_uninit_keys(cap),
            values: Self::alloc_values(cap, initial_value),
            load_factor,
            initial_value,
            resize_threshold: (cap as f32 * load_factor) as usize,
            size: 0,
        })
    }

    fn alloc_uninit_keys(cap: usize) -> Box<[MaybeUninit<K>]> {
        let mut v = Vec::with_capacity(cap);
        unsafe { v.set_len(cap) };
        v.into_boxed_slice()
    }

    fn alloc_values(cap: usize, initial_value: V) -> Box<[V]> {
        if initial_value == V::ZERO {
            let layout = Layout::array::<V>(cap).expect("counter map values layout overflow");
            let ptr = unsafe { alloc_zeroed(layout) as *mut V };
            assert!(!ptr.is_null(), "OOM allocating Object2PrimCounterMap");
            unsafe { Box::from_raw(core::ptr::slice_from_raw_parts_mut(ptr, cap)) }
        } else {
            vec![initial_value; cap].into_boxed_slice()
        }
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
    fn find_slot<Q>(&self, key: &Q) -> (usize, bool)
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let mask = self.mask();
        let mut index = Hashing::hash_object_masked(key, mask);
        loop {
            // SAFETY: `index` is masked to `values.len() - 1`.
            if unsafe { *self.values.get_unchecked(index) } == self.initial_value {
                return (index, false);
            }
            if unsafe { self.keys.get_unchecked(index).assume_init_ref() }.borrow() == key {
                return (index, true);
            }
            index = (index + 1) & mask;
        }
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
        value != self.initial_value && self.values.contains(&value)
    }

    pub fn put(&mut self, key: K, value: V) -> V {
        assert!(
            value != self.initial_value,
            "cannot accept initial_value as a mapped value"
        );
        let (mut idx, found) = self.find_slot(&key);
        if found {
            let old = unsafe { *self.values.get_unchecked(idx) };
            unsafe { *self.values.get_unchecked_mut(idx) = value };
            old
        } else {
            if self.size + 1 > self.resize_threshold {
                self.increase_capacity();
                idx = self.find_slot(&key).0;
            }
            unsafe {
                self.keys.get_unchecked_mut(idx).write(key);
                *self.values.get_unchecked_mut(idx) = value;
            }
            self.size += 1;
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
        let (mut idx, found) = self.find_slot(&key);
        if !found {
            let new_val = self.initial_value.wrapping_add_prim(amount);
            if self.size + 1 > self.resize_threshold {
                self.increase_capacity();
                idx = self.find_slot(&key).0;
            }
            unsafe {
                self.keys.get_unchecked_mut(idx).write(key);
                *self.values.get_unchecked_mut(idx) = new_val;
            }
            self.size += 1;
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
            let hash = Hashing::hash_object_masked(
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
        for i in 0..self.values.len() {
            if self.values[i] != self.initial_value {
                self.values[i] = self.initial_value;
                self.size -= 1;
                let k = unsafe { self.keys[i].assume_init_read() };
                drop(k);
            }
        }
    }

    pub fn reserve(&mut self, additional: usize) {
        let needed = self.size.saturating_add(additional);
        if needed > self.resize_threshold {
            let ideal = crate::collections::ceil_nonneg_usize((needed as f64) / (self.load_factor as f64));
            let mut new_cap = BitUtil::find_next_positive_power_of_two_usize(
                ideal.max(Self::MIN_CAPACITY),
            )
            .expect("capacity overflow");
            while ((new_cap as f32 * self.load_factor) as usize) < needed {
                new_cap = new_cap.checked_shl(1).expect("capacity overflow");
            }
            if new_cap > self.values.len() {
                self.rehash(new_cap);
            }
        }
    }

    pub fn compact(&mut self) {
        let ideal = crate::collections::ceil_nonneg_usize((self.size as f64) / (self.load_factor as f64));
        let mut new_cap = BitUtil::find_next_positive_power_of_two_usize(ideal.max(Self::MIN_CAPACITY))
            .expect("capacity overflow");
        while ((new_cap as f32 * self.load_factor) as usize) < self.size {
            new_cap = new_cap.checked_shl(1).expect("capacity overflow");
        }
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
        struct RehashGuard<K, V: PrimitiveInt> {
            keys: Box<[MaybeUninit<K>]>,
            values: Box<[V]>,
            initial_value: V,
        }
        impl<K, V: PrimitiveInt> Drop for RehashGuard<K, V> {
            fn drop(&mut self) {
                for i in 0..self.values.len() {
                    if self.values[i] != self.initial_value {
                        self.values[i] = self.initial_value;
                        let k = unsafe { self.keys[i].assume_init_read() };
                        drop(k);
                    }
                }
            }
        }

        let mut guard = RehashGuard {
            keys: Self::alloc_uninit_keys(new_capacity),
            values: Self::alloc_values(new_capacity, self.initial_value),
            initial_value: self.initial_value,
        };
        let mask = new_capacity - 1;
        let total_size = self.size;

        for i in 0..self.values.len() {
            let v = self.values[i];
            if v != self.initial_value {
                let k = unsafe { self.keys[i].assume_init_read() };
                self.values[i] = self.initial_value;
                self.size -= 1;
                let mut dst = Hashing::hash_object_masked(&k, mask);
                while guard.values[dst] != self.initial_value {
                    dst = (dst + 1) & mask;
                }
                guard.keys[dst].write(k);
                guard.values[dst] = v;
            }
        }

        self.keys = core::mem::replace(&mut guard.keys, Box::new([]));
        self.values = core::mem::replace(&mut guard.values, Box::new([]));
        self.size = total_size;
        self.resize_threshold = (new_capacity as f32 * self.load_factor) as usize;
    }

    pub fn min_value(&self) -> Option<V> {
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
    pub fn iter(&self) -> impl Iterator<Item = (&K, V)> + '_ {
        let init = self.initial_value;
        (0..self.values.len()).filter_map(move |i| {
            let v = self.values[i];
            if v != init {
                Some((unsafe { self.keys[i].assume_init_ref() }, v))
            } else {
                None
            }
        })
    }
}

impl<K: Eq + Hash, V: PrimitiveInt> Default for Object2PrimCounterMap<K, V> {
    fn default() -> Self {
        Self::new(V::ZERO)
    }
}

impl<K: Eq + Hash, V: PrimitiveInt> Drop for Object2PrimCounterMap<K, V> {
    fn drop(&mut self) {
        self.clear();
    }
}

impl<K: Eq + Hash + Clone, V: PrimitiveInt> Clone for Object2PrimCounterMap<K, V> {
    fn clone(&self) -> Self {
        let mut cloned =
            Self::with_capacity(self.capacity(), self.load_factor, self.initial_value)
                .expect("valid clone config");
        for i in 0..self.values.len() {
            let v = self.values[i];
            if v != self.initial_value {
                let k = unsafe { self.keys[i].assume_init_ref() }.clone();
                cloned.keys[i].write(k);
                cloned.values[i] = v;
                cloned.size += 1;
            }
        }
        cloned
    }
}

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
