use alloc::{boxed::Box, format, vec::Vec};
use core::cell::UnsafeCell;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::bit_util::BitUtil;
use crate::concurrent::queues::Pipe;
use crate::concurrent::CachePadded;
use crate::error::AgronaError;
use crate::hints::ThreadHints;

struct Slot<T> {
    sequence: AtomicU64,
    value: UnsafeCell<MaybeUninit<T>>,
}

/// Vyukov bounded lock-free Multi-Producer Multi-Consumer queue with inline `MaybeUninit<T>`
/// slots and strided permutation for `capacity >= 16` to eliminate false sharing, matching
/// `org.agrona.concurrent.ManyToManyConcurrentArrayQueue`.
pub struct ManyToManyConcurrentArrayQueue<T> {
    tail: CachePadded<AtomicU64>,
    head: CachePadded<AtomicU64>,
    capacity: usize,
    mask: usize,
    stride_shift: u32,
    upper_shift: u32,
    stride_mask: usize,
    slots: Box<[Slot<T>]>,
}

unsafe impl<T: Send> Send for ManyToManyConcurrentArrayQueue<T> {}
unsafe impl<T: Send> Sync for ManyToManyConcurrentArrayQueue<T> {}

impl<T> ManyToManyConcurrentArrayQueue<T> {
    pub fn try_new(requested_capacity: usize) -> Result<Self, AgronaError> {
        if requested_capacity < 2 {
            return Err(AgronaError::InvalidArgument(format!(
                "requested_capacity must be >= 2: requested_capacity={requested_capacity}"
            )));
        }
        let capacity = BitUtil::find_next_positive_power_of_two_usize(requested_capacity)
            .ok_or_else(|| {
                AgronaError::InvalidArgument(format!(
                    "requested_capacity={requested_capacity} overflows"
                ))
            })?;
        let bits = capacity.trailing_zeros();
        let stride_shift = if capacity >= 16 { (bits / 2).min(3) } else { 0 };
        let upper_shift = bits - stride_shift;
        let stride_mask = (1usize << stride_shift) - 1;
        let mask = capacity - 1;

        let mut vec = Vec::with_capacity(capacity);
        for _ in 0..capacity {
            vec.push(Slot {
                sequence: AtomicU64::new(0),
                value: UnsafeCell::new(MaybeUninit::uninit()),
            });
        }
        for i in 0..capacity {
            let idx = if stride_shift == 0 {
                i
            } else {
                ((i & stride_mask) << upper_shift) | ((i & mask) >> stride_shift)
            };
            vec[idx].sequence = AtomicU64::new(i as u64);
        }
        Ok(Self {
            tail: CachePadded::new(AtomicU64::new(0)),
            head: CachePadded::new(AtomicU64::new(0)),
            capacity,
            mask,
            stride_shift,
            upper_shift,
            stride_mask,
            slots: vec.into_boxed_slice(),
        })
    }

    #[inline(always)]
    fn slot_index(&self, seq: u64) -> usize {
        let i = (seq as usize) & self.mask;
        if self.stride_shift == 0 {
            i
        } else {
            ((i & self.stride_mask) << self.upper_shift) | (i >> self.stride_shift)
        }
    }

    pub fn new(requested_capacity: usize) -> Self {
        Self::try_new(requested_capacity).expect("invalid MPMC queue capacity")
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    #[inline]
    pub fn added_count(&self) -> u64 {
        self.tail.load(Ordering::Acquire)
    }

    #[inline]
    pub fn removed_count(&self) -> u64 {
        self.head.load(Ordering::Acquire)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        let h = self.head.load(Ordering::Acquire);
        let t = self.tail.load(Ordering::Acquire);
        h >= t
    }

    #[inline]
    pub fn len(&self) -> usize {
        let mut h_before = self.head.load(Ordering::Acquire);
        loop {
            let t = self.tail.load(Ordering::Acquire);
            let h_after = self.head.load(Ordering::Acquire);
            if h_before == h_after {
                return (t.saturating_sub(h_after) as usize).min(self.capacity);
            }
            h_before = h_after;
        }
    }

    /// Thread-safe multi-producer enqueue (`&self`).
    #[inline]
    pub fn offer(&self, item: T) -> Result<(), T> {
        let mut current_tail = self.tail.load(Ordering::Relaxed);
        loop {
            // SAFETY: `slot_index` maps into `0..capacity == slots.len()`.
            let slot = unsafe { self.slots.get_unchecked(self.slot_index(current_tail)) };
            let seq = slot.sequence.load(Ordering::Acquire);

            if seq < current_tail {
                return Err(item);
            }

            if seq == current_tail {
                match self.tail.compare_exchange_weak(
                    current_tail,
                    current_tail + 1,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => {
                        // SAFETY: exclusive access to `slot` until `sequence` advances.
                        unsafe { (*slot.value.get()).write(item) };
                        slot.sequence.store(current_tail + 1, Ordering::Release);
                        return Ok(());
                    }
                    Err(observed) => {
                        current_tail = observed;
                    }
                }
            } else {
                current_tail = self.tail.load(Ordering::Relaxed);
            }

            ThreadHints::on_spin_wait();
        }
    }

    /// Thread-safe multi-consumer dequeue (`&self`).
    #[inline]
    pub fn poll(&self) -> Option<T> {
        let mut current_head = self.head.load(Ordering::Relaxed);
        loop {
            let attempted_head = current_head + 1;
            // SAFETY: `slot_index` maps into `0..capacity == slots.len()`.
            let slot = unsafe { self.slots.get_unchecked(self.slot_index(current_head)) };
            let seq = slot.sequence.load(Ordering::Acquire);

            if seq < attempted_head {
                return None;
            }

            if seq == attempted_head {
                match self.head.compare_exchange_weak(
                    current_head,
                    attempted_head,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => {
                        let item = unsafe { (*slot.value.get()).assume_init_read() };
                        slot.sequence
                            .store(attempted_head + self.mask as u64, Ordering::Release);
                        return Some(item);
                    }
                    Err(observed) => {
                        current_head = observed;
                    }
                }
            } else {
                current_head = self.head.load(Ordering::Relaxed);
            }

            ThreadHints::on_spin_wait();
        }
    }

    #[inline]
    pub fn peek(&mut self) -> Option<&T> {
        let current_head = self.head.load(Ordering::Relaxed);
        let attempted_head = current_head + 1;
        let slot = unsafe { self.slots.get_unchecked(self.slot_index(current_head)) };
        if slot.sequence.load(Ordering::Acquire) < attempted_head {
            None
        } else {
            Some(unsafe { (*slot.value.get()).assume_init_ref() })
        }
    }

    #[inline]
    pub fn drain_shared<F: FnMut(T)>(&self, mut consumer: F, limit: usize) -> usize {
        let mut count = 0usize;
        while count < limit {
            match self.poll() {
                Some(item) => {
                    consumer(item);
                    count += 1;
                }
                None => break,
            }
        }
        count
    }

    #[inline]
    pub fn drain_all_shared<F: FnMut(T)>(&self, mut consumer: F) -> usize {
        let mut count = 0usize;
        while let Some(item) = self.poll() {
            consumer(item);
            count += 1;
        }
        count
    }

    #[inline]
    pub fn drain_to_shared(&self, target: &mut Vec<T>, limit: usize) -> usize {
        self.drain_shared(|item| target.push(item), limit)
    }

    #[inline]
    pub fn clear_shared(&self) -> usize {
        self.drain_all_shared(drop)
    }

    pub fn clear(&mut self) {
        self.clear_shared();
    }
}

impl<T> Drop for ManyToManyConcurrentArrayQueue<T> {
    fn drop(&mut self) {
        let mut head = self.head.load(Ordering::Acquire);
        let tail = self.tail.load(Ordering::Acquire);
        while head < tail {
            let slot = &self.slots[self.slot_index(head)];
            if slot.sequence.load(Ordering::Acquire) == head + 1 {
                unsafe { (*slot.value.get()).assume_init_drop() };
            }
            head += 1;
        }
    }
}

impl<T> Pipe<T> for ManyToManyConcurrentArrayQueue<T> {
    fn added_count(&self) -> u64 {
        ManyToManyConcurrentArrayQueue::added_count(self)
    }

    fn removed_count(&self) -> u64 {
        ManyToManyConcurrentArrayQueue::removed_count(self)
    }

    fn capacity(&self) -> usize {
        self.capacity
    }

    fn len(&self) -> usize {
        ManyToManyConcurrentArrayQueue::len(self)
    }

    fn drain<F: FnMut(T)>(&mut self, consumer: F) -> usize {
        let limit = self.len();
        self.drain_shared(consumer, limit)
    }

    fn drain_limit<F: FnMut(T)>(&mut self, consumer: F, limit: usize) -> usize {
        self.drain_shared(consumer, limit)
    }

    fn drain_to(&mut self, target: &mut Vec<T>, limit: usize) -> usize {
        self.drain_shared(|item| target.push(item), limit)
    }
}
