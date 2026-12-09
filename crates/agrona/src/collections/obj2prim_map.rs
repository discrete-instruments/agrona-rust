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

/// Open-addressing hash map from owned `K` keys to primitive integer values (`Object2IntHashMap` /
/// `Object2LongHashMap`), supporting 1-byte H2 metadata tags, `Borrow<Q>` zero-allocation lookups,
/// and branchless backward-shift deletion.
pub struct Object2PrimHashMap<K: Eq + Hash, V: PrimitiveInt> {
    ctrl: Box<[u8]>,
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
        Self::validate_layouts(cap)?;

        Ok(Self {
            ctrl: vec![0u8; cap].into_boxed_slice(),
            keys: alloc_uninit_slice(cap),
            values: vec![missing_value; cap].into_boxed_slice(),
            load_factor,
            missing_value,
            resize_threshold: ((cap as f32 * load_factor) as usize).max(1),
            size: 0,
        })
    }

    fn validate_layouts(cap: usize) -> Result<(), AgronaError> {
        Layout::array::<u8>(cap)
            .and_then(|_| Layout::array::<MaybeUninit<K>>(cap))
            .and_then(|_| Layout::array::<V>(cap))
            .map_err(|_| AgronaError::InvalidArgument("capacity layout overflow".to_string()))?;
        Ok(())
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
    fn insert_vacant(&mut self, mut idx: usize, mut tag: u8, hash: u64, key: K, value: V) {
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
            *self.values.get_unchecked_mut(idx) = value;
        }
        self.size += 1;
    }

    #[inline]
    fn remove_at(&mut self, idx: usize) -> (K, V) {
        let old = unsafe { *self.values.get_unchecked(idx) };
        let k = unsafe { self.keys.get_unchecked(idx).assume_init_read() };
        unsafe {
            *self.ctrl.get_unchecked_mut(idx) = 0;
            *self.values.get_unchecked_mut(idx) = self.missing_value;
        }
        self.size -= 1;
        self.compact_chain(idx);
        (k, old)
    }

    #[inline]
    pub fn get_value<Q>(&self, key: &Q) -> V
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let (idx, found, _) = self.find_slot_tagged(key);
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
        let (idx, found, _) = self.find_slot_tagged(key);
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
        self.find_slot_tagged(key).1
    }

    pub fn contains_value(&self, value: V) -> bool {
        if self.size == 0 || value == self.missing_value {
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
        let (idx, found, tag, hash) = self.find_slot_tagged_hash(&key);
        if found {
            unsafe {
                let old = *self.values.get_unchecked(idx);
                *self.values.get_unchecked_mut(idx) = value;
                Some(old)
            }
        } else {
            self.insert_vacant(idx, tag, hash, key, value);
            None
        }
    }

    pub fn put_if_absent(&mut self, key: K, value: V) -> Option<V> {
        assert!(
            value != self.missing_value,
            "cannot accept missing_value as a mapped value"
        );
        let (idx, found, tag, hash) = self.find_slot_tagged_hash(&key);
        if found {
            Some(unsafe { *self.values.get_unchecked(idx) })
        } else {
            self.insert_vacant(idx, tag, hash, key, value);
            None
        }
    }

    pub fn replace<Q>(&mut self, key: &Q, value: V) -> Option<V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        assert!(
            value != self.missing_value,
            "cannot accept missing_value as a mapped value"
        );
        let (idx, found, _) = self.find_slot_tagged(key);
        if found {
            let old = unsafe { *self.values.get_unchecked(idx) };
            unsafe { *self.values.get_unchecked_mut(idx) = value };
            Some(old)
        } else {
            None
        }
    }

    pub fn replace_if<Q>(&mut self, key: &Q, old_value: V, new_value: V) -> bool
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        assert!(
            new_value != self.missing_value,
            "cannot accept missing_value as a mapped value"
        );
        if old_value == self.missing_value {
            return false;
        }
        let (idx, found, _) = self.find_slot_tagged(key);
        if found && unsafe { *self.values.get_unchecked(idx) } == old_value {
            unsafe { *self.values.get_unchecked_mut(idx) = new_value };
            true
        } else {
            false
        }
    }

    pub fn compute_if_absent<F: FnOnce(&K) -> V>(&mut self, key: K, mapping_fn: F) -> Option<V> {
        let (idx, found, tag, hash) = self.find_slot_tagged_hash(&key);
        if found {
            return Some(unsafe { *self.values.get_unchecked(idx) });
        }
        let val = mapping_fn(&key);
        if val != self.missing_value {
            self.insert_vacant(idx, tag, hash, key, val);
            Some(val)
        } else {
            None
        }
    }

    pub fn compute_if_present<Q, F: FnOnce(&K, V) -> V>(
        &mut self,
        key: &Q,
        remapping_fn: F,
    ) -> Option<V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let (idx, found, _) = self.find_slot_tagged(key);
        if !found {
            return None;
        }
        let old = unsafe { *self.values.get_unchecked(idx) };
        let new_val = remapping_fn(
            unsafe { self.keys.get_unchecked(idx).assume_init_ref() },
            old,
        );
        if new_val != self.missing_value {
            unsafe { *self.values.get_unchecked_mut(idx) = new_val };
            Some(new_val)
        } else {
            let (k, _) = self.remove_at(idx);
            drop(k);
            None
        }
    }

    pub fn compute<F: FnOnce(&K, Option<V>) -> Option<V>>(
        &mut self,
        key: K,
        remapping_fn: F,
    ) -> Option<V> {
        let (idx, found, tag, hash) = self.find_slot_tagged_hash(&key);
        if found {
            let old = unsafe { *self.values.get_unchecked(idx) };
            match remapping_fn(
                unsafe { self.keys.get_unchecked(idx).assume_init_ref() },
                Some(old),
            ) {
                Some(new_val) => {
                    assert!(
                        new_val != self.missing_value,
                        "cannot accept missing_value as a mapped value"
                    );
                    unsafe { *self.values.get_unchecked_mut(idx) = new_val };
                    Some(new_val)
                }
                None => {
                    let (k, _) = self.remove_at(idx);
                    drop(k);
                    None
                }
            }
        } else {
            match remapping_fn(&key, None) {
                Some(new_val) => {
                    assert!(
                        new_val != self.missing_value,
                        "cannot accept missing_value as a mapped value"
                    );
                    self.insert_vacant(idx, tag, hash, key, new_val);
                    Some(new_val)
                }
                None => None,
            }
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
        let (idx, found, tag, hash) = self.find_slot_tagged_hash(&key);
        if !found {
            self.insert_vacant(idx, tag, hash, key, value);
            Some(value)
        } else {
            let old = unsafe { *self.values.get_unchecked(idx) };
            match remapping_fn(old, value) {
                Some(new_val) => {
                    assert!(
                        new_val != self.missing_value,
                        "cannot accept missing_value as a mapped value"
                    );
                    unsafe { *self.values.get_unchecked_mut(idx) = new_val };
                    Some(new_val)
                }
                None => {
                    let (k, _) = self.remove_at(idx);
                    drop(k);
                    None
                }
            }
        }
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

    pub fn remove_entry<Q>(&mut self, key: &Q, value: V) -> bool
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        if value == self.missing_value {
            return false;
        }
        let (idx, found, _) = self.find_slot_tagged(key);
        if found && unsafe { *self.values.get_unchecked(idx) } == value {
            let (k, _) = self.remove_at(idx);
            drop(k);
            true
        } else {
            false
        }
    }

    pub fn retain<F: FnMut(&K, V) -> bool>(&mut self, mut predicate: F) {
        if self.size == 0 {
            return;
        }
        let len = self.values.len();
        let mask = len - 1;
        let stop = self
            .ctrl
            .iter()
            .position(|&c| c == 0)
            .expect("open-addressing table always has an empty slot");
        let mut remaining = self.size;
        for step in (1..len).rev() {
            let idx = (stop + step) & mask;
            if unsafe { *self.ctrl.get_unchecked(idx) } != 0 {
                remaining -= 1;
                let v = unsafe { *self.values.get_unchecked(idx) };
                if !predicate(unsafe { self.keys.get_unchecked(idx).assume_init_ref() }, v) {
                    let (k, _) = self.remove_at(idx);
                    drop(k);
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
                    let v = *self.values.get_unchecked(index);
                    self.keys.get_unchecked_mut(delete_index).write(k);
                    *self.values.get_unchecked_mut(delete_index) = v;
                    *self.ctrl.get_unchecked_mut(delete_index) = c;
                    *self.ctrl.get_unchecked_mut(index) = 0;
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
        if !core::mem::needs_drop::<K>() {
            self.ctrl.fill(0);
            self.values.fill(self.missing_value);
            self.size = 0;
            return;
        }
        for i in 0..self.values.len() {
            if self.ctrl[i] != 0 {
                self.ctrl[i] = 0;
                self.values[i] = self.missing_value;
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
            map: &'a mut Object2PrimHashMap<K, V>,
            ctrl: Box<[u8]>,
            keys: Box<[MaybeUninit<K>]>,
            done: bool,
        }
        impl<K: Eq + Hash, V: PrimitiveInt> Drop for RehashGuard<'_, K, V> {
            fn drop(&mut self) {
                if self.done {
                    return;
                }
                if core::mem::needs_drop::<K>() {
                    for i in 0..self.ctrl.len() {
                        if self.ctrl[i] != 0 {
                            self.ctrl[i] = 0;
                            let k = unsafe { self.keys[i].assume_init_read() };
                            drop(k);
                        }
                    }
                    self.map.clear();
                } else {
                    self.map.ctrl.fill(0);
                    self.map.values.fill(self.map.missing_value);
                    self.map.size = 0;
                }
            }
        }

        let ctrl = vec![0u8; new_capacity].into_boxed_slice();
        let keys = alloc_uninit_slice(new_capacity);
        let mut new_values = vec![self.missing_value; new_capacity].into_boxed_slice();
        let mask = new_capacity - 1;
        let total_size = self.size;
        let missing = self.missing_value;

        let mut guard = RehashGuard {
            map: self,
            ctrl,
            keys,
            done: false,
        };

        for i in 0..guard.map.values.len() {
            if guard.map.ctrl[i] != 0 {
                let v = guard.map.values[i];
                let k = unsafe { guard.map.keys[i].assume_init_read() };
                guard.map.ctrl[i] = 0;
                guard.map.values[i] = missing;
                guard.map.size -= 1;
                let (mut dst, tag) = Hashing::hash_object_slot_and_tag(&k, mask);
                while guard.ctrl[dst] != 0 {
                    dst = (dst + 1) & mask;
                }
                guard.ctrl[dst] = tag;
                guard.keys[dst].write(k);
                new_values[dst] = v;
            }
        }

        guard.map.ctrl = core::mem::replace(&mut guard.ctrl, Box::new([]));
        guard.map.keys = core::mem::replace(&mut guard.keys, Box::new([]));
        guard.map.values = new_values;
        guard.map.size = total_size;
        guard.map.resize_threshold =
            ((new_capacity as f32 * guard.map.load_factor) as usize).max(1);
        guard.done = true;
    }

    #[inline]
    pub fn iter(&self) -> Object2PrimIter<'_, K, V> {
        Object2PrimIter {
            ctrl: &self.ctrl,
            keys: &self.keys,
            values: &self.values,
            index: 0,
            remaining: self.size,
        }
    }

    #[inline]
    pub fn keys(&self) -> impl ExactSizeIterator<Item = &K> + '_ {
        self.iter().map(|(k, _)| k)
    }

    #[inline]
    pub fn values(&self) -> impl ExactSizeIterator<Item = V> + '_ {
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
        if core::mem::needs_drop::<K>() {
            self.clear();
        }
    }
}

impl<K: Eq + Hash + Clone, V: PrimitiveInt> Clone for Object2PrimHashMap<K, V> {
    fn clone(&self) -> Self {
        let mut cloned = Self::with_capacity(self.capacity(), self.load_factor, self.missing_value)
            .expect("valid clone config");
        for i in 0..self.values.len() {
            let c = self.ctrl[i];
            if c != 0 {
                let k = unsafe { self.keys[i].assume_init_ref() }.clone();
                cloned.ctrl[i] = c;
                cloned.keys[i].write(k);
                cloned.values[i] = self.values[i];
                cloned.size += 1;
                if cloned.size == self.size {
                    break;
                }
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
    ctrl: &'a [u8],
    keys: &'a [MaybeUninit<K>],
    values: &'a [V],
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
        while self.index < self.ctrl.len() {
            let idx = self.index;
            self.index += 1;
            if self.ctrl[idx] != 0 {
                self.remaining -= 1;
                return Some((
                    unsafe { self.keys[idx].assume_init_ref() },
                    self.values[idx],
                ));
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
impl<K: Eq + Hash, V: PrimitiveInt> FusedIterator for Object2PrimIter<'_, K, V> {}

impl<K: Eq + Hash, V: PrimitiveInt> FromIterator<(K, V)> for Object2PrimHashMap<K, V> {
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

impl<K: Eq + Hash, V: PrimitiveInt> Extend<(K, V)> for Object2PrimHashMap<K, V> {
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

impl<'a, K: Eq + Hash, V: PrimitiveInt> IntoIterator for &'a Object2PrimHashMap<K, V> {
    type Item = (&'a K, V);
    type IntoIter = Object2PrimIter<'a, K, V>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}
