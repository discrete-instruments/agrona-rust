pub mod affinity;
pub mod agent;
pub mod broadcast;
pub mod clocks;
pub mod errors;
pub mod idle_strategy;
pub mod queues;
pub mod ringbuffer;
pub mod shutdown_barrier;
pub mod snowflake;
pub mod status;

use core::convert::Infallible;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, Ordering};
use std::error::Error;
use std::sync::Arc;

use crate::buffer::UnsafeBuffer;
use crate::concurrent::status::AtomicCounter;
use crate::error::{Closeable, ErrorHandler};

pub use affinity::ThreadAffinity;
pub use agent::{
    Agent, AgentError, AgentId, AgentInvoker, AgentRunner, CompositeAgent, DynamicAgentStatus,
    DynamicCompositeAgent, DynamicCompositeAgentController,
};
pub use clocks::{
    CachedEpochClock, CachedNanoClock, EpochClock, EpochMicroClock, EpochNanoClock, FnClock,
    HighResolutionClock, HighResolutionTimer, NanoClock, OffsetEpochNanoClock, SystemEpochClock,
    SystemEpochMicroClock, SystemEpochNanoClock, SystemNanoClock,
};
pub use idle_strategy::{
    BackoffIdleStrategy, BackoffState, BusySpinIdleStrategy, ControllableIdleStrategy,
    IdleStrategy, NoOpIdleStrategy, SleepingIdleStrategy, SleepingMillisIdleStrategy,
    YieldingIdleStrategy,
};
pub use queues::{
    LinkedMpscConsumer, LinkedMpscProducer, ManyToManyConcurrentArrayQueue,
    ManyToOneConcurrentArrayQueue, ManyToOneConcurrentLinkedQueue, MpscConsumer, MpscProducer,
    OneToOneConcurrentArrayQueue, Pipe, SpscConsumer, SpscProducer,
};
pub use shutdown_barrier::ShutdownSignalBarrier;
pub use snowflake::{IdGenerator, SnowflakeIdGenerator};

/// Cache-line aligned wrapper preventing false sharing on hot atomic fields.
/// Uses 128-byte alignment on `aarch64` (Apple Silicon / Neoverse) and 64-byte alignment elsewhere.
#[cfg_attr(target_arch = "aarch64", repr(align(128)))]
#[cfg_attr(not(target_arch = "aarch64"), repr(align(64)))]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CachePadded<T>(pub T);

impl<T> CachePadded<T> {
    #[inline]
    pub const fn new(value: T) -> Self {
        Self(value)
    }

    #[inline]
    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<T> Deref for CachePadded<T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> DerefMut for CachePadded<T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

/// Callback for consuming messages from a ring buffer or broadcast receiver.
pub trait MessageHandler {
    fn on_message(
        &mut self,
        msg_type_id: i32,
        buffer: &UnsafeBuffer,
        index: usize,
        length: usize,
    );
}

impl<F> MessageHandler for F
where
    F: FnMut(i32, &UnsafeBuffer, usize, usize),
{
    #[inline]
    fn on_message(
        &mut self,
        msg_type_id: i32,
        buffer: &UnsafeBuffer,
        index: usize,
        length: usize,
    ) {
        self(msg_type_id, buffer, index, length);
    }
}

/// Action returned by [`ControlledMessageHandler::on_message`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Abort,
    Break,
    Commit,
    Continue,
}

/// Callback for controlled message reading with explicit commit/abort flow control.
pub trait ControlledMessageHandler {
    fn on_message(
        &mut self,
        msg_type_id: i32,
        buffer: &UnsafeBuffer,
        index: usize,
        length: usize,
    ) -> Action;
}

impl<F> ControlledMessageHandler for F
where
    F: FnMut(i32, &UnsafeBuffer, usize, usize) -> Action,
{
    #[inline]
    fn on_message(
        &mut self,
        msg_type_id: i32,
        buffer: &UnsafeBuffer,
        index: usize,
        length: usize,
    ) -> Action {
        self(msg_type_id, buffer, index, length)
    }
}

/// Error handler that increments an [`AtomicCounter`] before delegating, matching
/// `org.agrona.concurrent.CountedErrorHandler`.
pub struct CountedErrorHandler {
    error_handler: Arc<dyn ErrorHandler>,
    error_counter: Arc<AtomicCounter>,
    is_closed: AtomicBool,
}

impl CountedErrorHandler {
    pub fn new(error_handler: Arc<dyn ErrorHandler>, error_counter: Arc<AtomicCounter>) -> Self {
        Self {
            error_handler,
            error_counter,
            is_closed: AtomicBool::new(false),
        }
    }

    #[inline]
    pub fn is_closed(&self) -> bool {
        self.is_closed.load(Ordering::Acquire)
    }

    #[inline]
    pub fn close(&self) {
        self.is_closed.store(true, Ordering::Release);
    }
}

impl ErrorHandler for CountedErrorHandler {
    fn on_error(&self, err: &dyn Error) {
        if self.is_closed() {
            eprintln!("error handler is closed: {err}");
            return;
        }
        if !self.error_counter.is_closed() {
            self.error_counter.increment();
        }
        self.error_handler.on_error(err);
    }
}

impl Closeable for CountedErrorHandler {
    type Error = Infallible;

    fn close(&mut self) -> Result<(), Self::Error> {
        CountedErrorHandler::close(self);
        Ok(())
    }
}

/// No-op lock matching `org.agrona.concurrent.NoOpLock`.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoOpLock;

impl NoOpLock {
    pub const INSTANCE: Self = Self;

    #[inline]
    pub fn lock(&self) {}

    #[inline]
    pub fn try_lock(&self) -> bool {
        true
    }

    #[inline]
    pub fn unlock(&self) {}
}
