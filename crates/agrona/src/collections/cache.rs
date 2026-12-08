use alloc::{boxed::Box, format, vec, vec::Vec};
use core::cell::Cell;
use core::fmt;
use core::mem::MaybeUninit;

use crate::collections::{validate_positive_power_of_two, ArrayUtil, PrimitiveInt};
use crate::error::AgronaError;

/// Fixed-capacity set-associative FIFO-within-set cache (`Int2ObjectCache` / `Long2ObjectCache`).
///
/// Optimizations over Java Agrona:
/// - Tracks exact active slot count per set so misses don't scan empty trailing slots and puts
///   perform a single `copy_within` shift on overwrite (`0` copies if already at `set_begin`).
/// - Enforces overflow-checked `num_sets * set_size <= MAX_CAPACITY` for both `i32` and `i64`.
/// - `get(&self)` updates hit/miss stats via `Cell<u64>` without requiring `&mut self`.
pub struct Prim2ObjectCache<K: PrimitiveInt, V, F: FnMut(V)> {
    num_sets: usize,
    set_size: usize,
    set_size_shift: u32,
    mask: usize,
    size: usize,
    keys: Box<[K]>,
    values: Box<[MaybeUninit<V>]>,
    set_counts: Box<[usize]>,
    eviction_consumer: F,
    cache_hits: Cell<u64>,
    cache_misses: Cell<u64>,
    cache_puts: u64,
}

impl<K: PrimitiveInt, V, F: FnMut(V)> Prim2ObjectCache<K, V, F> {
    pub fn new(
        num_sets: usize,
        set_size: usize,
        eviction_consumer: F,
    ) -> Result<Self, AgronaError> {
        validate_positive_power_of_two(num_sets)?;
        validate_positive_power_of_two(set_size)?;
        let capacity = num_sets
            .checked_mul(set_size)
            .filter(|&c| c <= ArrayUtil::MAX_CAPACITY)
            .ok_or_else(|| {
                AgronaError::InvalidArgument(format!(
                    "total capacity ({num_sets} * {set_size}) exceeds MAX_CAPACITY={}",
                    ArrayUtil::MAX_CAPACITY
                ))
            })?;

        let mut values = Vec::with_capacity(capacity);
        unsafe { values.set_len(capacity) };

        Ok(Self {
            num_sets,
            set_size,
            set_size_shift: set_size.trailing_zeros(),
            mask: num_sets - 1,
            size: 0,
            keys: vec![K::ZERO; capacity].into_boxed_slice(),
            values: values.into_boxed_slice(),
            set_counts: vec![0usize; num_sets].into_boxed_slice(),
            eviction_consumer,
            cache_hits: Cell::new(0),
            cache_misses: Cell::new(0),
            cache_puts: 0,
        })
    }

    #[inline]
    pub fn num_sets(&self) -> usize {
        self.num_sets
    }

    #[inline]
    pub fn set_size(&self) -> usize {
        self.set_size
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.keys.len()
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
    pub fn cache_hits(&self) -> u64 {
        self.cache_hits.get()
    }

    #[inline]
    pub fn cache_misses(&self) -> u64 {
        self.cache_misses.get()
    }

    #[inline]
    pub fn cache_puts(&self) -> u64 {
        self.cache_puts
    }

    #[inline]
    pub fn reset_counters(&mut self) {
        self.cache_hits.set(0);
        self.cache_misses.set(0);
        self.cache_puts = 0;
    }

    #[inline]
    fn set_index(&self, key: K) -> usize {
        key.hash_masked(self.mask)
    }

    #[inline]
    pub fn contains_key(&self, key: K) -> bool {
        let set_idx = self.set_index(key);
        let count = self.set_counts[set_idx];
        let set_begin = set_idx << self.set_size_shift;
        self.keys[set_begin..set_begin + count].contains(&key)
    }

    /// Looks up `key` without reordering the set (FIFO-within-set), updating hit/miss stats.
    #[inline]
    pub fn get(&self, key: K) -> Option<&V> {
        let set_idx = self.set_index(key);
        let count = self.set_counts[set_idx];
        let set_begin = set_idx << self.set_size_shift;
        for i in set_begin..set_begin + count {
            if self.keys[i] == key {
                self.cache_hits.set(self.cache_hits.get().wrapping_add(1));
                return Some(unsafe { self.values[i].assume_init_ref() });
            }
        }
        self.cache_misses.set(self.cache_misses.get().wrapping_add(1));
        None
    }

    #[inline]
    pub fn get_mut(&mut self, key: K) -> Option<&mut V> {
        let set_idx = self.set_index(key);
        let count = self.set_counts[set_idx];
        let set_begin = set_idx << self.set_size_shift;
        for i in set_begin..set_begin + count {
            if self.keys[i] == key {
                self.cache_hits.set(self.cache_hits.get().wrapping_add(1));
                return Some(unsafe { self.values[i].assume_init_mut() });
            }
        }
        self.cache_misses.set(self.cache_misses.get().wrapping_add(1));
        None
    }

    /// Inserts `(key, value)` at the head of its set, firing `eviction_consumer` for any evicted
    /// or replaced value (single-shift optimization).
    pub fn put(&mut self, key: K, value: V) {
        self.cache_puts = self.cache_puts.wrapping_add(1);
        let set_idx = self.set_index(key);
        let count = self.set_counts[set_idx];
        let set_begin = set_idx << self.set_size_shift;

        for i in set_begin..set_begin + count {
            if self.keys[i] == key {
                let evicted = unsafe { self.values[i].assume_init_read() };
                if i > set_begin {
                    let shift_len = i - set_begin;
                    self.keys.copy_within(set_begin..i, set_begin + 1);
                    unsafe {
                        core::ptr::copy(
                            self.values.as_ptr().add(set_begin),
                            self.values.as_mut_ptr().add(set_begin + 1),
                            shift_len,
                        );
                    }
                }
                self.keys[set_begin] = key;
                self.values[set_begin].write(value);
                (self.eviction_consumer)(evicted);
                return;
            }
        }

        let evicted = if count == self.set_size {
            let last = set_begin + self.set_size - 1;
            let ev = unsafe { self.values[last].assume_init_read() };
            let shift_len = self.set_size - 1;
            if shift_len > 0 {
                self.keys.copy_within(set_begin..last, set_begin + 1);
                unsafe {
                    core::ptr::copy(
                        self.values.as_ptr().add(set_begin),
                        self.values.as_mut_ptr().add(set_begin + 1),
                        shift_len,
                    );
                }
            }
            Some(ev)
        } else {
            if count > 0 {
                self.keys
                    .copy_within(set_begin..set_begin + count, set_begin + 1);
                unsafe {
                    core::ptr::copy(
                        self.values.as_ptr().add(set_begin),
                        self.values.as_mut_ptr().add(set_begin + 1),
                        count,
                    );
                }
            }
            self.set_counts[set_idx] = count + 1;
            self.size += 1;
            None
        };

        self.keys[set_begin] = key;
        self.values[set_begin].write(value);

        if let Some(ev) = evicted {
            (self.eviction_consumer)(ev);
        }
    }

    pub fn remove(&mut self, key: K) -> bool {
        let set_idx = self.set_index(key);
        let count = self.set_counts[set_idx];
        let set_begin = set_idx << self.set_size_shift;
        let set_active_end = set_begin + count;

        for i in set_begin..set_active_end {
            if self.keys[i] == key {
                let removed = unsafe { self.values[i].assume_init_read() };
                let tail_len = set_active_end - (i + 1);
                if tail_len > 0 {
                    self.keys.copy_within(i + 1..set_active_end, i);
                    unsafe {
                        core::ptr::copy(
                            self.values.as_ptr().add(i + 1),
                            self.values.as_mut_ptr().add(i),
                            tail_len,
                        );
                    }
                }
                self.set_counts[set_idx] = count - 1;
                self.size -= 1;
                (self.eviction_consumer)(removed);
                return true;
            }
        }
        false
    }

    /// Clears all entries, invoking `eviction_consumer` on each (resumable if callback panics).
    pub fn clear(&mut self) {
        if self.size == 0 {
            return;
        }
        for set_idx in 0..self.num_sets {
            let set_begin = set_idx << self.set_size_shift;
            while self.set_counts[set_idx] > 0 {
                let count = self.set_counts[set_idx];
                let idx = set_begin + count - 1;
                let v = unsafe { self.values[idx].assume_init_read() };
                self.set_counts[set_idx] = count - 1;
                self.size -= 1;
                (self.eviction_consumer)(v);
            }
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = (K, &V)> + '_ {
        (0..self.num_sets).flat_map(move |set_idx| {
            let set_begin = set_idx << self.set_size_shift;
            let count = self.set_counts[set_idx];
            (set_begin..set_begin + count).map(move |i| {
                (self.keys[i], unsafe { self.values[i].assume_init_ref() })
            })
        })
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = (K, &mut V)> + '_ {
        let keys = &self.keys;
        let counts = &self.set_counts;
        let shift = self.set_size_shift;
        self.values.chunks_mut(self.set_size).enumerate().flat_map(move |(set_idx, chunk)| {
            let set_begin = set_idx << shift;
            let count = counts[set_idx];
            chunk[..count].iter_mut().enumerate().map(move |(offset, slot)| {
                (keys[set_begin + offset], unsafe { slot.assume_init_mut() })
            })
        })
    }
}

impl<K: PrimitiveInt + fmt::Debug, V: fmt::Debug, F: FnMut(V)> fmt::Debug
    for Prim2ObjectCache<K, V, F>
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

impl<K: PrimitiveInt, V, F: FnMut(V)> Drop for Prim2ObjectCache<K, V, F> {
    fn drop(&mut self) {
        self.clear();
    }
}
