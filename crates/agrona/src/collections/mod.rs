pub mod array_list;
pub mod array_queue;
pub mod bi_int2obj_map;
pub mod bitset;
pub mod cache;
pub mod hashing;
pub mod lru_cache;
pub mod obj2obj_map;
pub mod obj2prim_counter;
pub mod obj2prim_map;
pub mod obj_set;
pub mod prim2obj_map;
pub mod prim2prim_counter;
pub mod prim2prim_map;
pub mod prim_set;

pub use array_list::PrimitiveArrayList;
pub use array_queue::{ArrayQueueIter, PrimitiveArrayQueue};
pub use bi_int2obj_map::BiInt2ObjectMap;
pub use bitset::{BitSet, BitSetOnesIter};
pub use cache::Prim2ObjectCache;
pub use hashing::{Hashing, DEFAULT_LOAD_FACTOR};
pub use lru_cache::PrimLruCache;
pub use obj2obj_map::{
    Object2ObjectEntry, Object2ObjectHashMap, Object2ObjectIntoIter, Object2ObjectIter,
    Object2ObjectIterMut, Object2ObjectOccupiedEntry, Object2ObjectVacantEntry,
};
pub use obj2prim_counter::Object2PrimCounterMap;
pub use obj2prim_map::{Object2PrimHashMap, Object2PrimIter};
pub use obj_set::{ObjectHashSet, ObjectHashSetIntoIter, ObjectHashSetIter};
pub use prim2obj_map::{
    Prim2ObjectEntry, Prim2ObjectHashMap, Prim2ObjectIntoIter, Prim2ObjectIter,
    Prim2ObjectIterMut, Prim2ObjectOccupiedEntry, Prim2ObjectVacantEntry,
};
pub use prim2prim_counter::Prim2PrimCounterMap;
pub use prim2prim_map::{Prim2PrimHashMap, Prim2PrimIter};
pub use prim_set::{PrimHashSetIter, PrimitiveHashSet};

use alloc::{format, vec::Vec};
use core::hash::Hash;
#[cfg(feature = "std")]
use std::collections::HashMap;

use crate::bit_util::BitUtil;
use crate::error::AgronaError;

mod private {
    pub trait Sealed {}
    impl Sealed for i32 {}
    impl Sealed for i64 {}
    impl Sealed for u32 {}
    impl Sealed for u64 {}
}

/// Sealed trait unifying primitive integer keys and values (`i32`, `i64`, `u32`, `u64`).
pub trait PrimitiveInt: private::Sealed + Copy + Eq + Ord + Hash {
    const ZERO: Self;
    const ONE: Self;
    const NEG_ONE: Self;
    const DEFAULT_NULL_VALUE: Self;

    fn hash_masked(self, mask: usize) -> usize;
    fn wrapping_add_prim(self, rhs: Self) -> Self;
}

impl PrimitiveInt for i32 {
    const ZERO: Self = 0;
    const ONE: Self = 1;
    const NEG_ONE: Self = -1;
    const DEFAULT_NULL_VALUE: Self = i32::MIN;

    #[inline(always)]
    fn hash_masked(self, mask: usize) -> usize {
        Hashing::hash_i32_masked(self, mask)
    }

    #[inline(always)]
    fn wrapping_add_prim(self, rhs: Self) -> Self {
        self.wrapping_add(rhs)
    }
}

impl PrimitiveInt for i64 {
    const ZERO: Self = 0;
    const ONE: Self = 1;
    const NEG_ONE: Self = -1;
    const DEFAULT_NULL_VALUE: Self = i64::MIN;

    #[inline(always)]
    fn hash_masked(self, mask: usize) -> usize {
        Hashing::hash_i64_masked(self, mask)
    }

    #[inline(always)]
    fn wrapping_add_prim(self, rhs: Self) -> Self {
        self.wrapping_add(rhs)
    }
}

impl PrimitiveInt for u32 {
    const ZERO: Self = 0;
    const ONE: Self = 1;
    const NEG_ONE: Self = u32::MAX;
    const DEFAULT_NULL_VALUE: Self = u32::MAX;

    #[inline(always)]
    fn hash_masked(self, mask: usize) -> usize {
        Hashing::hash_i32_masked(self as i32, mask)
    }

    #[inline(always)]
    fn wrapping_add_prim(self, rhs: Self) -> Self {
        self.wrapping_add(rhs)
    }
}

impl PrimitiveInt for u64 {
    const ZERO: Self = 0;
    const ONE: Self = 1;
    const NEG_ONE: Self = u64::MAX;
    const DEFAULT_NULL_VALUE: Self = u64::MAX;

    #[inline(always)]
    fn hash_masked(self, mask: usize) -> usize {
        Hashing::hash_i64_masked(self as i64, mask)
    }

    #[inline(always)]
    fn wrapping_add_prim(self, rhs: Self) -> Self {
        self.wrapping_add(rhs)
    }
}

// -----------------------------------------------------------------------------
// Agrona type aliases (Int* and Long* specializations + Nullable aliases)
// -----------------------------------------------------------------------------

pub type IntArrayList = PrimitiveArrayList<i32>;
pub type LongArrayList = PrimitiveArrayList<i64>;

pub type IntArrayQueue = PrimitiveArrayQueue<i32>;
pub type LongArrayQueue = PrimitiveArrayQueue<i64>;

pub type Int2IntHashMap = Prim2PrimHashMap<i32, i32>;
pub type Long2LongHashMap = Prim2PrimHashMap<i64, i64>;
pub type Int2LongHashMap = Prim2PrimHashMap<i32, i64>;
pub type Long2IntHashMap = Prim2PrimHashMap<i64, i32>;

pub type Int2IntCounterMap = Prim2PrimCounterMap<i32, i32>;
pub type Long2LongCounterMap = Prim2PrimCounterMap<i64, i64>;

pub type Int2ObjectHashMap<V> = Prim2ObjectHashMap<i32, V>;
pub type Long2ObjectHashMap<V> = Prim2ObjectHashMap<i64, V>;
pub type Int2NullableObjectHashMap<V> = Prim2ObjectHashMap<i32, Option<V>>;
pub type Long2NullableObjectHashMap<V> = Prim2ObjectHashMap<i64, Option<V>>;

pub type Object2IntHashMap<K> = Object2PrimHashMap<K, i32>;
pub type Object2LongHashMap<K> = Object2PrimHashMap<K, i64>;

pub type Object2IntCounterMap<K> = Object2PrimCounterMap<K, i32>;
pub type Object2LongCounterMap<K> = Object2PrimCounterMap<K, i64>;

pub type Object2NullableObjectHashMap<K, V> = Object2ObjectHashMap<K, Option<V>>;
pub type BiInt2NullableObjectMap<V> = BiInt2ObjectMap<Option<V>>;

pub type IntHashSet = PrimitiveHashSet<i32>;
pub type LongHashSet = PrimitiveHashSet<i64>;

pub type Int2ObjectCache<V, F> = Prim2ObjectCache<i32, V, F>;
pub type Long2ObjectCache<V, F> = Prim2ObjectCache<i64, V, F>;

pub type IntLruCache<V, Factory, Closer> = PrimLruCache<i32, V, Factory, Closer>;
pub type LongLruCache<V, Factory, Closer> = PrimLruCache<i64, V, Factory, Closer>;

// -----------------------------------------------------------------------------
// Validation & Collection utilities
// -----------------------------------------------------------------------------

/// Validates `0.1 <= load_factor <= 0.9`, rejecting `NaN`.
#[inline]
pub fn validate_load_factor(load_factor: f32) -> Result<(), AgronaError> {
    if !(0.1..=0.9).contains(&load_factor) {
        return Err(AgronaError::InvalidArgument(format!(
            "load_factor must be in [0.1, 0.9]: {load_factor}"
        )));
    }
    Ok(())
}

#[inline]
pub fn validate_positive_power_of_two(value: usize) -> Result<(), AgronaError> {
    if !BitUtil::is_power_of_two_usize(value) {
        return Err(AgronaError::InvalidArgument(format!(
            "value must be a positive power of two: {value}"
        )));
    }
    Ok(())
}

#[inline]
pub(crate) fn ceil_nonneg_usize(x: f64) -> usize {
    if x <= 0.0 {
        return 0;
    }
    let t = x as usize;
    if (t as f64) < x { t + 1 } else { t }
}

pub struct ArrayUtil;

impl ArrayUtil {
    pub const UNKNOWN_INDEX: isize = -1;
    pub const MAX_CAPACITY: usize = i32::MAX as usize - 8;

    #[inline]
    pub fn add<T>(vec: &mut Vec<T>, element: T) {
        vec.push(element);
    }

    /// Removes the **last** matching element (preserving Java `ArrayUtil.remove(T[], T)`).
    pub fn remove_last_eq<T: PartialEq>(vec: &mut Vec<T>, target: &T) -> bool {
        if let Some(idx) = vec.iter().rposition(|x| x == target) {
            vec.remove(idx);
            true
        } else {
            false
        }
    }

    pub fn ensure_capacity<T: Default + Clone>(vec: &mut Vec<T>, required_len: usize) {
        if vec.len() < required_len {
            vec.resize(required_len, T::default());
        }
    }
}

pub struct ArrayListUtil;

impl ArrayListUtil {
    #[inline]
    pub fn fast_unordered_remove<T>(vec: &mut Vec<T>, index: usize) -> T {
        vec.swap_remove(index)
    }

    pub fn fast_unordered_remove_eq<T: PartialEq>(vec: &mut Vec<T>, target: &T) -> bool {
        if let Some(idx) = vec.iter().position(|x| x == target) {
            vec.swap_remove(idx);
            true
        } else {
            false
        }
    }
}

pub struct CollectionUtil;

impl CollectionUtil {
    #[cfg(feature = "std")]
    #[inline]
    pub fn get_or_default<K: Eq + Hash, V, F: FnOnce(&K) -> V>(
        map: &mut HashMap<K, V>,
        key: K,
        supplier: F,
    ) -> &mut V {
        map.entry(key).or_insert_with_key(supplier)
    }

    #[inline]
    pub fn sum<T, F: FnMut(&T) -> i32>(items: &[T], mut mapper: F) -> i32 {
        let mut total = 0i32;
        for item in items {
            total += mapper(item);
        }
        total
    }

    pub fn remove_if<T, F: FnMut(&T) -> bool>(vec: &mut Vec<T>, mut predicate: F) -> usize {
        let before = vec.len();
        vec.retain(|item| !predicate(item));
        before - vec.len()
    }
}

// -----------------------------------------------------------------------------
// Mutable primitive holders
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct MutableBoolean {
    pub value: bool,
}

impl MutableBoolean {
    #[inline]
    pub const fn new(value: bool) -> Self {
        Self { value }
    }

    #[inline]
    pub const fn get(&self) -> bool {
        self.value
    }

    #[inline]
    pub fn set(&mut self, value: bool) {
        self.value = value;
    }

    #[inline]
    pub fn set_and_get(&mut self, value: bool) -> bool {
        self.value = value;
        value
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MutableInteger {
    pub value: i32,
}

impl MutableInteger {
    #[inline]
    pub const fn new(value: i32) -> Self {
        Self { value }
    }

    #[inline]
    pub const fn get(&self) -> i32 {
        self.value
    }

    #[inline]
    pub fn set(&mut self, value: i32) {
        self.value = value;
    }

    #[inline]
    pub fn set_and_get(&mut self, value: i32) -> i32 {
        self.value = value;
        value
    }

    #[inline]
    pub fn increment(&mut self) {
        self.value = self.value.wrapping_add(1);
    }

    #[inline]
    pub fn increment_and_get(&mut self) -> i32 {
        self.value = self.value.wrapping_add(1);
        self.value
    }

    #[inline]
    pub fn get_and_increment(&mut self) -> i32 {
        let old = self.value;
        self.value = old.wrapping_add(1);
        old
    }

    #[inline]
    pub fn decrement(&mut self) {
        self.value = self.value.wrapping_sub(1);
    }

    #[inline]
    pub fn decrement_and_get(&mut self) -> i32 {
        self.value = self.value.wrapping_sub(1);
        self.value
    }

    #[inline]
    pub fn get_and_decrement(&mut self) -> i32 {
        let old = self.value;
        self.value = old.wrapping_sub(1);
        old
    }

    #[inline]
    pub fn add_and_get(&mut self, amount: i32) -> i32 {
        self.value = self.value.wrapping_add(amount);
        self.value
    }

    #[inline]
    pub fn get_and_add(&mut self, amount: i32) -> i32 {
        let old = self.value;
        self.value = old.wrapping_add(amount);
        old
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MutableLong {
    pub value: i64,
}

impl MutableLong {
    #[inline]
    pub const fn new(value: i64) -> Self {
        Self { value }
    }

    #[inline]
    pub const fn get(&self) -> i64 {
        self.value
    }

    #[inline]
    pub fn set(&mut self, value: i64) {
        self.value = value;
    }

    #[inline]
    pub fn set_and_get(&mut self, value: i64) -> i64 {
        self.value = value;
        value
    }

    #[inline]
    pub fn increment(&mut self) {
        self.value = self.value.wrapping_add(1);
    }

    #[inline]
    pub fn increment_and_get(&mut self) -> i64 {
        self.value = self.value.wrapping_add(1);
        self.value
    }

    #[inline]
    pub fn get_and_increment(&mut self) -> i64 {
        let old = self.value;
        self.value = old.wrapping_add(1);
        old
    }

    #[inline]
    pub fn decrement(&mut self) {
        self.value = self.value.wrapping_sub(1);
    }

    #[inline]
    pub fn decrement_and_get(&mut self) -> i64 {
        self.value = self.value.wrapping_sub(1);
        self.value
    }

    #[inline]
    pub fn get_and_decrement(&mut self) -> i64 {
        let old = self.value;
        self.value = old.wrapping_sub(1);
        old
    }

    #[inline]
    pub fn add_and_get(&mut self, amount: i64) -> i64 {
        self.value = self.value.wrapping_add(amount);
        self.value
    }

    #[inline]
    pub fn get_and_add(&mut self, amount: i64) -> i64 {
        let old = self.value;
        self.value = old.wrapping_add(amount);
        old
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MutableReference<T> {
    pub ref_val: Option<T>,
}

impl<T> MutableReference<T> {
    #[inline]
    pub const fn new(ref_val: Option<T>) -> Self {
        Self { ref_val }
    }

    #[inline]
    pub fn get(&self) -> Option<&T> {
        self.ref_val.as_ref()
    }

    #[inline]
    pub fn set(&mut self, val: Option<T>) {
        self.ref_val = val;
    }

    #[inline]
    pub fn set_and_get(&mut self, val: Option<T>) -> Option<&T> {
        self.ref_val = val;
        self.ref_val.as_ref()
    }
}
