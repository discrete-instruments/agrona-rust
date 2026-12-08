use crate::bit_util::BitUtil;
use crate::collections::PrimitiveInt;
use crate::error::AgronaError;

/// Circular array-backed FIFO queue for primitive integers (`IntArrayQueue` / `LongArrayQueue`).
///
/// Uses monotonic wrapping `head`/`tail` indices so all `capacity` slots are usable without
/// sentinel-value restrictions (any value, including `i32::MIN`, can be stored) and `poll` avoids
/// clearing the slot.
#[derive(Debug, Clone)]
pub struct PrimitiveArrayQueue<T: PrimitiveInt> {
    elements: Box<[T]>,
    head: usize,
    tail: usize,
    mask: usize,
}

impl<T: PrimitiveInt> PrimitiveArrayQueue<T> {
    pub const MIN_CAPACITY: usize = 8;

    #[inline]
    pub fn new() -> Self {
        Self::with_capacity(Self::MIN_CAPACITY).expect("valid min capacity")
    }

    pub fn with_capacity(initial_capacity: usize) -> Result<Self, AgronaError> {
        if initial_capacity < Self::MIN_CAPACITY {
            return Err(AgronaError::InvalidArgument(format!(
                "initial_capacity={initial_capacity} must be >= {}",
                Self::MIN_CAPACITY
            )));
        }
        let capacity = BitUtil::find_next_positive_power_of_two_usize(initial_capacity)
            .filter(|&c| c <= (i32::MAX as usize))
            .ok_or_else(|| {
                AgronaError::InvalidArgument(format!(
                    "initial_capacity={initial_capacity} overflows power-of-two capacity"
                ))
            })?;
        Ok(Self {
            elements: vec![T::ZERO; capacity].into_boxed_slice(),
            head: 0,
            tail: 0,
            mask: capacity - 1,
        })
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.elements.len()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.tail.wrapping_sub(self.head)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.head == self.tail
    }

    #[inline]
    pub fn offer(&mut self, element: T) -> bool {
        if self.len() == self.elements.len() {
            self.increase_capacity();
        }
        let idx = self.tail & self.mask;
        self.elements[idx] = element;
        self.tail = self.tail.wrapping_add(1);
        true
    }

    #[inline]
    pub fn peek(&self) -> Option<T> {
        if self.head == self.tail {
            None
        } else {
            Some(self.elements[self.head & self.mask])
        }
    }

    #[inline]
    pub fn poll(&mut self) -> Option<T> {
        if self.head == self.tail {
            None
        } else {
            let v = self.elements[self.head & self.mask];
            self.head = self.head.wrapping_add(1);
            Some(v)
        }
    }

    #[inline]
    pub fn clear(&mut self) {
        self.head = 0;
        self.tail = 0;
    }

    #[inline]
    pub fn for_each<F: FnMut(T)>(&self, mut consumer: F) {
        let len = self.len();
        for i in 0..len {
            let idx = self.head.wrapping_add(i) & self.mask;
            consumer(self.elements[idx]);
        }
    }

    #[inline]
    pub fn iter(&self) -> ArrayQueueIter<'_, T> {
        ArrayQueueIter {
            queue: self,
            offset: 0,
            len: self.len(),
        }
    }

    #[cold]
    #[inline(never)]
    fn increase_capacity(&mut self) {
        let old_cap = self.elements.len();
        let new_cap = old_cap.checked_shl(1).expect("queue capacity overflow");
        let mut new_elements = vec![T::ZERO; new_cap].into_boxed_slice();
        let head_idx = self.head & self.mask;
        let first_part = old_cap - head_idx;
        new_elements[..first_part].copy_from_slice(&self.elements[head_idx..]);
        if head_idx > 0 {
            new_elements[first_part..old_cap].copy_from_slice(&self.elements[..head_idx]);
        }
        self.elements = new_elements;
        self.head = 0;
        self.tail = old_cap;
        self.mask = new_cap - 1;
    }
}

impl<T: PrimitiveInt> Default for PrimitiveArrayQueue<T> {
    fn default() -> Self {
        Self::new()
    }
}

pub struct ArrayQueueIter<'a, T: PrimitiveInt> {
    queue: &'a PrimitiveArrayQueue<T>,
    offset: usize,
    len: usize,
}

impl<T: PrimitiveInt> Iterator for ArrayQueueIter<'_, T> {
    type Item = T;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.offset >= self.len {
            return None;
        }
        let idx = self.queue.head.wrapping_add(self.offset) & self.queue.mask;
        self.offset += 1;
        Some(self.queue.elements[idx])
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.len - self.offset;
        (rem, Some(rem))
    }
}

impl<T: PrimitiveInt> ExactSizeIterator for ArrayQueueIter<'_, T> {}
