use alloc::{boxed::Box, format, string::ToString, vec};
use core::mem::MaybeUninit;

use crate::collections::hashing::DEFAULT_LOAD_FACTOR;
use crate::collections::prim2prim_map::Prim2PrimHashMap;
use crate::collections::{alloc_uninit_slice, table_capacity_for, ArrayUtil, PrimitiveInt};
use crate::error::AgronaError;

const NONE: u32 = u32::MAX;

#[derive(Clone, Copy)]
struct LruNode<K: PrimitiveInt> {
    prev: u32,
    next: u32,
    key: K,
}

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
    nodes: Box<[LruNode<K>]>,
    values: Box<[MaybeUninit<V>]>,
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
        let map_cap = table_capacity_for(
            capacity,
            DEFAULT_LOAD_FACTOR,
            Prim2PrimHashMap::<K, u32>::MIN_CAPACITY,
        )
        .ok_or_else(|| AgronaError::InvalidArgument("capacity overflow".to_string()))?;
        let index = Prim2PrimHashMap::with_capacity(map_cap, DEFAULT_LOAD_FACTOR, NONE)?;

        Ok(Self {
            capacity,
            len: 0,
            allocated: 0,
            head: NONE,
            tail: NONE,
            free_head: NONE,
            nodes: vec![
                LruNode {
                    prev: NONE,
                    next: NONE,
                    key: K::ZERO,
                };
                capacity
            ]
            .into_boxed_slice(),
            values: alloc_uninit_slice(capacity),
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
        let p = self.nodes[slot].prev;
        let n = self.nodes[slot].next;
        // Since `s != self.head`, `p` is guaranteed non-NONE.
        self.nodes[p as usize].next = n;
        if n != NONE {
            self.nodes[n as usize].prev = p;
        } else {
            self.tail = p;
        }
        self.push_head(slot);
    }

    #[inline]
    fn push_head(&mut self, slot: usize) {
        let s = slot as u32;
        let old_head = self.head;
        self.nodes[slot].prev = NONE;
        self.nodes[slot].next = old_head;
        if old_head != NONE {
            self.nodes[old_head as usize].prev = s;
        } else {
            self.tail = s;
        }
        self.head = s;
    }

    #[inline]
    fn pop_tail(&mut self) -> Option<V> {
        if self.tail == NONE {
            return None;
        }
        let slot = self.tail as usize;
        let key = self.nodes[slot].key;
        let p = self.nodes[slot].prev;
        if p != NONE {
            self.nodes[p as usize].next = NONE;
            self.tail = p;
        } else {
            self.head = NONE;
            self.tail = NONE;
        }
        self.nodes[slot].prev = self.free_head;
        self.free_head = slot as u32;
        self.len -= 1;
        self.index.remove(key);
        // SAFETY: slot was active and unlinked before moving value out.
        Some(unsafe { self.values[slot].assume_init_read() })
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
            if let Some(evicted) = self.pop_tail() {
                (self.closer)(evicted);
            }
        }

        let slot = if self.free_head != NONE {
            let s = self.free_head as usize;
            self.free_head = self.nodes[s].prev;
            s
        } else {
            let s = self.allocated;
            self.allocated += 1;
            s
        };

        self.nodes[slot].key = key;
        self.values[slot].write(created);
        self.push_head(slot);
        self.len += 1;
        self.index.put(key, slot as u32);

        // SAFETY: `slot` was just written.
        Some(unsafe { self.values[slot].assume_init_ref() })
    }

    /// Idempotently closes and clears all cached entries in LRU-to-MRU order (resumable on panic).
    pub fn close(&mut self) {
        while let Some(v) = self.pop_tail() {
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
        struct DropGuard<'a, K: PrimitiveInt, V, Factory, Closer>(
            &'a mut PrimLruCache<K, V, Factory, Closer>,
        )
        where
            Factory: FnMut(K) -> Option<V>,
            Closer: FnMut(V);

        impl<K: PrimitiveInt, V, Factory, Closer> Drop for DropGuard<'_, K, V, Factory, Closer>
        where
            Factory: FnMut(K) -> Option<V>,
            Closer: FnMut(V),
        {
            fn drop(&mut self) {
                while let Some(v) = self.0.pop_tail() {
                    drop(v);
                }
            }
        }

        let guard = DropGuard(self);
        guard.0.close();
        core::mem::forget(guard);
    }
}
