#[cfg(feature = "std")]
pub mod affinity;
#[cfg(feature = "std")]
pub mod agent;
#[cfg(feature = "alloc")]
pub mod broadcast;
pub mod clocks;
#[cfg(feature = "std")]
pub mod errors;
#[cfg(feature = "std")]
pub mod idle_strategy;
#[cfg(feature = "alloc")]
pub mod queues;
#[cfg(feature = "alloc")]
pub mod ringbuffer;
#[cfg(feature = "std")]
pub mod shutdown_barrier;
#[cfg(feature = "std")]
pub mod snowflake;
#[cfg(feature = "std")]
pub mod status;

#[cfg(feature = "std")]
use core::convert::Infallible;
use core::ops::{Deref, DerefMut};
#[cfg(feature = "std")]
use core::sync::atomic::{AtomicBool, Ordering};
#[cfg(feature = "std")]
use std::error::Error;
#[cfg(feature = "std")]
use std::sync::Arc;

#[cfg(feature = "alloc")]
use crate::buffer::UnsafeBufferRef;
#[cfg(feature = "std")]
use crate::concurrent::status::AtomicCounter;
#[cfg(feature = "std")]
use crate::error::{Closeable, ErrorHandler};

#[cfg(feature = "std")]
pub use affinity::ThreadAffinity;
#[cfg(feature = "std")]
pub use agent::{
    Agent, AgentError, AgentId, AgentInvoker, AgentRunner, CompositeAgent, DynamicAgentStatus,
    DynamicCompositeAgent, DynamicCompositeAgentController,
};
pub use clocks::{
    CachedEpochClock, CachedNanoClock, EpochClock, EpochMicroClock, EpochNanoClock, FnClock,
    NanoClock,
};
#[cfg(feature = "std")]
pub use clocks::{
    HighResolutionClock, HighResolutionTimer, OffsetEpochNanoClock, SystemEpochClock,
    SystemEpochMicroClock, SystemEpochNanoClock, SystemNanoClock,
};
#[cfg(feature = "std")]
pub use idle_strategy::{
    BackoffIdleStrategy, BackoffState, BusySpinIdleStrategy, ControllableIdleStrategy,
    IdleStrategy, NoOpIdleStrategy, SleepingIdleStrategy, SleepingMillisIdleStrategy,
    YieldingIdleStrategy,
};
#[cfg(feature = "alloc")]
pub use queues::{
    LinkedMpscConsumer, LinkedMpscProducer, ManyToManyConcurrentArrayQueue,
    ManyToOneConcurrentArrayQueue, ManyToOneConcurrentLinkedQueue, MpscConsumer, MpscProducer,
    OneToOneConcurrentArrayQueue, Pipe, SpscConsumer, SpscProducer,
};
#[cfg(feature = "std")]
pub use shutdown_barrier::ShutdownSignalBarrier;
#[cfg(feature = "std")]
pub use snowflake::{IdGenerator, SnowflakeIdGenerator};

/// Cache-line aligned wrapper preventing false sharing on hot atomic fields.
/// Uses 128-byte alignment on `aarch64`, `x86_64`, `powerpc64`, and `s390x` to defeat 2-line
/// adjacent spatial prefetchers / large L1 cache lines, and 64-byte alignment elsewhere.
#[cfg_attr(
    any(
        target_arch = "aarch64",
        target_arch = "x86_64",
        target_arch = "powerpc64",
        target_arch = "s390x"
    ),
    repr(align(128))
)]
#[cfg_attr(
    not(any(
        target_arch = "aarch64",
        target_arch = "x86_64",
        target_arch = "powerpc64",
        target_arch = "s390x"
    )),
    repr(align(64))
)]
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
#[cfg(feature = "alloc")]
pub trait MessageHandler {
    fn on_message(
        &mut self,
        msg_type_id: i32,
        buffer: UnsafeBufferRef<'_>,
        index: usize,
        length: usize,
    );
}

#[cfg(feature = "alloc")]
impl<F> MessageHandler for F
where
    F: FnMut(i32, UnsafeBufferRef<'_>, usize, usize),
{
    #[inline]
    fn on_message(
        &mut self,
        msg_type_id: i32,
        buffer: UnsafeBufferRef<'_>,
        index: usize,
        length: usize,
    ) {
        self(msg_type_id, buffer, index, length);
    }
}

/// Action returned by [`ControlledMessageHandler::on_message`].
#[cfg(feature = "alloc")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Abort,
    Break,
    Commit,
    Continue,
}

/// Callback for controlled message reading with explicit commit/abort flow control.
#[cfg(feature = "alloc")]
pub trait ControlledMessageHandler {
    fn on_message(
        &mut self,
        msg_type_id: i32,
        buffer: UnsafeBufferRef<'_>,
        index: usize,
        length: usize,
    ) -> Action;
}

#[cfg(feature = "alloc")]
impl<F> ControlledMessageHandler for F
where
    F: FnMut(i32, UnsafeBufferRef<'_>, usize, usize) -> Action,
{
    #[inline]
    fn on_message(
        &mut self,
        msg_type_id: i32,
        buffer: UnsafeBufferRef<'_>,
        index: usize,
        length: usize,
    ) -> Action {
        self(msg_type_id, buffer, index, length)
    }
}

/// Error handler that increments an [`AtomicCounter`] before delegating, matching
/// `org.agrona.concurrent.CountedErrorHandler`.
#[cfg(feature = "std")]
pub struct CountedErrorHandler {
    error_handler: Arc<dyn ErrorHandler>,
    error_counter: Arc<AtomicCounter>,
    is_closed: AtomicBool,
}

#[cfg(feature = "std")]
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

#[cfg(feature = "std")]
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

#[cfg(feature = "std")]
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
