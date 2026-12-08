use core::cell::{Cell, UnsafeCell};
use core::marker::PhantomData;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use crate::bit_util::BitUtil;
use crate::concurrent::queues::Pipe;
use crate::concurrent::CachePadded;
use crate::error::AgronaError;

struct SpscProducerFields {
    tail: AtomicUsize,
    head_cache: UnsafeCell<usize>,
}

struct SpscConsumerFields {
    head: AtomicUsize,
    tail_cache: UnsafeCell<usize>,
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
            .ok_or_else(|| {
                AgronaError::InvalidArgument(format!(
                    "requested_capacity={requested_capacity} overflows"
                ))
            })?;
        let mut vec = Vec::with_capacity(capacity);
        for _ in 0..capacity {
            vec.push(UnsafeCell::new(MaybeUninit::uninit()));
        }
        Ok(Self {
            producer: CachePadded::new(SpscProducerFields {
                tail: AtomicUsize::new(0),
                head_cache: UnsafeCell::new(0),
            }),
            consumer: CachePadded::new(SpscConsumerFields {
                head: AtomicUsize::new(0),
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
        self.producer.tail.load(Ordering::SeqCst) as u64
    }

    #[inline]
    pub fn removed_count(&self) -> u64 {
        self.consumer.head.load(Ordering::SeqCst) as u64
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        let h = self.consumer.head.load(Ordering::SeqCst);
        let t = self.producer.tail.load(Ordering::SeqCst);
        h >= t
    }

    #[inline]
    pub fn len(&self) -> usize {
        let mut h_before = self.consumer.head.load(Ordering::SeqCst);
        loop {
            let t = self.producer.tail.load(Ordering::SeqCst);
            let h_after = self.consumer.head.load(Ordering::SeqCst);
            if h_before == h_after {
                return t.saturating_sub(h_after).min(self.capacity);
            }
            h_before = h_after;
        }
    }

    /// Enqueues an element from the single producer thread.
    ///
    /// # Safety
    /// Must only be called from at most one producer thread concurrently.
    #[inline]
    pub unsafe fn offer_unchecked(&self, item: T) -> Result<(), T> {
        let current_tail = self.producer.tail.load(Ordering::Relaxed);
        let mut head_cache = *self.producer.head_cache.get();
        if current_tail.wrapping_sub(head_cache) >= self.capacity {
            head_cache = self.consumer.head.load(Ordering::Acquire);
            *self.producer.head_cache.get() = head_cache;
            if current_tail.wrapping_sub(head_cache) >= self.capacity {
                return Err(item);
            }
        }
        let idx = current_tail & self.mask;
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
        if current_head == tail_cache {
            tail_cache = self.producer.tail.load(Ordering::Acquire);
            *self.consumer.tail_cache.get() = tail_cache;
            if current_head == tail_cache {
                return None;
            }
        }
        let idx = current_head & self.mask;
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
    /// Must only be called from at most one consumer thread concurrently.
    #[inline]
    pub unsafe fn peek_unchecked(&self) -> Option<&T> {
        let current_head = self.consumer.head.load(Ordering::Relaxed);
        let mut tail_cache = *self.consumer.tail_cache.get();
        if current_head == tail_cache {
            tail_cache = self.producer.tail.load(Ordering::Acquire);
            *self.consumer.tail_cache.get() = tail_cache;
            if current_head == tail_cache {
                return None;
            }
        }
        let idx = current_head & self.mask;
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
        while self.poll().is_some() {}
    }

    /// Drains up to `limit` items on the single consumer thread.
    ///
    /// # Safety
    /// Must only be called from at most one consumer thread concurrently.
    pub unsafe fn drain_unchecked<F: FnMut(T)>(&self, mut consumer: F, limit: usize) -> usize {
        if limit == 0 {
            return 0;
        }
        let mut current_head = self.consumer.head.load(Ordering::Relaxed);
        let avail = self
            .producer
            .tail
            .load(Ordering::Acquire)
            .wrapping_sub(current_head);
        let count = avail.min(limit);
        for _ in 0..count {
            let idx = current_head & self.mask;
            let item = (*self.buffer.get_unchecked(idx).get()).assume_init_read();
            current_head = current_head.wrapping_add(1);
            // Advance `head` before invoking consumer so a panicking callback doesn't re-deliver.
            self.consumer.head.store(current_head, Ordering::Release);
            consumer(item);
        }
        count
    }
}

impl<T> Drop for OneToOneConcurrentArrayQueue<T> {
    fn drop(&mut self) {
        let mut head = self.consumer.head.load(Ordering::Acquire);
        let tail = self.producer.tail.load(Ordering::Acquire);
        while head != tail {
            let idx = head & self.mask;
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

    fn drain<F: FnMut(T)>(&mut self, consumer: F) -> usize {
        let limit = self
            .producer
            .tail
            .load(Ordering::Acquire)
            .wrapping_sub(self.consumer.head.load(Ordering::Relaxed));
        unsafe { self.drain_unchecked(consumer, limit) }
    }

    fn drain_limit<F: FnMut(T)>(&mut self, consumer: F, limit: usize) -> usize {
        unsafe { self.drain_unchecked(consumer, limit) }
    }

    fn drain_to(&mut self, target: &mut Vec<T>, limit: usize) -> usize {
        unsafe { self.drain_unchecked(|item| target.push(item), limit) }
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
        let limit = self
            .inner
            .producer
            .tail
            .load(Ordering::Acquire)
            .wrapping_sub(self.inner.consumer.head.load(Ordering::Relaxed));
        unsafe { self.inner.drain_unchecked(consumer, limit) }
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
