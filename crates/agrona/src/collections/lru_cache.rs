use alloc::{boxed::Box, format, vec, vec::Vec};
use core::mem::MaybeUninit;

use crate::collections::hashing::DEFAULT_LOAD_FACTOR;
use crate::collections::prim2prim_map::Prim2PrimHashMap;
use crate::collections::{ArrayUtil, PrimitiveInt};
use crate::error::AgronaError;

const NONE: u32 = u32::MAX;

/// Fixed-capacity O(1) true-LRU cache (`IntLruCache` / `LongLruCache`) backed by a flat
/// intrusive doubly-linked list and an open-addressing `Prim2PrimHashMap<K, u32>` index.
///
/// # Example
/// ```
/// use std::cell::RefCell;
/// use std::rc::Rc;
/// use agrona::collections::IntLruCache;
///
/// let evicted = Rc::new(RefCell::new(Vec::new()));
/// let ev = Rc::clone(&evicted);
/// let mut cache = IntLruCache::try_new(2, |k| Some(k * 10), move |v| ev.borrow_mut().push(v)).unwrap();
/// assert_eq!(cache.lookup(1), Some(&10));
/// assert_eq!(cache.lookup(2), Some(&20));
/// assert_eq!(cache.lookup(1), Some(&10)); // promotes key 1
/// assert_eq!(cache.lookup(3), Some(&30)); // evicts LRU key 2
/// assert_eq!(*evicted.borrow(), vec![20]);
/// ```
pub struct PrimLruCache<K: PrimitiveInt, V, Factory, Closer>
where
    Factory: FnMut(K) -> Option<V>,
    Closer: FnMut(V),
{
    capacity: usize,
    len: usize,
    allocated: usize,
    head: u32,
    tail: u32,
    free_head: u32,
    keys: Box<[K]>,
    values: Box<[MaybeUninit<V>]>,
    prev: Box<[u32]>,
    next: Box<[u32]>,
    index: Prim2PrimHashMap<K, u32>,
    factory: Factory,
    closer: Closer,
}

impl<K: PrimitiveInt, V, Factory, Closer> PrimLruCache<K, V, Factory, Closer>
where
    Factory: FnMut(K) -> Option<V>,
    Closer: FnMut(V),
{
    pub fn try_new(capacity: usize, factory: Factory, closer: Closer) -> Result<Self, AgronaError> {
        if capacity == 0 || capacity > ArrayUtil::MAX_CAPACITY {
            return Err(AgronaError::InvalidArgument(format!(
                "capacity={capacity} must be in 1..={}",
                ArrayUtil::MAX_CAPACITY
            )));
        }
        let mut values = Vec::with_capacity(capacity);
        // SAFETY: `MaybeUninit<V>` does not require initialization.
        unsafe { values.set_len(capacity) };

        let map_req = crate::collections::ceil_nonneg_usize(capacity as f64 / DEFAULT_LOAD_FACTOR as f64).max(8) + 1;
        let index = Prim2PrimHashMap::with_capacity(map_req, DEFAULT_LOAD_FACTOR, NONE)?;

        Ok(Self {
            capacity,
            len: 0,
            allocated: 0,
            head: NONE,
            tail: NONE,
            free_head: NONE,
            keys: vec![K::ZERO; capacity].into_boxed_slice(),
            values: values.into_boxed_slice(),
            prev: vec![NONE; capacity].into_boxed_slice(),
            next: vec![NONE; capacity].into_boxed_slice(),
            index,
            factory,
            closer,
        })
    }

    pub fn new(capacity: usize, factory: Factory, closer: Closer) -> Self {
        Self::try_new(capacity, factory, closer).expect("capacity must be > 0")
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    fn move_to_head(&mut self, slot: usize) {
        let s = slot as u32;
        if s == self.head {
            return;
        }
        let p = self.prev[slot];
        let n = self.next[slot];
        if p != NONE {
            self.next[p as usize] = n;
        }
        if n != NONE {
            self.prev[n as usize] = p;
        } else {
            self.tail = p;
        }
        let old_head = self.head;
        self.prev[slot] = NONE;
        self.next[slot] = old_head;
        if old_head != NONE {
            self.prev[old_head as usize] = s;
        } else {
            self.tail = s;
        }
        self.head = s;
    }

    #[inline]
    fn push_head(&mut self, slot: usize) {
        let s = slot as u32;
        let old_head = self.head;
        self.prev[slot] = NONE;
        self.next[slot] = old_head;
        if old_head != NONE {
            self.prev[old_head as usize] = s;
        } else {
            self.tail = s;
        }
        self.head = s;
    }

    /// Looks up `key` in O(1) time, promoting hits to MRU (`head`) or invoking `factory` on miss
    /// and evicting LRU (`tail`) via `closer` when full.
    pub fn lookup(&mut self, key: K) -> Option<&V> {
        let found = self.index.get_or_missing(key);
        if found != NONE {
            let slot = found as usize;
            self.move_to_head(slot);
            // SAFETY: active slot has initialized value.
            return Some(unsafe { self.values[slot].assume_init_ref() });
        }

        let created = (self.factory)(key)?;
        if self.len == self.capacity {
            let evict_slot = self.tail as usize;
            let evict_key = self.keys[evict_slot];
            let p = self.prev[evict_slot];
            if p != NONE {
                self.next[p as usize] = NONE;
                self.tail = p;
            } else {
                self.head = NONE;
                self.tail = NONE;
            }
            self.prev[evict_slot] = self.free_head;
            self.free_head = evict_slot as u32;
            self.len -= 1;
            self.index.remove(evict_key);
            // SAFETY: slot was active and now unlinked before moving out & invoking `closer`.
            let evicted = unsafe { self.values[evict_slot].assume_init_read() };
            (self.closer)(evicted);
        }

        let slot = if self.free_head != NONE {
            let s = self.free_head as usize;
            self.free_head = self.prev[s];
            s
        } else {
            let s = self.allocated;
            self.allocated += 1;
            s
        };

        self.keys[slot] = key;
        self.values[slot].write(created);
        self.push_head(slot);
        self.len += 1;
        self.index.put(key, slot as u32);

        // SAFETY: `slot` was just written.
        Some(unsafe { self.values[slot].assume_init_ref() })
    }

    /// Idempotently closes and clears all cached entries in LRU-to-MRU order (resumable on panic).
    pub fn close(&mut self) {
        while self.tail != NONE {
            let slot = self.tail as usize;
            let key = self.keys[slot];
            let p = self.prev[slot];
            if p != NONE {
                self.next[p as usize] = NONE;
                self.tail = p;
            } else {
                self.head = NONE;
                self.tail = NONE;
            }
            self.prev[slot] = self.free_head;
            self.free_head = slot as u32;
            self.len -= 1;
            self.index.remove(key);
            // SAFETY: slot was unlinked and removed before invoking `closer`.
            let v = unsafe { self.values[slot].assume_init_read() };
            (self.closer)(v);
        }
        self.allocated = 0;
        self.free_head = NONE;
    }
}

impl<K: PrimitiveInt, V, Factory, Closer> Drop for PrimLruCache<K, V, Factory, Closer>
where
    Factory: FnMut(K) -> Option<V>,
    Closer: FnMut(V),
{
    fn drop(&mut self) {
        self.close();
    }
}
