use alloc::alloc::Layout;
use alloc::{boxed::Box, string::ToString, vec};
use core::fmt;
use core::iter::FusedIterator;

use crate::bit_util::BitUtil;
use crate::collections::hashing::DEFAULT_LOAD_FACTOR;
use crate::collections::{table_capacity_for, validate_load_factor, PrimitiveInt};
use crate::error::AgronaError;

/// Open-addressing, linear-probing primitive-to-primitive hash map with inline `(K, V)` pairs
/// and backward-shift deletion (no tombstones).
///
/// # Example
/// ```
/// use agrona::collections::Int2IntHashMap;
///
/// let mut map = Int2IntHashMap::new(-1);
/// assert_eq!(map.put(42, 9001), None);
/// assert_eq!(map.get(42), Some(9001));
/// assert_eq!(map.remove(42), Some(9001));
/// ```
#[derive(Clone)]
pub struct Prim2PrimHashMap<K: PrimitiveInt, V: PrimitiveInt> {
    entries: Box<[(K, V)]>,
    load_factor: f32,
    missing_value: V,
    resize_threshold: usize,
    size: usize,
}

impl<K: PrimitiveInt, V: PrimitiveInt> Prim2PrimHashMap<K, V> {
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
        .filter(|&c| Layout::array::<(K, V)>(c).is_ok())
        .ok_or_else(|| AgronaError::InvalidArgument("initial_capacity overflow".to_string()))?;

        let entries = vec![(K::ZERO, missing_value); cap].into_boxed_slice();
        let resize_threshold = ((cap as f32 * load_factor) as usize).max(1);

        Ok(Self {
            entries,
            load_factor,
            missing_value,
            resize_threshold,
            size: 0,
        })
    }

    #[inline]
    pub fn missing_value(&self) -> V {
        self.missing_value
    }

    #[inline]
    pub fn load_factor(&self) -> f32 {
        self.load_factor
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub fn resize_threshold(&self) -> usize {
        self.resize_threshold
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.size
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.size == 0
    }

    #[inline(always)]
    fn mask(&self) -> usize {
        self.entries.len() - 1
    }

    #[inline]
    pub fn get_or_missing(&self, key: K) -> V {
        let mask = self.mask();
        let mut index = key.hash_masked(mask);
        loop {
            // SAFETY: `index` is masked to `entries.len() - 1`.
            let (k, v) = unsafe { *self.entries.get_unchecked(index) };
            if v == self.missing_value || k == key {
                return v;
            }
            index = (index + 1) & mask;
        }
    }

    #[inline]
    pub fn get(&self, key: K) -> Option<V> {
        let v = self.get_or_missing(key);
        if v == self.missing_value {
            None
        } else {
            Some(v)
        }
    }

    #[inline]
    pub fn get_or_default(&self, key: K, default_value: V) -> V {
        let v = self.get_or_missing(key);
        if v == self.missing_value {
            default_value
        } else {
            v
        }
    }

    #[inline]
    pub fn contains_key(&self, key: K) -> bool {
        self.get_or_missing(key) != self.missing_value
    }

    pub fn contains_value(&self, value: V) -> bool {
        if self.size == 0 || value == self.missing_value {
            return false;
        }
        self.entries.iter().any(|&(_, v)| v == value)
    }

    #[inline]
    fn insert_vacant(&mut self, mut index: usize, key: K, value: V) {
        if self.size + 1 > self.resize_threshold {
            self.increase_capacity();
            let mask = self.mask();
            index = key.hash_masked(mask);
            while unsafe { self.entries.get_unchecked(index).1 } != self.missing_value {
                index = (index + 1) & mask;
            }
        }
        unsafe { *self.entries.get_unchecked_mut(index) = (key, value) };
        self.size += 1;
    }

    #[inline]
    fn remove_at(&mut self, index: usize) {
        unsafe { self.entries.get_unchecked_mut(index).1 = self.missing_value };
        self.size -= 1;
        self.compact_chain(index);
    }

    /// Inserts `(key, value)` returning previous value (`None` if absent).
    /// Returns `Err` if `value == missing_value`.
    pub fn try_put(&mut self, key: K, value: V) -> Result<Option<V>, AgronaError> {
        if value == self.missing_value {
            return Err(AgronaError::InvalidArgument(
                "cannot accept missing_value as a mapped value".to_string(),
            ));
        }
        Ok(self.put_inner(key, value))
    }

    /// Inserts `(key, value)` returning previous value (or `None`). Panics if `value == missing_value`.
    #[inline]
    pub fn put(&mut self, key: K, value: V) -> Option<V> {
        assert!(
            value != self.missing_value,
            "cannot accept missing_value as a mapped value"
        );
        self.put_inner(key, value)
    }

    #[inline]
    fn put_inner(&mut self, key: K, value: V) -> Option<V> {
        let mask = self.mask();
        let mut index = key.hash_masked(mask);

        loop {
            // SAFETY: `index` is masked to `entries.len() - 1`.
            let (k, v) = unsafe { *self.entries.get_unchecked(index) };
            if v == self.missing_value {
                self.insert_vacant(index, key, value);
                return None;
            }
            if k == key {
                unsafe { self.entries.get_unchecked_mut(index).1 = value };
                return Some(v);
            }
            index = (index + 1) & mask;
        }
    }

    pub fn put_if_absent(&mut self, key: K, value: V) -> Option<V> {
        assert!(
            value != self.missing_value,
            "cannot accept missing_value as a mapped value"
        );
        let mask = self.mask();
        let mut index = key.hash_masked(mask);
        loop {
            // SAFETY: `index` is masked to `entries.len() - 1`.
            let (k, v) = unsafe { *self.entries.get_unchecked(index) };
            if v == self.missing_value {
                self.insert_vacant(index, key, value);
                return None;
            }
            if k == key {
                return Some(v);
            }
            index = (index + 1) & mask;
        }
    }

    pub fn replace(&mut self, key: K, value: V) -> Option<V> {
        assert!(
            value != self.missing_value,
            "cannot accept missing_value as a mapped value"
        );
        let mask = self.mask();
        let mut index = key.hash_masked(mask);
        loop {
            // SAFETY: `index` is masked to `entries.len() - 1`.
            let (k, v) = unsafe { *self.entries.get_unchecked(index) };
            if v == self.missing_value {
                return None;
            }
            if k == key {
                unsafe { self.entries.get_unchecked_mut(index).1 = value };
                return Some(v);
            }
            index = (index + 1) & mask;
        }
    }

    pub fn replace_if(&mut self, key: K, old_value: V, new_value: V) -> bool {
        assert!(
            new_value != self.missing_value,
            "cannot accept missing_value as a mapped value"
        );
        if old_value == self.missing_value {
            return false;
        }
        let mask = self.mask();
        let mut index = key.hash_masked(mask);
        loop {
            // SAFETY: `index` is masked to `entries.len() - 1`.
            let (k, v) = unsafe { *self.entries.get_unchecked(index) };
            if v == self.missing_value {
                return false;
            }
            if k == key {
                if v == old_value {
                    unsafe { self.entries.get_unchecked_mut(index).1 = new_value };
                    return true;
                }
                return false;
            }
            index = (index + 1) & mask;
        }
    }

    pub fn compute_if_absent<F: FnOnce(K) -> V>(&mut self, key: K, mapping_fn: F) -> Option<V> {
        let mask = self.mask();
        let mut index = key.hash_masked(mask);
        loop {
            // SAFETY: `index` is masked to `entries.len() - 1`.
            let (k, v) = unsafe { *self.entries.get_unchecked(index) };
            if v == self.missing_value {
                let new_val = mapping_fn(key);
                if new_val != self.missing_value {
                    self.insert_vacant(index, key, new_val);
                    return Some(new_val);
                }
                return None;
            }
            if k == key {
                return Some(v);
            }
            index = (index + 1) & mask;
        }
    }

    pub fn compute_if_present<F: FnOnce(K, V) -> V>(
        &mut self,
        key: K,
        remapping_fn: F,
    ) -> Option<V> {
        let mask = self.mask();
        let mut index = key.hash_masked(mask);
        loop {
            // SAFETY: `index` is masked to `entries.len() - 1`.
            let (k, v) = unsafe { *self.entries.get_unchecked(index) };
            if v == self.missing_value {
                return None;
            }
            if k == key {
                let new_val = remapping_fn(key, v);
                if new_val != self.missing_value {
                    unsafe { self.entries.get_unchecked_mut(index).1 = new_val };
                    return Some(new_val);
                }
                self.remove_at(index);
                return None;
            }
            index = (index + 1) & mask;
        }
    }

    pub fn compute<F: FnOnce(K, Option<V>) -> Option<V>>(
        &mut self,
        key: K,
        remapping_fn: F,
    ) -> Option<V> {
        let mask = self.mask();
        let mut index = key.hash_masked(mask);
        loop {
            // SAFETY: `index` is masked to `entries.len() - 1`.
            let (k, v) = unsafe { *self.entries.get_unchecked(index) };
            if v == self.missing_value {
                return match remapping_fn(key, None) {
                    Some(new_val) => {
                        assert!(
                            new_val != self.missing_value,
                            "cannot accept missing_value as a mapped value"
                        );
                        self.insert_vacant(index, key, new_val);
                        Some(new_val)
                    }
                    None => None,
                };
            }
            if k == key {
                return match remapping_fn(key, Some(v)) {
                    Some(new_val) => {
                        assert!(
                            new_val != self.missing_value,
                            "cannot accept missing_value as a mapped value"
                        );
                        unsafe { self.entries.get_unchecked_mut(index).1 = new_val };
                        Some(new_val)
                    }
                    None => {
                        self.remove_at(index);
                        None
                    }
                };
            }
            index = (index + 1) & mask;
        }
    }

    pub fn merge<F: FnOnce(V, V) -> Option<V>>(
        &mut self,
        key: K,
        value: V,
        remapping_fn: F,
    ) -> Option<V> {
        assert!(
            value != self.missing_value,
            "cannot accept missing_value as a mapped value"
        );
        let mask = self.mask();
        let mut index = key.hash_masked(mask);
        loop {
            // SAFETY: `index` is masked to `entries.len() - 1`.
            let (k, v) = unsafe { *self.entries.get_unchecked(index) };
            if v == self.missing_value {
                self.insert_vacant(index, key, value);
                return Some(value);
            }
            if k == key {
                return match remapping_fn(v, value) {
                    Some(new_val) => {
                        assert!(
                            new_val != self.missing_value,
                            "cannot accept missing_value as a mapped value"
                        );
                        unsafe { self.entries.get_unchecked_mut(index).1 = new_val };
                        Some(new_val)
                    }
                    None => {
                        self.remove_at(index);
                        None
                    }
                };
            }
            index = (index + 1) & mask;
        }
    }

    #[inline]
    pub fn remove(&mut self, key: K) -> Option<V> {
        let mask = self.mask();
        let mut index = key.hash_masked(mask);
        loop {
            // SAFETY: `index` is masked to `entries.len() - 1`.
            let (k, v) = unsafe { *self.entries.get_unchecked(index) };
            if v == self.missing_value {
                return None;
            }
            if k == key {
                self.remove_at(index);
                return Some(v);
            }
            index = (index + 1) & mask;
        }
    }

    pub fn remove_entry(&mut self, key: K, value: V) -> bool {
        if value == self.missing_value {
            return false;
        }
        let mask = self.mask();
        let mut index = key.hash_masked(mask);
        loop {
            // SAFETY: `index` is masked to `entries.len() - 1`.
            let (k, v) = unsafe { *self.entries.get_unchecked(index) };
            if v == self.missing_value {
                return false;
            }
            if k == key {
                if v == value {
                    self.remove_at(index);
                    return true;
                }
                return false;
            }
            index = (index + 1) & mask;
        }
    }

    pub fn retain<F: FnMut(K, V) -> bool>(&mut self, mut predicate: F) {
        if self.size == 0 {
            return;
        }
        let len = self.entries.len();
        let mask = len - 1;
        let stop = self
            .entries
            .iter()
            .position(|&(_, v)| v == self.missing_value)
            .expect("open-addressing table always has an empty slot");
        let mut remaining = self.size;
        for step in (1..len).rev() {
            if remaining == 0 {
                break;
            }
            let idx = (stop + step) & mask;
            // SAFETY: `idx` is masked to `entries.len() - 1`.
            let (k, v) = unsafe { *self.entries.get_unchecked(idx) };
            if v != self.missing_value {
                remaining -= 1;
                if !predicate(k, v) {
                    self.remove_at(idx);
                }
            }
        }
    }

    pub fn replace_all<F: FnMut(K, V) -> V>(&mut self, mut function: F) {
        let mut remaining = self.size;
        if remaining == 0 {
            return;
        }
        for slot in self.entries.iter_mut() {
            if slot.1 != self.missing_value {
                let new_val = function(slot.0, slot.1);
                assert!(
                    new_val != self.missing_value,
                    "cannot accept missing_value as a mapped value"
                );
                slot.1 = new_val;
                remaining -= 1;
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
            // SAFETY: `index` is masked to `entries.len() - 1`.
            let (k, v) = unsafe { *self.entries.get_unchecked(index) };
            if v == self.missing_value {
                break;
            }
            let hash = k.hash_masked(mask);
            if (delete_index.wrapping_sub(hash) & mask) < (index.wrapping_sub(hash) & mask) {
                unsafe {
                    *self.entries.get_unchecked_mut(delete_index) = (k, v);
                    self.entries.get_unchecked_mut(index).1 = self.missing_value;
                }
                delete_index = index;
            }
        }
    }

    pub fn clear(&mut self) {
        if self.size > 0 {
            self.entries.fill((K::ZERO, self.missing_value));
            self.size = 0;
        }
    }

    pub fn reserve(&mut self, additional: usize) {
        let needed = self.size.saturating_add(additional);
        if needed > self.resize_threshold {
            let new_cap = table_capacity_for(needed, self.load_factor, Self::MIN_CAPACITY)
                .expect("capacity overflow");
            if new_cap > self.entries.len() {
                self.rehash(new_cap);
            }
        }
    }

    pub fn compact(&mut self) {
        let new_cap = table_capacity_for(self.size, self.load_factor, Self::MIN_CAPACITY)
            .expect("capacity overflow");
        if new_cap < self.entries.len() {
            self.rehash(new_cap);
        }
    }

    #[cold]
    #[inline(never)]
    fn increase_capacity(&mut self) {
        let new_cap = self
            .entries
            .len()
            .checked_shl(1)
            .expect("capacity overflow");
        self.rehash(new_cap);
    }

    fn rehash(&mut self, new_capacity: usize) {
        assert!(
            Layout::array::<(K, V)>(new_capacity).is_ok(),
            "capacity layout overflow"
        );
        let mut new_entries = vec![(K::ZERO, self.missing_value); new_capacity].into_boxed_slice();
        if self.size > 0 {
            let mask = new_capacity - 1;
            let mut remaining = self.size;
            for &(k, v) in self.entries.iter() {
                if v != self.missing_value {
                    let mut idx = k.hash_masked(mask);
                    while unsafe { new_entries.get_unchecked(idx).1 } != self.missing_value {
                        idx = (idx + 1) & mask;
                    }
                    unsafe { *new_entries.get_unchecked_mut(idx) = (k, v) };
                    remaining -= 1;
                    if remaining == 0 {
                        break;
                    }
                }
            }
        }
        self.entries = new_entries;
        self.resize_threshold = ((new_capacity as f32 * self.load_factor) as usize).max(1);
    }

    pub fn min_value(&self) -> Option<V> {
        if self.size == 0 {
            return None;
        }
        self.entries
            .iter()
            .filter_map(|&(_, v)| (v != self.missing_value).then_some(v))
            .min()
    }

    pub fn max_value(&self) -> Option<V> {
        if self.size == 0 {
            return None;
        }
        self.entries
            .iter()
            .filter_map(|&(_, v)| (v != self.missing_value).then_some(v))
            .max()
    }

    #[inline]
    pub fn for_each<F: FnMut(K, V)>(&self, mut consumer: F) {
        for &(k, v) in self.entries.iter() {
            if v != self.missing_value {
                consumer(k, v);
            }
        }
    }

    #[inline]
    pub fn iter(&self) -> Prim2PrimIter<'_, K, V> {
        Prim2PrimIter {
            entries: &self.entries,
            missing_value: self.missing_value,
            index: 0,
            remaining: self.size,
        }
    }

    #[inline]
    pub fn keys(&self) -> impl Iterator<Item = K> + '_ {
        self.iter().map(|(k, _)| k)
    }

    #[inline]
    pub fn values(&self) -> impl Iterator<Item = V> + '_ {
        self.iter().map(|(_, v)| v)
    }
}

impl<K: PrimitiveInt, V: PrimitiveInt> Default for Prim2PrimHashMap<K, V> {
    fn default() -> Self {
        Self::new(V::DEFAULT_NULL_VALUE)
    }
}

impl<K: PrimitiveInt, V: PrimitiveInt> PartialEq for Prim2PrimHashMap<K, V> {
    fn eq(&self, other: &Self) -> bool {
        if self.size != other.size {
            return false;
        }
        for &(k, v) in self.entries.iter() {
            if v != self.missing_value && other.get(k) != Some(v) {
                return false;
            }
        }
        true
    }
}

impl<K: PrimitiveInt, V: PrimitiveInt> Eq for Prim2PrimHashMap<K, V> {}

impl<K: PrimitiveInt + fmt::Debug, V: PrimitiveInt + fmt::Debug> fmt::Debug
    for Prim2PrimHashMap<K, V>
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

pub struct Prim2PrimIter<'a, K: PrimitiveInt, V: PrimitiveInt> {
    entries: &'a [(K, V)],
    missing_value: V,
    index: usize,
    remaining: usize,
}

impl<K: PrimitiveInt, V: PrimitiveInt> Iterator for Prim2PrimIter<'_, K, V> {
    type Item = (K, V);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        while self.index < self.entries.len() {
            let (k, v) = self.entries[self.index];
            self.index += 1;
            if v != self.missing_value {
                self.remaining -= 1;
                return Some((k, v));
            }
        }
        None
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl<K: PrimitiveInt, V: PrimitiveInt> ExactSizeIterator for Prim2PrimIter<'_, K, V> {}
impl<K: PrimitiveInt, V: PrimitiveInt> FusedIterator for Prim2PrimIter<'_, K, V> {}

impl<K: PrimitiveInt, V: PrimitiveInt> FromIterator<(K, V)> for Prim2PrimHashMap<K, V> {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(iter: I) -> Self {
        let iter = iter.into_iter();
        let (lower, _) = iter.size_hint();
        let cap = table_capacity_for(lower, DEFAULT_LOAD_FACTOR, Self::MIN_CAPACITY)
            .expect("capacity overflow");
        let mut map = Self::with_capacity(cap, DEFAULT_LOAD_FACTOR, V::DEFAULT_NULL_VALUE)
            .expect("valid map config");
        for (k, v) in iter {
            map.put(k, v);
        }
        map
    }
}

impl<K: PrimitiveInt, V: PrimitiveInt> Extend<(K, V)> for Prim2PrimHashMap<K, V> {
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

impl<'a, K: PrimitiveInt, V: PrimitiveInt> IntoIterator for &'a Prim2PrimHashMap<K, V> {
    type Item = (K, V);
    type IntoIter = Prim2PrimIter<'a, K, V>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}
