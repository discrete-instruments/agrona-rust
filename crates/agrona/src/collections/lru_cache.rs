use core::mem::MaybeUninit;

use crate::collections::PrimitiveInt;
use crate::error::AgronaError;

/// Fixed-capacity true-LRU cache (`IntLruCache` / `LongLruCache`) storing keys and inline values
/// ordered from MRU (`0`) to LRU (`len - 1`).
pub struct PrimLruCache<K: PrimitiveInt, V, Factory, Closer>
where
    Factory: FnMut(K) -> Option<V>,
    Closer: FnMut(V),
{
    capacity: usize,
    len: usize,
    keys: Box<[K]>,
    values: Box<[MaybeUninit<V>]>,
    factory: Factory,
    closer: Closer,
}

impl<K: PrimitiveInt, V, Factory, Closer> PrimLruCache<K, V, Factory, Closer>
where
    Factory: FnMut(K) -> Option<V>,
    Closer: FnMut(V),
{
    pub fn try_new(capacity: usize, factory: Factory, closer: Closer) -> Result<Self, AgronaError> {
        if capacity == 0 {
            return Err(AgronaError::InvalidArgument(
                "capacity must be > 0".to_string(),
            ));
        }
        let mut values = Vec::with_capacity(capacity);
        unsafe { values.set_len(capacity) };

        Ok(Self {
            capacity,
            len: 0,
            keys: vec![K::ZERO; capacity].into_boxed_slice(),
            values: values.into_boxed_slice(),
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

    /// Looks up `key`, promoting hits to MRU (`index 0`) or invoking `factory` on miss and
    /// evicting LRU (`len - 1`) via `closer` when full.
    pub fn lookup(&mut self, key: K) -> Option<&V> {
        for i in 0..self.len {
            if self.keys[i] == key {
                if i > 0 {
                    let v = unsafe { self.values[i].assume_init_read() };
                    self.keys.copy_within(0..i, 1);
                    unsafe {
                        core::ptr::copy(
                            self.values.as_ptr(),
                            self.values.as_mut_ptr().add(1),
                            i,
                        );
                    }
                    self.keys[0] = key;
                    self.values[0].write(v);
                }
                return Some(unsafe { self.values[0].assume_init_ref() });
            }
        }

        let created = (self.factory)(key)?;
        if self.len == self.capacity {
            let last = self.len - 1;
            let evicted = unsafe { self.values[last].assume_init_read() };
            self.len -= 1;
            (self.closer)(evicted);
        }

        let shift_len = self.len;
        if shift_len > 0 {
            self.keys.copy_within(0..shift_len, 1);
            unsafe {
                core::ptr::copy(
                    self.values.as_ptr(),
                    self.values.as_mut_ptr().add(1),
                    shift_len,
                );
            }
        }
        self.keys[0] = key;
        self.values[0].write(created);
        self.len += 1;

        Some(unsafe { self.values[0].assume_init_ref() })
    }

    /// Idempotently closes and clears all cached entries.
    pub fn close(&mut self) {
        while self.len > 0 {
            let idx = self.len - 1;
            let v = unsafe { self.values[idx].assume_init_read() };
            self.len = idx;
            (self.closer)(v);
        }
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
