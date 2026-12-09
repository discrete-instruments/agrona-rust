use alloc::{boxed::Box, format, sync::Arc, vec::Vec};
use core::cell::{Cell, UnsafeCell};
use core::marker::PhantomData;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::bit_util::BitUtil;
use crate::concurrent::queues::{queue_is_empty, queue_len, HeadGuard, Pipe, MAX_QUEUE_CAPACITY};
use crate::concurrent::CachePadded;
use crate::error::AgronaError;

struct SpscProducerFields {
    tail: AtomicU64,
    head_cache: UnsafeCell<u64>,
}

struct SpscConsumerFields {
    head: AtomicU64,
    tail_cache: UnsafeCell<u64>,
}

/// Lock-free Single-Producer Single-Consumer bounded array queue with inline `MaybeUninit<T>`
/// storage and cache-line padded indices, matching `org.agrona.concurrent.OneToOneConcurrentArrayQueue`.
pub struct OneToOneConcurrentArrayQueue<T> {
    producer: CachePadded<SpscProducerFields>,
    consumer: CachePadded<SpscConsumerFields>,
    capacity: usize,
    mask: usize,
    buffer: Box<[UnsafeCell<MaybeUninit<T>>]>,
}

unsafe impl<T: Send> Send for OneToOneConcurrentArrayQueue<T> {}
unsafe impl<T: Send> Sync for OneToOneConcurrentArrayQueue<T> {}

impl<T> OneToOneConcurrentArrayQueue<T> {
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
            vec.push(UnsafeCell::new(MaybeUninit::uninit()));
        }
        Ok(Self {
            producer: CachePadded::new(SpscProducerFields {
                tail: AtomicU64::new(0),
                head_cache: UnsafeCell::new(0),
            }),
            consumer: CachePadded::new(SpscConsumerFields {
                head: AtomicU64::new(0),
                tail_cache: UnsafeCell::new(0),
            }),
            capacity,
            mask: capacity - 1,
            buffer: vec.into_boxed_slice(),
        })
    }

    pub fn new(requested_capacity: usize) -> Self {
        Self::try_new(requested_capacity).expect("invalid SPSC queue capacity")
    }

    /// Splits into compile-time enforced single-producer and single-consumer handles.
    pub fn split(self) -> (SpscProducer<T>, SpscConsumer<T>) {
        let arc = Arc::new(self);
        (
            SpscProducer {
                inner: Arc::clone(&arc),
                _not_sync: PhantomData,
            },
            SpscConsumer {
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
        self.producer.tail.load(Ordering::Acquire)
    }

    #[inline]
    pub fn removed_count(&self) -> u64 {
        self.consumer.head.load(Ordering::Acquire)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        queue_is_empty(&self.consumer.head, &self.producer.tail)
    }

    #[inline]
    pub fn len(&self) -> usize {
        queue_len(&self.consumer.head, &self.producer.tail, self.capacity)
    }

    /// Enqueues an element from the single producer thread.
    ///
    /// # Safety
    /// Must only be called from at most one producer thread concurrently.
    #[inline]
    pub unsafe fn offer_unchecked(&self, item: T) -> Result<(), T> {
        let current_tail = self.producer.tail.load(Ordering::Relaxed);
        let mut head_cache = *self.producer.head_cache.get();
        let offer_limit = head_cache.wrapping_add(self.capacity as u64);
        if (offer_limit.wrapping_sub(current_tail) as i64) <= 0 {
            head_cache = self.consumer.head.load(Ordering::Acquire);
            *self.producer.head_cache.get() = head_cache;
            let new_limit = head_cache.wrapping_add(self.capacity as u64);
            if (new_limit.wrapping_sub(current_tail) as i64) <= 0 {
                return Err(item);
            }
        }
        let idx = (current_tail as usize) & self.mask;
        // SAFETY: `idx` is masked to `capacity - 1` which equals `buffer.len() - 1`.
        (*self.buffer.get_unchecked(idx).get()).write(item);
        self.producer
            .tail
            .store(current_tail.wrapping_add(1), Ordering::Release);
        Ok(())
    }

    /// Dequeues an element from the single consumer thread.
    ///
    /// # Safety
    /// Must only be called from at most one consumer thread concurrently.
    #[inline]
    pub unsafe fn poll_unchecked(&self) -> Option<T> {
        let current_head = self.consumer.head.load(Ordering::Relaxed);
        let mut tail_cache = *self.consumer.tail_cache.get();
        if (tail_cache.wrapping_sub(current_head) as i64) <= 0 {
            tail_cache = self.producer.tail.load(Ordering::Acquire);
            *self.consumer.tail_cache.get() = tail_cache;
            if (tail_cache.wrapping_sub(current_head) as i64) <= 0 {
                return None;
            }
        }
        let idx = (current_head as usize) & self.mask;
        // SAFETY: `idx` is masked to `capacity - 1` which equals `buffer.len() - 1`.
        let item = (*self.buffer.get_unchecked(idx).get()).assume_init_read();
        self.consumer
            .head
            .store(current_head.wrapping_add(1), Ordering::Release);
        Some(item)
    }

    /// Peeks at the head element from the single consumer thread.
    ///
    /// # Safety
    /// Must only be called from at most one consumer thread concurrently, with no concurrent
    /// `poll_unchecked`, `drain_unchecked`, or `drain_to_unchecked`, and no dequeue may occur
    /// while the returned `&T` reference remains live (nor may `&T` be shared across threads if
    /// `T: !Sync`).
    #[inline]
    pub unsafe fn peek_unchecked(&self) -> Option<&T> {
        let current_head = self.consumer.head.load(Ordering::Relaxed);
        let mut tail_cache = *self.consumer.tail_cache.get();
        if (tail_cache.wrapping_sub(current_head) as i64) <= 0 {
            tail_cache = self.producer.tail.load(Ordering::Acquire);
            *self.consumer.tail_cache.get() = tail_cache;
            if (tail_cache.wrapping_sub(current_head) as i64) <= 0 {
                return None;
            }
        }
        let idx = (current_head as usize) & self.mask;
        // SAFETY: `idx` is masked to `capacity - 1` which equals `buffer.len() - 1`.
        Some((*self.buffer.get_unchecked(idx).get()).assume_init_ref())
    }

    #[inline]
    pub fn offer(&mut self, item: T) -> Result<(), T> {
        unsafe { self.offer_unchecked(item) }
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

    /// Drains up to `limit` items on the single consumer thread with batched `head` Release.
    ///
    /// # Safety
    /// Must only be called from at most one consumer thread concurrently, `consumer` must not
    /// re-entrantly invoke consumer methods (`poll_unchecked`, `peek_unchecked`, `drain_*`), and
    /// for `T: !Sync` must not overlap across threads.
    pub unsafe fn drain_unchecked<F: FnMut(T)>(&self, mut consumer: F, limit: usize) -> usize {
        if limit == 0 {
            return 0;
        }
        let initial_head = self.consumer.head.load(Ordering::Relaxed);
        let tail = self.producer.tail.load(Ordering::Acquire);
        *self.consumer.tail_cache.get() = tail;
        let avail = ((tail.wrapping_sub(initial_head) as i64).max(0) as usize).min(self.capacity);
        let count = avail.min(limit);
        if count == 0 {
            return 0;
        }

        let mut guard = HeadGuard {
            head: &self.consumer.head,
            initial_head,
            next_head: initial_head,
        };
        for _ in 0..count {
            let idx = (guard.next_head as usize) & self.mask;
            let item = (*self.buffer.get_unchecked(idx).get()).assume_init_read();
            guard.next_head = guard.next_head.wrapping_add(1);
            consumer(item);
        }
        count
    }

    /// Bulk-drains up to `limit` items into `target` with a single `head` Release store.
    ///
    /// # Safety
    /// Must only be called from at most one consumer thread concurrently.
    pub unsafe fn drain_to_unchecked(&self, target: &mut Vec<T>, limit: usize) -> usize {
        if limit == 0 {
            return 0;
        }
        let initial_head = self.consumer.head.load(Ordering::Relaxed);
        let tail = self.producer.tail.load(Ordering::Acquire);
        *self.consumer.tail_cache.get() = tail;
        let avail = ((tail.wrapping_sub(initial_head) as i64).max(0) as usize).min(self.capacity);
        let count = avail.min(limit);
        if count == 0 {
            return 0;
        }
        target.reserve(count);
        for step in 0..count {
            let idx = (initial_head.wrapping_add(step as u64) as usize) & self.mask;
            target.push((*self.buffer.get_unchecked(idx).get()).assume_init_read());
        }
        self.consumer
            .head
            .store(initial_head.wrapping_add(count as u64), Ordering::Release);
        count
    }
}

impl<T> Drop for OneToOneConcurrentArrayQueue<T> {
    fn drop(&mut self) {
        let mut head = self.consumer.head.load(Ordering::Acquire);
        let tail = self.producer.tail.load(Ordering::Acquire);
        while head != tail {
            let idx = (head as usize) & self.mask;
            unsafe {
                (*self.buffer.get_unchecked(idx).get()).assume_init_drop();
            }
            head = head.wrapping_add(1);
        }
    }
}

impl<T> Pipe<T> for OneToOneConcurrentArrayQueue<T> {
    fn added_count(&self) -> u64 {
        OneToOneConcurrentArrayQueue::added_count(self)
    }

    fn removed_count(&self) -> u64 {
        OneToOneConcurrentArrayQueue::removed_count(self)
    }

    fn capacity(&self) -> usize {
        self.capacity
    }

    fn len(&self) -> usize {
        OneToOneConcurrentArrayQueue::len(self)
    }

    fn is_empty(&self) -> bool {
        OneToOneConcurrentArrayQueue::is_empty(self)
    }

    fn drain<F: FnMut(T)>(&mut self, consumer: F) -> usize {
        unsafe { self.drain_unchecked(consumer, self.capacity) }
    }

    fn drain_limit<F: FnMut(T)>(&mut self, consumer: F, limit: usize) -> usize {
        unsafe { self.drain_unchecked(consumer, limit) }
    }

    fn drain_to(&mut self, target: &mut Vec<T>, limit: usize) -> usize {
        unsafe { self.drain_to_unchecked(target, limit) }
    }
}

/// Single-producer handle for [`OneToOneConcurrentArrayQueue`] (`Send`, `!Sync`).
pub struct SpscProducer<T> {
    inner: Arc<OneToOneConcurrentArrayQueue<T>>,
    _not_sync: PhantomData<Cell<()>>,
}

impl<T> SpscProducer<T> {
    #[inline]
    pub fn offer(&mut self, item: T) -> Result<(), T> {
        unsafe { self.inner.offer_unchecked(item) }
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

/// Single-consumer handle for [`OneToOneConcurrentArrayQueue`] (`Send`, `!Sync`).
pub struct SpscConsumer<T> {
    inner: Arc<OneToOneConcurrentArrayQueue<T>>,
    _not_sync: PhantomData<Cell<()>>,
}

impl<T> SpscConsumer<T> {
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
        unsafe { self.inner.drain_to_unchecked(target, limit) }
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
