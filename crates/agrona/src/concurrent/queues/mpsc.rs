use alloc::{boxed::Box, format, sync::Arc, vec::Vec};
use core::cell::{Cell, UnsafeCell};
use core::marker::PhantomData;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicU64, AtomicU8, Ordering};

use crate::bit_util::BitUtil;
use crate::concurrent::queues::{queue_is_empty, queue_len, HeadGuard, Pipe, MAX_QUEUE_CAPACITY};
use crate::concurrent::CachePadded;
use crate::error::AgronaError;
use crate::hints::ThreadHints;

struct Slot<T> {
    ready: AtomicU8,
    value: UnsafeCell<MaybeUninit<T>>,
}

/// Lock-free Multi-Producer Single-Consumer bounded array queue with colocated inline `Slot<T>`
/// storage, matching `org.agrona.concurrent.ManyToOneConcurrentArrayQueue`.
pub struct ManyToOneConcurrentArrayQueue<T> {
    tail: CachePadded<AtomicU64>,
    shared_head_cache: CachePadded<AtomicU64>,
    head: CachePadded<AtomicU64>,
    capacity: usize,
    mask: usize,
    slots: Box<[Slot<T>]>,
}

unsafe impl<T: Send> Send for ManyToOneConcurrentArrayQueue<T> {}
unsafe impl<T: Send> Sync for ManyToOneConcurrentArrayQueue<T> {}

impl<T> ManyToOneConcurrentArrayQueue<T> {
    pub fn try_new(requested_capacity: usize) -> Result<Self, AgronaError> {
        let capacity = BitUtil::find_next_positive_power_of_two_usize(requested_capacity.max(1))
            .filter(|&cap| cap <= MAX_QUEUE_CAPACITY)
            .ok_or_else(|| {
                AgronaError::InvalidArgument(format!(
                    "requested_capacity={requested_capacity} overflows"
                ))
            })?;
        let mut vec = Vec::new();
        vec.try_reserve_exact(capacity).map_err(|_| {
            AgronaError::InvalidArgument(format!("unable to allocate queue capacity={capacity}"))
        })?;
        for _ in 0..capacity {
            vec.push(Slot {
                ready: AtomicU8::new(0),
                value: UnsafeCell::new(MaybeUninit::uninit()),
            });
        }
        Ok(Self {
            tail: CachePadded::new(AtomicU64::new(0)),
            shared_head_cache: CachePadded::new(AtomicU64::new(0)),
            head: CachePadded::new(AtomicU64::new(0)),
            capacity,
            mask: capacity - 1,
            slots: vec.into_boxed_slice(),
        })
    }

    pub fn new(requested_capacity: usize) -> Self {
        Self::try_new(requested_capacity).expect("invalid MPSC queue capacity")
    }

    /// Splits into cloneable multi-producer handle (`Send + Sync`) and single-consumer handle
    /// (`Send`).
    pub fn split(self) -> (MpscProducer<T>, MpscConsumer<T>) {
        let arc = Arc::new(self);
        (
            MpscProducer {
                inner: Arc::clone(&arc),
            },
            MpscConsumer {
                inner: arc,
                _not_sync: PhantomData,
            },
        )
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
        queue_is_empty(&self.head, &self.tail)
    }

    #[inline]
    pub fn len(&self) -> usize {
        queue_len(&self.head, &self.tail, self.capacity)
    }

    /// Thread-safe multi-producer enqueue (`&self`).
    #[inline]
    pub fn offer(&self, item: T) -> Result<(), T> {
        let mut head_cache = self.shared_head_cache.load(Ordering::Acquire);
        let cap = self.capacity as u64;
        let mut current_tail = self.tail.load(Ordering::Relaxed);
        loop {
            let offer_limit = head_cache.wrapping_add(cap);
            if (current_tail.wrapping_sub(offer_limit) as i64) >= 0 {
                let current_head = self.head.load(Ordering::Acquire);
                if (current_tail.wrapping_sub(current_head.wrapping_add(cap)) as i64) >= 0 {
                    return Err(item);
                }
                head_cache = current_head;
                self.shared_head_cache
                    .store(current_head, Ordering::Release);
            }
            match self.tail.compare_exchange_weak(
                current_tail,
                current_tail.wrapping_add(1),
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    let idx = (current_tail as usize) & self.mask;
                    // SAFETY: `current_tail` slot is exclusively owned until `ready` is set to 1.
                    let slot = unsafe { self.slots.get_unchecked(idx) };
                    unsafe { (*slot.value.get()).write(item) };
                    slot.ready.store(1, Ordering::Release);
                    return Ok(());
                }
                Err(observed_tail) => {
                    current_tail = observed_tail;
                    ThreadHints::on_spin_wait();
                }
            }
        }
    }

    /// Dequeues the head item from the single consumer thread.
    ///
    /// # Safety
    /// Must only be called from at most one consumer thread concurrently.
    #[inline]
    pub unsafe fn poll_unchecked(&self) -> Option<T> {
        let current_head = self.head.load(Ordering::Relaxed);
        let idx = (current_head as usize) & self.mask;
        // SAFETY: `idx` is masked to `capacity - 1`.
        let slot = self.slots.get_unchecked(idx);
        if slot.ready.load(Ordering::Acquire) == 0 {
            return None;
        }
        let item = (*slot.value.get()).assume_init_read();
        slot.ready.store(0, Ordering::Relaxed);
        self.head
            .store(current_head.wrapping_add(1), Ordering::Release);
        Some(item)
    }

    /// Peeks at the head item from the single consumer thread.
    ///
    /// # Safety
    /// Must only be called from at most one consumer thread concurrently, with no concurrent
    /// `poll_unchecked` or `drain_unchecked`, and no dequeue may occur while the returned `&T`
    /// remains live (nor may `&T` be shared across threads if `T: !Sync`).
    #[inline]
    pub unsafe fn peek_unchecked(&self) -> Option<&T> {
        let current_head = self.head.load(Ordering::Relaxed);
        let idx = (current_head as usize) & self.mask;
        let slot = self.slots.get_unchecked(idx);
        if slot.ready.load(Ordering::Acquire) == 0 {
            return None;
        }
        Some((*slot.value.get()).assume_init_ref())
    }

    #[inline]
    pub fn poll(&mut self) -> Option<T> {
        unsafe { self.poll_unchecked() }
    }

    #[inline]
    pub fn peek(&mut self) -> Option<&T> {
        unsafe { self.peek_unchecked() }
    }

    pub fn clear(&mut self) {
        unsafe { self.drain_unchecked(drop, self.capacity) };
    }

    /// Drains up to `limit` items from the single consumer thread, batching the `head` Release
    /// store and stopping at the first empty or in-progress slot.
    ///
    /// # Safety
    /// Must only be called from at most one consumer thread concurrently, `consumer` must not
    /// re-entrantly invoke consumer methods (`poll_unchecked`, `peek_unchecked`, `drain_unchecked`),
    /// and for `T: !Sync` must not overlap across threads.
    pub unsafe fn drain_unchecked<F: FnMut(T)>(&self, mut consumer: F, limit: usize) -> usize {
        if limit == 0 {
            return 0;
        }
        let initial_head = self.head.load(Ordering::Relaxed);
        let mut guard = HeadGuard {
            head: &self.head,
            initial_head,
            next_head: initial_head,
        };
        let mut count = 0usize;
        while count < limit {
            let idx = (guard.next_head as usize) & self.mask;
            let slot = self.slots.get_unchecked(idx);
            if slot.ready.load(Ordering::Acquire) == 0 {
                break;
            }
            let item = (*slot.value.get()).assume_init_read();
            slot.ready.store(0, Ordering::Relaxed);
            guard.next_head = guard.next_head.wrapping_add(1);
            consumer(item);
            count += 1;
        }
        count
    }
}

impl<T> Drop for ManyToOneConcurrentArrayQueue<T> {
    fn drop(&mut self) {
        let mut head = self.head.load(Ordering::Acquire);
        let tail = self.tail.load(Ordering::Acquire);
        while head != tail {
            let idx = (head as usize) & self.mask;
            // SAFETY: `idx < capacity == slots.len()`, mutable unique `&mut self` access in Drop.
            let slot = unsafe { self.slots.get_unchecked(idx) };
            if slot.ready.load(Ordering::Acquire) != 0 {
                unsafe { (*slot.value.get()).assume_init_drop() };
            }
            head = head.wrapping_add(1);
        }
    }
}

impl<T> Pipe<T> for ManyToOneConcurrentArrayQueue<T> {
    fn added_count(&self) -> u64 {
        ManyToOneConcurrentArrayQueue::added_count(self)
    }

    fn removed_count(&self) -> u64 {
        ManyToOneConcurrentArrayQueue::removed_count(self)
    }

    fn capacity(&self) -> usize {
        self.capacity
    }

    fn len(&self) -> usize {
        ManyToOneConcurrentArrayQueue::len(self)
    }

    fn is_empty(&self) -> bool {
        ManyToOneConcurrentArrayQueue::is_empty(self)
    }

    fn drain<F: FnMut(T)>(&mut self, consumer: F) -> usize {
        unsafe { self.drain_unchecked(consumer, self.capacity) }
    }

    fn drain_limit<F: FnMut(T)>(&mut self, consumer: F, limit: usize) -> usize {
        unsafe { self.drain_unchecked(consumer, limit) }
    }

    fn drain_to(&mut self, target: &mut Vec<T>, limit: usize) -> usize {
        unsafe { self.drain_unchecked(|item| target.push(item), limit) }
    }
}

/// Cloneable thread-safe multi-producer handle for [`ManyToOneConcurrentArrayQueue`].
pub struct MpscProducer<T> {
    inner: Arc<ManyToOneConcurrentArrayQueue<T>>,
}

impl<T> Clone for MpscProducer<T> {
    #[inline]
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<T> MpscProducer<T> {
    #[inline]
    pub fn offer(&self, item: T) -> Result<(), T> {
        self.inner.offer(item)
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
}

/// Single-consumer handle for [`ManyToOneConcurrentArrayQueue`] (`Send`, `!Sync`).
pub struct MpscConsumer<T> {
    inner: Arc<ManyToOneConcurrentArrayQueue<T>>,
    _not_sync: PhantomData<Cell<()>>,
}

impl<T> MpscConsumer<T> {
    #[inline]
    pub fn poll(&mut self) -> Option<T> {
        unsafe { self.inner.poll_unchecked() }
    }

    #[inline]
    pub fn peek(&mut self) -> Option<&T> {
        unsafe { self.inner.peek_unchecked() }
    }

    #[inline]
    pub fn drain<F: FnMut(T)>(&mut self, consumer: F) -> usize {
        unsafe { self.inner.drain_unchecked(consumer, self.inner.capacity) }
    }

    #[inline]
    pub fn drain_limit<F: FnMut(T)>(&mut self, consumer: F, limit: usize) -> usize {
        unsafe { self.inner.drain_unchecked(consumer, limit) }
    }

    #[inline]
    pub fn drain_to(&mut self, target: &mut Vec<T>, limit: usize) -> usize {
        unsafe { self.inner.drain_unchecked(|item| target.push(item), limit) }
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
}
