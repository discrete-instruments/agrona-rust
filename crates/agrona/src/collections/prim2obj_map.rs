use core::fmt;
use core::mem::MaybeUninit;

use crate::bit_util::BitUtil;
use crate::collections::bitset::{BitSet, BitSetOnesIter};
use crate::collections::hashing::DEFAULT_LOAD_FACTOR;
use crate::collections::{validate_load_factor, PrimitiveInt};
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
        .ok_or_else(|| AgronaError::InvalidArgument("initial_capacity overflow".to_string()))?;

        let values = Self::alloc_uninit_values(cap);
        Ok(Self {
            occupied: BitSet::new(cap),
            keys: vec![K::ZERO; cap].into_boxed_slice(),
            values,
            load_factor,
            resize_threshold: (cap as f32 * load_factor) as usize,
            size: 0,
        })
    }

    fn alloc_uninit_values(cap: usize) -> Box<[MaybeUninit<V>]> {
        let mut v = Vec::with_capacity(cap);
        // SAFETY: `MaybeUninit<V>` does not require initialization.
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
            // SAFETY: `idx` is in bounds and currently vacant.
            unsafe {
                *self.keys.get_unchecked_mut(idx) = key;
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

    #[inline]
    pub fn put_if_absent(&mut self, key: K, value: V) -> Option<&V> {
        let (idx, found) = self.find_slot(key);
        if found {
            Some(unsafe { self.values.get_unchecked(idx).assume_init_ref() })
        } else {
            unsafe {
                *self.keys.get_unchecked_mut(idx) = key;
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

    #[inline]
    pub fn compute_if_absent<F: FnOnce(K) -> V>(&mut self, key: K, mapping_fn: F) -> &mut V {
        let (mut idx, found) = self.find_slot(key);
        if found {
            return unsafe { self.values.get_unchecked_mut(idx).assume_init_mut() };
        }
        let val = mapping_fn(key);
        unsafe {
            *self.keys.get_unchecked_mut(idx) = key;
            self.values.get_unchecked_mut(idx).write(val);
            self.occupied.set_unchecked(idx);
        }
        self.size += 1;
        if self.size > self.resize_threshold {
            self.increase_capacity();
            idx = self.find_slot(key).0;
        }
        unsafe { self.values.get_unchecked_mut(idx).assume_init_mut() }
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
            unsafe { self.values[idx].assume_init_drop() };
            self.values[idx].write(new_value);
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
        // SAFETY: `idx` is occupied.
        let old = unsafe { self.values.get_unchecked(idx).assume_init_read() };
        unsafe { self.occupied.clear_unchecked(idx) };
        self.size -= 1;
        self.compact_chain(idx);
        Some(old)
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
            unsafe {
                self.values.get_unchecked_mut(idx).assume_init_drop();
                self.occupied.clear_unchecked(idx);
            }
            self.size -= 1;
            self.compact_chain(idx);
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
        for step in (1..len).rev() {
            let idx = (stop + step) & mask;
            if unsafe { self.occupied.get_unchecked(idx) } {
                let k = unsafe { *self.keys.get_unchecked(idx) };
                let keep = predicate(k, unsafe { self.values.get_unchecked_mut(idx).assume_init_mut() });
                if !keep {
                    unsafe {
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
            let k = unsafe { *self.keys.get_unchecked(index) };
            let hash = k.hash_masked(mask);
            if (index < hash && (hash <= delete_index || delete_index <= index))
                || (hash <= delete_index && delete_index <= index)
            {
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
        for idx in self.occupied.iter_ones() {
            // SAFETY: each yielded `idx` is currently initialized.
            unsafe { self.values[idx].assume_init_drop() };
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
        let mut new_keys = vec![K::ZERO; new_capacity].into_boxed_slice();
        let mut new_values = Self::alloc_uninit_values(new_capacity);
        let mask = new_capacity - 1;

        for idx in self.occupied.iter_ones() {
            let k = self.keys[idx];
            let v = unsafe { self.values[idx].assume_init_read() };
            let mut dst = k.hash_masked(mask);
            while new_occupied.get(dst) {
                dst = (dst + 1) & mask;
            }
            new_keys[dst] = k;
            new_values[dst].write(v);
            new_occupied.set(dst);
        }

        // Old values were moved out via `assume_init_read`; clear `occupied` before replacing so
        // `Drop` won't double-drop anything.
        self.occupied.clear_all();
        self.occupied = new_occupied;
        self.keys = new_keys;
        self.values = new_values;
        self.resize_threshold = (new_capacity as f32 * self.load_factor) as usize;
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
            occupied: &self.occupied,
            keys: &self.keys,
            values: &mut self.values,
            index: 0,
            remaining: self.size,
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
        self.clear();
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
        Some((self.keys[idx], unsafe { self.values[idx].assume_init_ref() }))
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl<K: PrimitiveInt, V> ExactSizeIterator for Prim2ObjectIter<'_, K, V> {}

pub struct Prim2ObjectIterMut<'a, K: PrimitiveInt, V> {
    occupied: &'a BitSet,
    keys: &'a [K],
    values: &'a mut [MaybeUninit<V>],
    index: usize,
    remaining: usize,
}

impl<'a, K: PrimitiveInt, V> Iterator for Prim2ObjectIterMut<'a, K, V> {
    type Item = (K, &'a mut V);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        while self.index < self.keys.len() {
            let idx = self.index;
            self.index += 1;
            if self.occupied.get(idx) {
                self.remaining -= 1;
                let k = self.keys[idx];
                // SAFETY: each yielded `idx` is strictly increasing and disjoint.
                let val_ptr = unsafe { self.values.as_mut_ptr().add(idx) };
                let v_ref = unsafe { (*val_ptr).assume_init_mut() };
                return Some((k, v_ref));
            }
        }
        None
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl<K: PrimitiveInt, V> ExactSizeIterator for Prim2ObjectIterMut<'_, K, V> {}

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
        let old = unsafe { self.map.values.get_unchecked(self.index).assume_init_read() };
        unsafe { self.map.occupied.clear_unchecked(self.index) };
        self.map.size -= 1;
        self.map.compact_chain(self.index);
        old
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
        let mut idx = self.index;
        unsafe {
            *self.map.keys.get_unchecked_mut(idx) = self.key;
            self.map.values.get_unchecked_mut(idx).write(value);
            self.map.occupied.set_unchecked(idx);
        }
        self.map.size += 1;
        if self.map.size > self.map.resize_threshold {
            self.map.increase_capacity();
            idx = self.map.find_slot(self.key).0;
        }
        unsafe { self.map.values.get_unchecked_mut(idx).assume_init_mut() }
    }
}
