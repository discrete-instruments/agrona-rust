use alloc::{boxed::Box, sync::Arc, vec::Vec};
use core::cell::{Cell, UnsafeCell};
use core::marker::PhantomData;
use core::mem::MaybeUninit;
use core::ptr;
use core::sync::atomic::{AtomicPtr, Ordering};

use crate::concurrent::CachePadded;

struct Node<T> {
    next: AtomicPtr<Node<T>>,
    value: UnsafeCell<MaybeUninit<T>>,
}

/// Vyukov unbounded wait-free-producer / lock-free-consumer Multi-Producer Single-Consumer linked
/// queue matching `org.agrona.concurrent.ManyToOneConcurrentLinkedQueue`.
pub struct ManyToOneConcurrentLinkedQueue<T> {
    tail: CachePadded<AtomicPtr<Node<T>>>,
    head: CachePadded<AtomicPtr<Node<T>>>,
}

unsafe impl<T: Send> Send for ManyToOneConcurrentLinkedQueue<T> {}
unsafe impl<T: Send> Sync for ManyToOneConcurrentLinkedQueue<T> {}

impl<T> ManyToOneConcurrentLinkedQueue<T> {
    pub fn new() -> Self {
        let stub = Box::into_raw(Box::new(Node {
            next: AtomicPtr::new(ptr::null_mut()),
            value: UnsafeCell::new(MaybeUninit::uninit()),
        }));
        Self {
            tail: CachePadded::new(AtomicPtr::new(stub)),
            head: CachePadded::new(AtomicPtr::new(stub)),
        }
    }

    /// Splits into cloneable multi-producer handle (`Send + Sync`) and single-consumer handle
    /// (`Send`).
    pub fn split(self) -> (LinkedMpscProducer<T>, LinkedMpscConsumer<T>) {
        let arc = Arc::new(self);
        (
            LinkedMpscProducer {
                inner: Arc::clone(&arc),
            },
            LinkedMpscConsumer {
                inner: arc,
                _not_sync: PhantomData,
            },
        )
    }

    /// Enqueues `item` from any producer thread (wait-free XCHG + Release store).
    #[inline]
    pub fn offer(&self, item: T) -> bool {
        let node = Box::into_raw(Box::new(Node {
            next: AtomicPtr::new(ptr::null_mut()),
            value: UnsafeCell::new(MaybeUninit::new(item)),
        }));
        let prev = self.tail.swap(node, Ordering::AcqRel);
        // SAFETY: `prev` remains valid until consumer pops `node` (which cannot happen until
        // after `prev.next` is stored below).
        unsafe { (*prev).next.store(node, Ordering::Release) };
        true
    }

    /// Dequeues the head item on the single consumer thread.
    ///
    /// # Safety
    /// Must only be called from at most one consumer thread concurrently.
    #[inline]
    pub unsafe fn poll_unchecked(&self) -> Option<T> {
        let head = self.head.load(Ordering::Relaxed);
        let next = (*head).next.load(Ordering::Acquire);
        if next.is_null() {
            return None;
        }
        let item = (*(*next).value.get()).assume_init_read();
        self.head.store(next, Ordering::Release);
        // SAFETY: `head` was the old stub and no producer can access it once `head` has moved.
        drop(Box::from_raw(head));
        Some(item)
    }

    /// Peeks at the head item on the single consumer thread.
    ///
    /// # Safety
    /// Must only be called from at most one consumer thread concurrently, with no concurrent
    /// `poll_unchecked` or `drain_unchecked`, and no dequeue may occur while the returned `&T`
    /// remains live (nor may `&T` be shared across threads if `T: !Sync`).
    #[inline]
    pub unsafe fn peek_unchecked(&self) -> Option<&T> {
        let head = self.head.load(Ordering::Relaxed);
        let next = (*head).next.load(Ordering::Acquire);
        if next.is_null() {
            None
        } else {
            Some((*(*next).value.get()).assume_init_ref())
        }
    }

    /// Checks emptiness from the single consumer thread.
    ///
    /// # Safety
    /// Must only be called from the consumer thread (not concurrently with `poll_unchecked`).
    #[inline]
    pub unsafe fn is_empty_consumer(&self) -> bool {
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        head == tail
    }

    /// Counts linked nodes from the single consumer thread.
    ///
    /// # Safety
    /// Must only be called from the consumer thread (not concurrently with `poll_unchecked`).
    pub unsafe fn len_consumer(&self) -> usize {
        let mut head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        let mut count = 0usize;
        while head != tail && count < usize::MAX {
            let next = (*head).next.load(Ordering::Acquire);
            if next.is_null() {
                break;
            }
            head = next;
            count += 1;
        }
        count
    }

    /// Drains up to `limit` items from the single consumer thread, storing the updated `head`
    /// pointer once on completion (or panic).
    ///
    /// # Safety
    /// Must only be called from at most one consumer thread concurrently, `consumer` must not
    /// re-entrantly invoke consumer methods (`poll_unchecked`, `peek_unchecked`, `drain_unchecked`),
    /// and for `T: !Sync` must not overlap across threads.
    pub unsafe fn drain_unchecked<F: FnMut(T)>(&self, mut consumer: F, limit: usize) -> usize {
        if limit == 0 {
            return 0;
        }
        struct HeadGuard<'a, T> {
            head_ptr: &'a AtomicPtr<Node<T>>,
            initial_head: *mut Node<T>,
            curr: *mut Node<T>,
        }
        impl<T> Drop for HeadGuard<'_, T> {
            #[inline]
            fn drop(&mut self) {
                if self.curr != self.initial_head {
                    self.head_ptr.store(self.curr, Ordering::Release);
                }
            }
        }

        let initial_head = self.head.load(Ordering::Relaxed);
        let mut guard = HeadGuard {
            head_ptr: &self.head,
            initial_head,
            curr: initial_head,
        };
        let mut count = 0usize;
        while count < limit {
            let next = (*guard.curr).next.load(Ordering::Acquire);
            if next.is_null() {
                break;
            }
            let item = (*(*next).value.get()).assume_init_read();
            let old = guard.curr;
            guard.curr = next;
            drop(Box::from_raw(old));
            count += 1;
            consumer(item);
        }
        count
    }

    #[inline]
    pub fn poll(&mut self) -> Option<T> {
        unsafe { self.poll_unchecked() }
    }

    #[inline]
    pub fn peek(&mut self) -> Option<&T> {
        unsafe { self.peek_unchecked() }
    }

    #[inline]
    pub fn drain<F: FnMut(T)>(&mut self, consumer: F) -> usize {
        unsafe { self.drain_unchecked(consumer, usize::MAX) }
    }

    #[inline]
    pub fn drain_limit<F: FnMut(T)>(&mut self, consumer: F, limit: usize) -> usize {
        unsafe { self.drain_unchecked(consumer, limit) }
    }

    #[inline]
    pub fn drain_to(&mut self, target: &mut Vec<T>, limit: usize) -> usize {
        unsafe { self.drain_unchecked(|item| target.push(item), limit) }
    }

    pub fn clear(&mut self) {
        self.drain(drop);
    }

    #[inline]
    pub fn is_empty(&mut self) -> bool {
        unsafe { self.is_empty_consumer() }
    }

    #[inline]
    pub fn len(&mut self) -> usize {
        unsafe { self.len_consumer() }
    }
}

impl<T> core::fmt::Debug for ManyToOneConcurrentLinkedQueue<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ManyToOneConcurrentLinkedQueue")
            .finish_non_exhaustive()
    }
}

impl<T> Default for ManyToOneConcurrentLinkedQueue<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Drop for ManyToOneConcurrentLinkedQueue<T> {
    fn drop(&mut self) {
        let mut curr = self.head.load(Ordering::Acquire);
        // `curr` is the stub node (its value is uninitialized).
        while !curr.is_null() {
            let next = unsafe { (*curr).next.load(Ordering::Acquire) };
            if !next.is_null() {
                unsafe { (*(*next).value.get()).assume_init_drop() };
            }
            unsafe { drop(Box::from_raw(curr)) };
            curr = next;
        }
    }
}

/// Cloneable thread-safe multi-producer handle for [`ManyToOneConcurrentLinkedQueue`].
pub struct LinkedMpscProducer<T> {
    inner: Arc<ManyToOneConcurrentLinkedQueue<T>>,
}

impl<T> Clone for LinkedMpscProducer<T> {
    #[inline]
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<T> LinkedMpscProducer<T> {
    #[inline]
    pub fn offer(&self, item: T) -> bool {
        self.inner.offer(item)
    }
}

/// Single-consumer handle for [`ManyToOneConcurrentLinkedQueue`] (`Send`, `!Sync`).
pub struct LinkedMpscConsumer<T> {
    inner: Arc<ManyToOneConcurrentLinkedQueue<T>>,
    _not_sync: PhantomData<Cell<()>>,
}

impl<T> LinkedMpscConsumer<T> {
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
        unsafe { self.inner.drain_unchecked(consumer, usize::MAX) }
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
    pub fn is_empty(&self) -> bool {
        unsafe { self.inner.is_empty_consumer() }
    }

    #[inline]
    pub fn len(&self) -> usize {
        unsafe { self.inner.len_consumer() }
    }
}
