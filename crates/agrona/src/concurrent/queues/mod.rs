use alloc::vec::Vec;

pub mod mpmc;
pub mod mpsc;
pub mod mpsc_linked;
pub mod spsc;

pub use mpmc::ManyToManyConcurrentArrayQueue;
pub use mpsc::{ManyToOneConcurrentArrayQueue, MpscConsumer, MpscProducer};
pub use mpsc_linked::{LinkedMpscConsumer, LinkedMpscProducer, ManyToOneConcurrentLinkedQueue};
pub use spsc::{OneToOneConcurrentArrayQueue, SpscConsumer, SpscProducer};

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
