use alloc::string::ToString;
use core::fmt;

use crate::collections::hashing::DEFAULT_LOAD_FACTOR;
use crate::collections::prim2prim_map::{Prim2PrimHashMap, Prim2PrimIter};
use crate::collections::PrimitiveInt;
use crate::error::AgronaError;

/// Open-addressing counter map from primitive keys to primitive counter values
/// (`Int2IntCounterMap` / `Long2LongCounterMap`).
///
/// Automatically deletes keys whose counter value returns to `initial_value`.
#[derive(Clone)]
pub struct Prim2PrimCounterMap<K: PrimitiveInt, V: PrimitiveInt> {
    inner: Prim2PrimHashMap<K, V>,
}

impl<K: PrimitiveInt, V: PrimitiveInt> Prim2PrimCounterMap<K, V> {
    pub const MIN_CAPACITY: usize = Prim2PrimHashMap::<K, V>::MIN_CAPACITY;

    #[inline]
    pub fn new(initial_value: V) -> Self {
        Self {
            inner: Prim2PrimHashMap::with_capacity(
                Self::MIN_CAPACITY,
                DEFAULT_LOAD_FACTOR,
                initial_value,
            )
            .expect("valid default counter map config"),
        }
    }

    #[inline]
    pub fn with_capacity(
        initial_capacity: usize,
        load_factor: f32,
        initial_value: V,
    ) -> Result<Self, AgronaError> {
        Ok(Self {
            inner: Prim2PrimHashMap::with_capacity(initial_capacity, load_factor, initial_value)?,
        })
    }

    #[inline]
    pub fn initial_value(&self) -> V {
        self.inner.missing_value()
    }

    #[inline]
    pub fn load_factor(&self) -> f32 {
        self.inner.load_factor()
    }

    #[inline]
    pub fn resize_threshold(&self) -> usize {
        self.inner.resize_threshold()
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
    pub fn get(&self, key: K) -> V {
        self.inner.get_or_missing(key)
    }

    #[inline]
    pub fn contains_key(&self, key: K) -> bool {
        self.inner.contains_key(key)
    }

    #[inline]
    pub fn contains_value(&self, value: V) -> bool {
        self.inner.contains_value(value)
    }

    pub fn try_put(&mut self, key: K, value: V) -> Result<V, AgronaError> {
        let init = self.initial_value();
        if value == init {
            return Err(AgronaError::InvalidArgument(
                "cannot accept initial_value as a mapped value".to_string(),
            ));
        }
        Ok(self.inner.put(key, value).unwrap_or(init))
    }

    #[inline]
    pub fn put(&mut self, key: K, value: V) -> V {
        let init = self.initial_value();
        assert!(
            value != init,
            "cannot accept initial_value as a mapped value"
        );
        self.inner.put(key, value).unwrap_or(init)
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
        let init = self.initial_value();
        let mut old_val = init;
        self.inner.compute(key, |_, existing| {
            old_val = existing.unwrap_or(init);
            let new_val = old_val.wrapping_add_prim(amount);
            (new_val != init).then_some(new_val)
        });
        old_val
    }

    #[inline]
    pub fn compute_if_absent<F: FnOnce(K) -> V>(&mut self, key: K, mapping_fn: F) -> V {
        self.inner
            .compute_if_absent(key, mapping_fn)
            .unwrap_or_else(|| self.initial_value())
    }

    #[inline]
    pub fn remove(&mut self, key: K) -> V {
        self.inner
            .remove(key)
            .unwrap_or_else(|| self.initial_value())
    }

    #[inline]
    pub fn clear(&mut self) {
        self.inner.clear();
    }

    #[inline]
    pub fn reserve(&mut self, additional: usize) {
        self.inner.reserve(additional);
    }

    #[inline]
    pub fn compact(&mut self) {
        self.inner.compact();
    }

    #[inline]
    pub fn min_value(&self) -> Option<V> {
        self.inner.min_value()
    }

    #[inline]
    pub fn max_value(&self) -> Option<V> {
        self.inner.max_value()
    }

    #[inline]
    pub fn for_each<F: FnMut(K, V)>(&self, consumer: F) {
        self.inner.for_each(consumer);
    }

    #[inline]
    pub fn iter(&self) -> Prim2PrimIter<'_, K, V> {
        self.inner.iter()
    }
}

impl<K: PrimitiveInt, V: PrimitiveInt> Default for Prim2PrimCounterMap<K, V> {
    fn default() -> Self {
        Self::new(V::ZERO)
    }
}

impl<K: PrimitiveInt, V: PrimitiveInt> PartialEq for Prim2PrimCounterMap<K, V> {
    fn eq(&self, other: &Self) -> bool {
        self.initial_value() == other.initial_value() && self.inner == other.inner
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
