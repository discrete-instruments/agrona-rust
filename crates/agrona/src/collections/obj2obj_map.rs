use core::borrow::Borrow;
use core::fmt;
use core::hash::Hash;
use core::mem::MaybeUninit;

use crate::bit_util::BitUtil;
use crate::collections::bitset::{BitSet, BitSetOnesIter};
use crate::collections::hashing::{Hashing, DEFAULT_LOAD_FACTOR};
use crate::collections::validate_load_factor;
use crate::error::AgronaError;

/// Open-addressing hash map from owned `K` keys to inline `V` values with `Borrow<Q>` lookup
/// and backward-shift deletion.
pub struct Object2ObjectHashMap<K: Eq + Hash, V> {
    occupied: BitSet,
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

        Ok(Self {
            occupied: BitSet::new(cap),
            keys: Self::alloc_uninit(cap),
            values: Self::alloc_uninit(cap),
            load_factor,
            resize_threshold: (cap as f32 * load_factor) as usize,
            size: 0,
        })
    }

    fn alloc_uninit<T>(cap: usize) -> Box<[MaybeUninit<T>]> {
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
        self.keys.len()
    }

    #[inline(always)]
    fn mask(&self) -> usize {
        self.keys.len() - 1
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
            // SAFETY: `index` is masked to `keys.len() - 1`.
            if unsafe { !self.occupied.get_unchecked(index) } {
                return (index, false);
            }
            if unsafe { self.keys.get_unchecked(index).assume_init_ref() }.borrow() == key {
                return (index, true);
            }
            index = (index + 1) & mask;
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

    #[inline]
    pub fn get<Q>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let (idx, found) = self.find_slot(key);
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
        let (idx, found) = self.find_slot(key);
        if found {
            Some(unsafe { self.values.get_unchecked_mut(idx).assume_init_mut() })
        } else {
            None
        }
    }

    #[inline]
    pub fn entry(&mut self, key: K) -> Object2ObjectEntry<'_, K, V> {
        let (idx, found) = self.find_slot(&key);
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
                key,
            })
        }
    }

    #[inline]
    pub fn put(&mut self, key: K, value: V) -> Option<V> {
        let (idx, found) = self.find_slot(&key);
        if found {
            let old = unsafe { self.values.get_unchecked(idx).assume_init_read() };
            unsafe { self.values.get_unchecked_mut(idx).write(value) };
            Some(old)
        } else {
            unsafe {
                self.keys.get_unchecked_mut(idx).write(key);
                self.values.get_unchecked_mut(idx).write(value);
                self.occupied.set_unchecked(idx);
            }
            self.size += 1;
            if self.size > self.resize_threshold {
                self.increase_capacity();
            }
            None
        }
    }

    pub fn compute_if_absent<F: FnOnce(&K) -> V>(&mut self, key: K, mapping_fn: F) -> &mut V {
        let (mut idx, found) = self.find_slot(&key);
        if found {
            return unsafe { self.values.get_unchecked_mut(idx).assume_init_mut() };
        }
        let val = mapping_fn(&key);
        if self.size + 1 > self.resize_threshold {
            self.increase_capacity();
            idx = self.find_slot(&key).0;
        }
        unsafe {
            self.keys.get_unchecked_mut(idx).write(key);
            self.values.get_unchecked_mut(idx).write(val);
            self.occupied.set_unchecked(idx);
        }
        self.size += 1;
        unsafe { self.values.get_unchecked_mut(idx).assume_init_mut() }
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
        let old = unsafe {
            self.keys.get_unchecked_mut(idx).assume_init_drop();
            let v = self.values.get_unchecked(idx).assume_init_read();
            self.occupied.clear_unchecked(idx);
            v
        };
        self.size -= 1;
        self.compact_chain(idx);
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
        for step in (1..len).rev() {
            let idx = (stop + step) & mask;
            if unsafe { self.occupied.get_unchecked(idx) } {
                let keep = unsafe {
                    predicate(
                        self.keys.get_unchecked(idx).assume_init_ref(),
                        self.values.get_unchecked_mut(idx).assume_init_mut(),
                    )
                };
                if !keep {
                    unsafe {
                        self.keys.get_unchecked_mut(idx).assume_init_drop();
                        self.values.get_unchecked_mut(idx).assume_init_drop();
                        self.occupied.clear_unchecked(idx);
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
            if unsafe { !self.occupied.get_unchecked(index) } {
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
                    let v = self.values.get_unchecked(index).assume_init_read();
                    self.keys.get_unchecked_mut(delete_index).write(k);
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
            unsafe {
                self.keys[idx].assume_init_drop();
                self.values[idx].assume_init_drop();
            }
        }
        self.occupied.clear_all();
        self.size = 0;
    }

    pub fn compact(&mut self) {
        let ideal = ((self.size as f64) * (1.0_f64 / self.load_factor as f64)).round() as usize;
        let new_cap = BitUtil::find_next_positive_power_of_two_usize(ideal.max(Self::MIN_CAPACITY))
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
        let mut new_occupied = BitSet::new(new_capacity);
        let mut new_keys = Self::alloc_uninit(new_capacity);
        let mut new_values = Self::alloc_uninit(new_capacity);
        let mask = new_capacity - 1;

        for idx in self.occupied.iter_ones() {
            let k = unsafe { self.keys[idx].assume_init_read() };
            let v = unsafe { self.values[idx].assume_init_read() };
            let mut dst = Hashing::hash_object_masked(&k, mask);
            while new_occupied.get(dst) {
                dst = (dst + 1) & mask;
            }
            new_keys[dst].write(k);
            new_values[dst].write(v);
            new_occupied.set(dst);
        }

        self.occupied.clear_all();
        self.occupied = new_occupied;
        self.keys = new_keys;
        self.values = new_values;
        self.resize_threshold = (new_capacity as f32 * self.load_factor) as usize;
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
    pub fn keys(&self) -> impl Iterator<Item = &K> + '_ {
        self.iter().map(|(k, _)| k)
    }

    #[inline]
    pub fn values(&self) -> impl Iterator<Item = &V> + '_ {
        self.iter().map(|(_, v)| v)
    }
}

impl<K: Eq + Hash, V> Default for Object2ObjectHashMap<K, V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: Eq + Hash, V> Drop for Object2ObjectHashMap<K, V> {
    fn drop(&mut self) {
        self.clear();
    }
}

impl<K: Eq + Hash + Clone, V: Clone> Clone for Object2ObjectHashMap<K, V> {
    fn clone(&self) -> Self {
        let mut cloned =
            Self::with_capacity(self.capacity(), self.load_factor).expect("valid clone config");
        for idx in self.occupied.iter_ones() {
            let k = unsafe { self.keys[idx].assume_init_ref() }.clone();
            let v = unsafe { self.values[idx].assume_init_ref() }.clone();
            cloned.keys[idx].write(k);
            cloned.values[idx].write(v);
            cloned.occupied.set(idx);
            cloned.size += 1;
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
        Some((
            unsafe { self.keys[idx].assume_init_ref() },
            unsafe { self.values[idx].assume_init_ref() },
        ))
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl<K: Eq + Hash, V> ExactSizeIterator for Object2ObjectIter<'_, K, V> {}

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
        unsafe { self.map.values.get_unchecked_mut(self.index).assume_init_mut() }
    }

    #[inline]
    pub fn into_mut(self) -> &'a mut V {
        unsafe { self.map.values.get_unchecked_mut(self.index).assume_init_mut() }
    }

    #[inline]
    pub fn insert(&mut self, value: V) -> V {
        let old = unsafe { self.map.values.get_unchecked(self.index).assume_init_read() };
        unsafe { self.map.values.get_unchecked_mut(self.index).write(value) };
        old
    }

    #[inline]
    pub fn remove(self) -> V {
        let old = unsafe {
            self.map.keys.get_unchecked_mut(self.index).assume_init_drop();
            let v = self.map.values.get_unchecked(self.index).assume_init_read();
            self.map.occupied.clear_unchecked(self.index);
            v
        };
        self.map.size -= 1;
        self.map.compact_chain(self.index);
        old
    }

    #[inline]
    pub fn remove_entry(self) -> (K, V) {
        let (k, v) = unsafe {
            let k = self.map.keys.get_unchecked(self.index).assume_init_read();
            let v = self.map.values.get_unchecked(self.index).assume_init_read();
            self.map.occupied.clear_unchecked(self.index);
            (k, v)
        };
        self.map.size -= 1;
        self.map.compact_chain(self.index);
        (k, v)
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
        let mut idx = self.index;
        if self.map.size + 1 > self.map.resize_threshold {
            self.map.increase_capacity();
            idx = self.map.find_slot(&self.key).0;
        }
        unsafe {
            self.map.keys.get_unchecked_mut(idx).write(self.key);
            self.map.values.get_unchecked_mut(idx).write(value);
            self.map.occupied.set_unchecked(idx);
        }
        self.map.size += 1;
        unsafe { self.map.values.get_unchecked_mut(idx).assume_init_mut() }
    }
}
