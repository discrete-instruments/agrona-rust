use core::cell::{Cell, UnsafeCell};
use core::marker::PhantomData;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::Arc;

use crate::bit_util::BitUtil;
use crate::concurrent::queues::Pipe;
use crate::concurrent::CachePadded;
use crate::error::AgronaError;

/// Lock-free Multi-Producer Single-Consumer bounded array queue with inline `MaybeUninit<T>`
/// slots, matching `org.agrona.concurrent.ManyToOneConcurrentArrayQueue`.
pub struct ManyToOneConcurrentArrayQueue<T> {
    tail: CachePadded<AtomicUsize>,
    shared_head_cache: CachePadded<AtomicUsize>,
    head: CachePadded<AtomicUsize>,
    capacity: usize,
    mask: usize,
    ready: Box<[AtomicU8]>,
    buffer: Box<[UnsafeCell<MaybeUninit<T>>]>,
}

unsafe impl<T: Send> Send for ManyToOneConcurrentArrayQueue<T> {}
unsafe impl<T: Send> Sync for ManyToOneConcurrentArrayQueue<T> {}

impl<T> ManyToOneConcurrentArrayQueue<T> {
    pub fn try_new(requested_capacity: usize) -> Result<Self, AgronaError> {
        let capacity = BitUtil::find_next_positive_power_of_two_usize(requested_capacity.max(1))
            .ok_or_else(|| {
                AgronaError::InvalidArgument(format!(
                    "requested_capacity={requested_capacity} overflows"
                ))
            })?;
        let mut ready_vec = Vec::with_capacity(capacity);
        let mut val_vec = Vec::with_capacity(capacity);
        for _ in 0..capacity {
            ready_vec.push(AtomicU8::new(0));
            val_vec.push(UnsafeCell::new(MaybeUninit::uninit()));
        }
        Ok(Self {
            tail: CachePadded::new(AtomicUsize::new(0)),
            shared_head_cache: CachePadded::new(AtomicUsize::new(0)),
            head: CachePadded::new(AtomicUsize::new(0)),
            capacity,
            mask: capacity - 1,
            ready: ready_vec.into_boxed_slice(),
            buffer: val_vec.into_boxed_slice(),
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
        self.tail.load(Ordering::SeqCst) as u64
    }

    #[inline]
    pub fn removed_count(&self) -> u64 {
        self.head.load(Ordering::SeqCst) as u64
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        let h = self.head.load(Ordering::SeqCst);
        let t = self.tail.load(Ordering::SeqCst);
        h >= t
    }

    #[inline]
    pub fn len(&self) -> usize {
        let mut h_before = self.head.load(Ordering::SeqCst);
        loop {
            let t = self.tail.load(Ordering::SeqCst);
            let h_after = self.head.load(Ordering::SeqCst);
            if h_before == h_after {
                return t.saturating_sub(h_after).min(self.capacity);
            }
            h_before = h_after;
        }
    }

    /// Thread-safe multi-producer enqueue (`&self`).
    #[inline]
    pub fn offer(&self, item: T) -> Result<(), T> {
        let mut head_cache = self.shared_head_cache.load(Ordering::Acquire);
        loop {
            let current_tail = self.tail.load(Ordering::Relaxed);
            if current_tail.wrapping_sub(head_cache) >= self.capacity {
                let current_head = self.head.load(Ordering::Acquire);
                if current_tail.wrapping_sub(current_head) >= self.capacity {
                    return Err(item);
                }
                head_cache = current_head;
                self.shared_head_cache.store(current_head, Ordering::Release);
            }
            if self
                .tail
                .compare_exchange_weak(
                    current_tail,
                    current_tail.wrapping_add(1),
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                )
                .is_ok()
            {
                let idx = current_tail & self.mask;
                // SAFETY: `current_tail` slot is exclusively owned until `ready` is set to 1, and
                // `idx` is masked to `capacity - 1`.
                unsafe {
                    (*self.buffer.get_unchecked(idx).get()).write(item);
                    self.ready.get_unchecked(idx).store(1, Ordering::Release);
                }
                return Ok(());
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
        let idx = current_head & self.mask;
        // SAFETY: `idx` is masked to `capacity - 1`.
        if self.ready.get_unchecked(idx).load(Ordering::Acquire) == 0 {
            return None;
        }
        let item = (*self.buffer.get_unchecked(idx).get()).assume_init_read();
        self.ready.get_unchecked(idx).store(0, Ordering::Relaxed);
        self.head
            .store(current_head.wrapping_add(1), Ordering::Release);
        Some(item)
    }

    /// Peeks at the head item from the single consumer thread.
    ///
    /// # Safety
    /// Must only be called from at most one consumer thread concurrently.
    #[inline]
    pub unsafe fn peek_unchecked(&self) -> Option<&T> {
        let current_head = self.head.load(Ordering::Relaxed);
        let idx = current_head & self.mask;
        if self.ready.get_unchecked(idx).load(Ordering::Acquire) == 0 {
            return None;
        }
        Some((*self.buffer.get_unchecked(idx).get()).assume_init_ref())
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

    /// Drains up to `limit` items from the single consumer thread, stopping at the first
    /// empty or in-progress slot.
    ///
    /// # Safety
    /// Must only be called from at most one consumer thread concurrently.
    pub unsafe fn drain_unchecked<F: FnMut(T)>(&self, mut consumer: F, limit: usize) -> usize {
        let mut current_head = self.head.load(Ordering::Relaxed);
        let mut count = 0usize;
        while count < limit {
            let idx = current_head & self.mask;
            if self.ready.get_unchecked(idx).load(Ordering::Acquire) == 0 {
                break;
            }
            let item = (*self.buffer.get_unchecked(idx).get()).assume_init_read();
            self.ready.get_unchecked(idx).store(0, Ordering::Relaxed);
            current_head = current_head.wrapping_add(1);
            self.head.store(current_head, Ordering::Release);
            consumer(item);
            count += 1;
        }
        count
    }
}

impl<T> Drop for ManyToOneConcurrentArrayQueue<T> {
    fn drop(&mut self) {
        for (ready, val) in self.ready.iter().zip(self.buffer.iter()) {
            if ready.load(Ordering::Acquire) != 0 {
                unsafe { (*val.get()).assume_init_drop() };
            }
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

    fn drain<F: FnMut(T)>(&mut self, consumer: F) -> usize {
        let limit = self
            .tail
            .load(Ordering::Acquire)
            .wrapping_sub(self.head.load(Ordering::Relaxed));
        unsafe { self.drain_unchecked(consumer, limit) }
    }

    fn drain_limit<F: FnMut(T)>(&mut self, consumer: F, limit: usize) -> usize {
        unsafe { self.drain_unchecked(consumer, limit) }
    }

    fn drain_to(&mut self, target: &mut Vec<T>, limit: usize) -> usize {
        unsafe { self.drain_unchecked(|item| target.push(item), limit) }
    }
}

/// Cloneable thread-safe multi-producer handle for [`ManyToOneConcurrentArrayQueue`].
#[derive(Clone)]
pub struct MpscProducer<T> {
    inner: Arc<ManyToOneConcurrentArrayQueue<T>>,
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
        let limit = self
            .inner
            .tail
            .load(Ordering::Acquire)
            .wrapping_sub(self.inner.head.load(Ordering::Relaxed));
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
