use alloc::alloc::{alloc_zeroed, Layout};
use alloc::{boxed::Box, string::ToString, vec};
use core::fmt;

use crate::bit_util::BitUtil;
use crate::collections::hashing::DEFAULT_LOAD_FACTOR;
use crate::collections::{validate_load_factor, PrimitiveInt};
use crate::error::AgronaError;

/// Open-addressing counter map from primitive keys to primitive counter values
/// (`Int2IntCounterMap` / `Long2LongCounterMap`).
///
/// Automatically deletes keys whose counter value returns to `initial_value`.
#[derive(Clone)]
pub struct Prim2PrimCounterMap<K: PrimitiveInt, V: PrimitiveInt> {
    entries: Box<[(K, V)]>,
    load_factor: f32,
    initial_value: V,
    resize_threshold: usize,
    size: usize,
}

impl<K: PrimitiveInt, V: PrimitiveInt> Prim2PrimCounterMap<K, V> {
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

        let entries = Self::alloc_entries(cap, initial_value);
        let resize_threshold = (cap as f32 * load_factor) as usize;

        Ok(Self {
            entries,
            load_factor,
            initial_value,
            resize_threshold,
            size: 0,
        })
    }

    fn alloc_entries(capacity: usize, initial_value: V) -> Box<[(K, V)]> {
        if initial_value == V::ZERO {
            let layout = Layout::array::<(K, V)>(capacity).expect("counter map layout overflow");
            let ptr = unsafe { alloc_zeroed(layout) as *mut (K, V) };
            assert!(!ptr.is_null(), "OOM allocating Prim2PrimCounterMap");
            unsafe { Box::from_raw(core::ptr::slice_from_raw_parts_mut(ptr, capacity)) }
        } else {
            vec![(K::ZERO, initial_value); capacity].into_boxed_slice()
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
        self.entries.len()
    }

    #[inline(always)]
    fn mask(&self) -> usize {
        self.entries.len() - 1
    }

    #[inline]
    pub fn get(&self, key: K) -> V {
        let mask = self.mask();
        let mut index = key.hash_masked(mask);
        loop {
            // SAFETY: `index` is masked to `entries.len() - 1`.
            let (k, v) = unsafe { *self.entries.get_unchecked(index) };
            if v == self.initial_value || k == key {
                return v;
            }
            index = (index + 1) & mask;
        }
    }

    #[inline]
    pub fn contains_key(&self, key: K) -> bool {
        self.get(key) != self.initial_value
    }

    pub fn contains_value(&self, value: V) -> bool {
        if value == self.initial_value {
            return false;
        }
        self.entries.iter().any(|&(_, v)| v == value)
    }

    pub fn try_put(&mut self, key: K, value: V) -> Result<V, AgronaError> {
        if value == self.initial_value {
            return Err(AgronaError::InvalidArgument(
                "cannot accept initial_value as a mapped value".to_string(),
            ));
        }
        Ok(self.put(key, value))
    }

    #[inline]
    pub fn put(&mut self, key: K, value: V) -> V {
        assert!(
            value != self.initial_value,
            "cannot accept initial_value as a mapped value"
        );
        let mut mask = self.mask();
        let mut index = key.hash_masked(mask);
        loop {
            // SAFETY: `index` is masked to `entries.len() - 1`.
            let (k, v) = unsafe { *self.entries.get_unchecked(index) };
            if v == self.initial_value {
                if self.size + 1 > self.resize_threshold {
                    self.increase_capacity();
                    mask = self.mask();
                    index = key.hash_masked(mask);
                    while unsafe { self.entries.get_unchecked(index).1 } != self.initial_value {
                        index = (index + 1) & mask;
                    }
                }
                unsafe { *self.entries.get_unchecked_mut(index) = (key, value) };
                self.size += 1;
                return self.initial_value;
            }
            if k == key {
                unsafe { self.entries.get_unchecked_mut(index).1 = value };
                return v;
            }
            index = (index + 1) & mask;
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
            return self.get(key);
        }

        let mut mask = self.mask();
        let mut index = key.hash_masked(mask);
        loop {
            // SAFETY: `index` is masked to `entries.len() - 1`.
            let (k, old_val) = unsafe { *self.entries.get_unchecked(index) };
            if old_val == self.initial_value {
                let new_val = old_val.wrapping_add_prim(amount);
                if self.size + 1 > self.resize_threshold {
                    self.increase_capacity();
                    mask = self.mask();
                    index = key.hash_masked(mask);
                    while unsafe { self.entries.get_unchecked(index).1 } != self.initial_value {
                        index = (index + 1) & mask;
                    }
                }
                unsafe { *self.entries.get_unchecked_mut(index) = (key, new_val) };
                self.size += 1;
                return self.initial_value;
            }
            if k == key {
                let new_val = old_val.wrapping_add_prim(amount);
                if new_val == self.initial_value {
                    unsafe { self.entries.get_unchecked_mut(index).1 = self.initial_value };
                    self.size -= 1;
                    self.compact_chain(index);
                } else {
                    unsafe { self.entries.get_unchecked_mut(index).1 = new_val };
                }
                return old_val;
            }
            index = (index + 1) & mask;
        }
    }

    pub fn compute_if_absent<F: FnOnce(K) -> V>(&mut self, key: K, mapping_fn: F) -> V {
        let mut mask = self.mask();
        let mut index = key.hash_masked(mask);
        loop {
            // SAFETY: `index` is masked to `entries.len() - 1`.
            let (k, v) = unsafe { *self.entries.get_unchecked(index) };
            if v == self.initial_value {
                let val = mapping_fn(key);
                if val != self.initial_value {
                    if self.size + 1 > self.resize_threshold {
                        self.increase_capacity();
                        mask = self.mask();
                        index = key.hash_masked(mask);
                        while unsafe { self.entries.get_unchecked(index).1 } != self.initial_value {
                            index = (index + 1) & mask;
                        }
                    }
                    unsafe { *self.entries.get_unchecked_mut(index) = (key, val) };
                    self.size += 1;
                }
                return val;
            }
            if k == key {
                return v;
            }
            index = (index + 1) & mask;
        }
    }

    pub fn remove(&mut self, key: K) -> V {
        let mask = self.mask();
        let mut index = key.hash_masked(mask);
        loop {
            // SAFETY: `index` is masked to `entries.len() - 1`.
            let (k, v) = unsafe { *self.entries.get_unchecked(index) };
            if v == self.initial_value {
                return self.initial_value;
            }
            if k == key {
                unsafe { self.entries.get_unchecked_mut(index).1 = self.initial_value };
                self.size -= 1;
                self.compact_chain(index);
                return v;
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
            // SAFETY: `index` is masked to `entries.len() - 1`.
            let (k, v) = unsafe { *self.entries.get_unchecked(index) };
            if v == self.initial_value {
                break;
            }
            let hash = k.hash_masked(mask);
            if (delete_index.wrapping_sub(hash) & mask) < (index.wrapping_sub(hash) & mask) {
                unsafe {
                    *self.entries.get_unchecked_mut(delete_index) = (k, v);
                    self.entries.get_unchecked_mut(index).1 = self.initial_value;
                }
                delete_index = index;
            }
        }
    }

    pub fn clear(&mut self) {
        if self.size > 0 {
            for slot in self.entries.iter_mut() {
                slot.1 = self.initial_value;
            }
            self.size = 0;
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
            if new_cap > self.entries.len() {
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
        if new_cap < self.entries.len() {
            self.rehash(new_cap);
        }
    }

    #[cold]
    #[inline(never)]
    fn increase_capacity(&mut self) {
        let new_cap = self.entries.len().checked_shl(1).expect("capacity overflow");
        self.rehash(new_cap);
    }

    fn rehash(&mut self, new_capacity: usize) {
        let mut new_entries = Self::alloc_entries(new_capacity, self.initial_value);
        let mask = new_capacity - 1;
        for &(k, v) in self.entries.iter() {
            if v != self.initial_value {
                let mut idx = k.hash_masked(mask);
                while new_entries[idx].1 != self.initial_value {
                    idx = (idx + 1) & mask;
                }
                new_entries[idx] = (k, v);
            }
        }
        self.entries = new_entries;
        self.resize_threshold = (new_capacity as f32 * self.load_factor) as usize;
    }

    pub fn min_value(&self) -> Option<V> {
        let mut min: Option<V> = None;
        for &(_, v) in self.entries.iter() {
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
        for &(_, v) in self.entries.iter() {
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
    pub fn for_each<F: FnMut(K, V)>(&self, mut consumer: F) {
        for &(k, v) in self.entries.iter() {
            if v != self.initial_value {
                consumer(k, v);
            }
        }
    }

    #[inline]
    pub fn iter(&self) -> impl Iterator<Item = (K, V)> + '_ {
        let init = self.initial_value;
        self.entries
            .iter()
            .copied()
            .filter(move |&(_, v)| v != init)
    }
}

impl<K: PrimitiveInt, V: PrimitiveInt> Default for Prim2PrimCounterMap<K, V> {
    fn default() -> Self {
        Self::new(V::ZERO)
    }
}

impl<K: PrimitiveInt, V: PrimitiveInt> PartialEq for Prim2PrimCounterMap<K, V> {
    fn eq(&self, other: &Self) -> bool {
        self.size == other.size
            && self.initial_value == other.initial_value
            && self.iter().all(|(k, v)| other.get(k) == v)
    }
}

impl<K: PrimitiveInt, V: PrimitiveInt> Eq for Prim2PrimCounterMap<K, V> {}

impl<K: PrimitiveInt + fmt::Debug, V: PrimitiveInt + fmt::Debug> fmt::Debug
    for Prim2PrimCounterMap<K, V>
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}
