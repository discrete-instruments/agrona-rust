use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

pub mod mpmc;
pub mod mpsc;
pub mod mpsc_linked;
pub mod spsc;

pub use mpmc::ManyToManyConcurrentArrayQueue;
pub use mpsc::{ManyToOneConcurrentArrayQueue, MpscConsumer, MpscProducer};
pub use mpsc_linked::{LinkedMpscConsumer, LinkedMpscProducer, ManyToOneConcurrentLinkedQueue};
pub use spsc::{OneToOneConcurrentArrayQueue, SpscConsumer, SpscProducer};

pub(crate) const MAX_QUEUE_CAPACITY: usize = 1usize << (usize::BITS - 2);

pub(crate) struct HeadGuard<'a> {
    pub head: &'a AtomicU64,
    pub initial_head: u64,
    pub next_head: u64,
}

impl Drop for HeadGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        if self.next_head != self.initial_head {
            self.head.store(self.next_head, Ordering::Release);
        }
    }
}

#[inline]
pub(crate) fn queue_is_empty(head: &AtomicU64, tail: &AtomicU64) -> bool {
    let h = head.load(Ordering::Acquire);
    let t = tail.load(Ordering::Acquire);
    (t.wrapping_sub(h) as i64) <= 0
}

#[inline]
pub(crate) fn queue_len(head: &AtomicU64, tail: &AtomicU64, capacity: usize) -> usize {
    let mut h_before = head.load(Ordering::Acquire);
    loop {
        let t = tail.load(Ordering::Acquire);
        let h_after = head.load(Ordering::Acquire);
        if h_before == h_after {
            let diff = (t.wrapping_sub(h_after) as i64).max(0) as usize;
            return diff.min(capacity);
        }
        h_before = h_after;
    }
}

/// Bounded concurrent pipe interface matching `org.agrona.concurrent.Pipe`.
pub trait Pipe<T> {
    fn added_count(&self) -> u64;
    fn removed_count(&self) -> u64;
    fn capacity(&self) -> usize;
    fn len(&self) -> usize;

    #[inline]
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    fn remaining_capacity(&self) -> usize {
        self.capacity().saturating_sub(self.len())
    }

    fn drain<F: FnMut(T)>(&mut self, consumer: F) -> usize;
    fn drain_limit<F: FnMut(T)>(&mut self, consumer: F, limit: usize) -> usize;
    fn drain_to(&mut self, target: &mut Vec<T>, limit: usize) -> usize;
}
