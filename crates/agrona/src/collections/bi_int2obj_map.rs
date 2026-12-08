use core::fmt;

use crate::collections::hashing::{Hashing, DEFAULT_LOAD_FACTOR};
use crate::collections::prim2obj_map::{Prim2ObjectEntry, Prim2ObjectHashMap};
use crate::error::AgronaError;

/// Two-int compound key map to inline values `V`, backed by `Prim2ObjectHashMap<i64, V>`.
///
/// Use `BiInt2NullableObjectMap<V> = BiInt2ObjectMap<Option<V>>` for nullable values.
#[derive(Clone, PartialEq, Eq)]
pub struct BiInt2ObjectMap<V> {
    inner: Prim2ObjectHashMap<i64, V>,
}

impl<V> BiInt2ObjectMap<V> {
    #[inline]
    pub fn new() -> Self {
        Self {
            inner: Prim2ObjectHashMap::with_capacity(
                Prim2ObjectHashMap::<i64, V>::MIN_CAPACITY,
                DEFAULT_LOAD_FACTOR,
            )
            .expect("valid default map"),
        }
    }

    #[inline]
    pub fn with_capacity(initial_capacity: usize, load_factor: f32) -> Result<Self, AgronaError> {
        Ok(Self {
            inner: Prim2ObjectHashMap::with_capacity(initial_capacity, load_factor)?,
        })
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.inner.capacity()
    }

    #[inline]
    pub fn contains_key(&self, key_part_a: i32, key_part_b: i32) -> bool {
        self.inner
            .contains_key(Hashing::compound_key(key_part_a, key_part_b))
    }

    #[inline]
    pub fn get(&self, key_part_a: i32, key_part_b: i32) -> Option<&V> {
        self.inner
            .get(Hashing::compound_key(key_part_a, key_part_b))
    }

    #[inline]
    pub fn get_mut(&mut self, key_part_a: i32, key_part_b: i32) -> Option<&mut V> {
        self.inner
            .get_mut(Hashing::compound_key(key_part_a, key_part_b))
    }

    #[inline]
    pub fn put(&mut self, key_part_a: i32, key_part_b: i32, value: V) -> Option<V> {
        self.inner
            .put(Hashing::compound_key(key_part_a, key_part_b), value)
    }

    #[inline]
    pub fn put_if_absent(&mut self, key_part_a: i32, key_part_b: i32, value: V) -> Option<&V> {
        self.inner
            .put_if_absent(Hashing::compound_key(key_part_a, key_part_b), value)
    }

    #[inline]
    pub fn replace(&mut self, key_part_a: i32, key_part_b: i32, value: V) -> Option<V> {
        self.inner
            .replace(Hashing::compound_key(key_part_a, key_part_b), value)
    }

    #[inline]
    pub fn compute_if_absent<F: FnOnce(i32, i32) -> V>(
        &mut self,
        key_part_a: i32,
        key_part_b: i32,
        mapping_fn: F,
    ) -> &mut V {
        let key = Hashing::compound_key(key_part_a, key_part_b);
        self.inner
            .compute_if_absent(key, |_| mapping_fn(key_part_a, key_part_b))
    }

    #[inline]
    pub fn remove(&mut self, key_part_a: i32, key_part_b: i32) -> Option<V> {
        self.inner
            .remove(Hashing::compound_key(key_part_a, key_part_b))
    }

    #[inline]
    pub fn remove_key(&mut self, key_part_a: i32, key_part_b: i32) -> bool {
        self.inner
            .remove_key(Hashing::compound_key(key_part_a, key_part_b))
    }

    #[inline]
    pub fn remove_entry(&mut self, key_part_a: i32, key_part_b: i32, value: &V) -> bool
    where
        V: PartialEq,
    {
        self.inner
            .remove_entry(Hashing::compound_key(key_part_a, key_part_b), value)
    }

    #[inline]
    pub fn clear(&mut self) {
        self.inner.clear();
    }

    #[inline]
    pub fn compact(&mut self) {
        self.inner.compact();
    }

    #[inline]
    pub fn reserve(&mut self, additional: usize) {
        self.inner.reserve(additional);
    }

    #[inline]
    pub fn entry(&mut self, key_part_a: i32, key_part_b: i32) -> Prim2ObjectEntry<'_, i64, V> {
        self.inner
            .entry(Hashing::compound_key(key_part_a, key_part_b))
    }

    #[inline]
    pub fn retain<F: FnMut(i32, i32, &mut V) -> bool>(&mut self, mut predicate: F) {
        self.inner.retain(|compound, v| {
            predicate(
                Hashing::unpack_key_a(compound),
                Hashing::unpack_key_b(compound),
                v,
            )
        });
    }

    #[inline]
    pub fn for_each<F: FnMut(i32, i32, &V)>(&self, mut consumer: F) {
        for (compound, v) in self.inner.iter() {
            consumer(
                Hashing::unpack_key_a(compound),
                Hashing::unpack_key_b(compound),
                v,
            );
        }
    }

    #[inline]
    pub fn iter(&self) -> impl Iterator<Item = (i32, i32, &V)> + '_ {
        self.inner.iter().map(|(compound, v)| {
            (
                Hashing::unpack_key_a(compound),
                Hashing::unpack_key_b(compound),
                v,
            )
        })
    }

    #[inline]
    pub fn iter_mut(&mut self) -> impl Iterator<Item = (i32, i32, &mut V)> + '_ {
        self.inner.iter_mut().map(|(compound, v)| {
            (
                Hashing::unpack_key_a(compound),
                Hashing::unpack_key_b(compound),
                v,
            )
        })
    }

    #[inline]
    pub fn keys(&self) -> impl Iterator<Item = (i32, i32)> + '_ {
        self.inner
            .keys()
            .map(|compound| (Hashing::unpack_key_a(compound), Hashing::unpack_key_b(compound)))
    }

    #[inline]
    pub fn values(&self) -> impl Iterator<Item = &V> + '_ {
        self.inner.values()
    }

    #[inline]
    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut V> + '_ {
        self.inner.values_mut()
    }
}

impl<V> FromIterator<(i32, i32, V)> for BiInt2ObjectMap<V> {
    fn from_iter<I: IntoIterator<Item = (i32, i32, V)>>(iter: I) -> Self {
        let iter = iter.into_iter();
        let (lower, _) = iter.size_hint();
        let mut map = Self::new();
        if lower > 0 {
            map.reserve(lower);
        }
        for (a, b, v) in iter {
            map.put(a, b, v);
        }
        map
    }
}

impl<V> Extend<(i32, i32, V)> for BiInt2ObjectMap<V> {
    fn extend<I: IntoIterator<Item = (i32, i32, V)>>(&mut self, iter: I) {
        let iter = iter.into_iter();
        let (lower, _) = iter.size_hint();
        if lower > 0 {
            self.reserve(lower);
        }
        for (a, b, v) in iter {
            self.put(a, b, v);
        }
    }
}

impl<V> Default for BiInt2ObjectMap<V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<V: fmt::Debug> fmt::Debug for BiInt2ObjectMap<V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut dm = f.debug_map();
        for (a, b, v) in self.iter() {
            dm.entry(&format_args!("{a}_{b}"), v);
        }
        dm.finish()
    }
}
