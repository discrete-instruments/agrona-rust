use core::fmt;
use core::time::Duration;
use std::thread;

use crate::concurrent::status::StatusIndicatorReader;
use crate::concurrent::CachePadded;
use crate::hints::ThreadHints;

/// Idle strategy interface for agent duty cycles matching `org.agrona.concurrent.IdleStrategy`.
pub trait IdleStrategy {
    fn idle(&mut self, work_count: i32);
    fn idle_once(&mut self);
    fn reset(&mut self);

    #[inline]
    fn alias(&self) -> &'static str {
        ""
    }
}

/// No-op idle strategy (`alias = "noop"`).
#[derive(Debug, Clone, Copy, Default)]
pub struct NoOpIdleStrategy;

impl NoOpIdleStrategy {
    pub const ALIAS: &'static str = "noop";
    pub const INSTANCE: Self = Self;
}

impl IdleStrategy for NoOpIdleStrategy {
    #[inline]
    fn idle(&mut self, _work_count: i32) {}

    #[inline]
    fn idle_once(&mut self) {}

    #[inline]
    fn reset(&mut self) {}

    #[inline]
    fn alias(&self) -> &'static str {
        Self::ALIAS
    }
}

/// Busy-spin idle strategy (`alias = "spin"`).
#[derive(Debug, Clone, Copy, Default)]
pub struct BusySpinIdleStrategy;

impl BusySpinIdleStrategy {
    pub const ALIAS: &'static str = "spin";
    pub const INSTANCE: Self = Self;
}

impl IdleStrategy for BusySpinIdleStrategy {
    #[inline]
    fn idle(&mut self, work_count: i32) {
        if work_count > 0 {
            return;
        }
        ThreadHints::on_spin_wait();
    }

    #[inline]
    fn idle_once(&mut self) {
        ThreadHints::on_spin_wait();
    }

    #[inline]
    fn reset(&mut self) {}

    #[inline]
    fn alias(&self) -> &'static str {
        Self::ALIAS
    }
}

/// Thread-yielding idle strategy (`alias = "yield"`).
#[derive(Debug, Clone, Copy, Default)]
pub struct YieldingIdleStrategy;

impl YieldingIdleStrategy {
    pub const ALIAS: &'static str = "yield";
    pub const INSTANCE: Self = Self;
}

impl IdleStrategy for YieldingIdleStrategy {
    #[inline]
    fn idle(&mut self, work_count: i32) {
        if work_count > 0 {
            return;
        }
        thread::yield_now();
    }

    #[inline]
    fn idle_once(&mut self) {
        thread::yield_now();
    }

    #[inline]
    fn reset(&mut self) {}

    #[inline]
    fn alias(&self) -> &'static str {
        Self::ALIAS
    }
}

/// Nanosecond-parking idle strategy (`alias = "sleep-ns"`).
#[derive(Debug, Clone, Copy)]
pub struct SleepingIdleStrategy {
    sleep_period_ns: u64,
}

impl SleepingIdleStrategy {
    pub const ALIAS: &'static str = "sleep-ns";
    pub const DEFAULT_SLEEP_PERIOD_NS: u64 = 1_000;

    #[inline]
    pub const fn new() -> Self {
        Self {
            sleep_period_ns: Self::DEFAULT_SLEEP_PERIOD_NS,
        }
    }

    #[inline]
    pub const fn with_period_ns(sleep_period_ns: u64) -> Self {
        Self { sleep_period_ns }
    }

    #[inline]
    pub const fn with_duration(duration: Duration) -> Self {
        let nanos = duration.as_nanos();
        Self {
            sleep_period_ns: if nanos > u64::MAX as u128 {
                u64::MAX
            } else {
                nanos as u64
            },
        }
    }
}

impl Default for SleepingIdleStrategy {
    fn default() -> Self {
        Self::new()
    }
}

impl IdleStrategy for SleepingIdleStrategy {
    #[inline]
    fn idle(&mut self, work_count: i32) {
        if work_count > 0 {
            return;
        }
        self.idle_once();
    }

    #[inline]
    fn idle_once(&mut self) {
        if self.sleep_period_ns > 0 {
            thread::park_timeout(Duration::from_nanos(self.sleep_period_ns));
        }
    }

    #[inline]
    fn reset(&mut self) {}

    #[inline]
    fn alias(&self) -> &'static str {
        Self::ALIAS
    }
}

/// Millisecond-sleeping idle strategy (`alias = "sleep-ms"`).
#[derive(Debug, Clone, Copy)]
pub struct SleepingMillisIdleStrategy {
    sleep_period_ms: u64,
}

impl SleepingMillisIdleStrategy {
    pub const ALIAS: &'static str = "sleep-ms";
    pub const DEFAULT_SLEEP_PERIOD_MS: u64 = 1;

    #[inline]
    pub const fn new() -> Self {
        Self {
            sleep_period_ms: Self::DEFAULT_SLEEP_PERIOD_MS,
        }
    }

    #[inline]
    pub const fn with_period_ms(sleep_period_ms: u64) -> Self {
        Self { sleep_period_ms }
    }
}

impl Default for SleepingMillisIdleStrategy {
    fn default() -> Self {
        Self::new()
    }
}

impl IdleStrategy for SleepingMillisIdleStrategy {
    #[inline]
    fn idle(&mut self, work_count: i32) {
        if work_count > 0 {
            return;
        }
        self.idle_once();
    }

    #[inline]
    fn idle_once(&mut self) {
        if self.sleep_period_ms > 0 {
            thread::park_timeout(Duration::from_millis(self.sleep_period_ms));
        }
    }

    #[inline]
    fn reset(&mut self) {}

    #[inline]
    fn alias(&self) -> &'static str {
        Self::ALIAS
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackoffState {
    NotIdle,
    Spinning,
    Yielding,
    Parking,
}

#[derive(Debug, Clone)]
struct BackoffStateInner {
    state: BackoffState,
    spins: u64,
    yields: u64,
    park_period_ns: u64,
}

/// Four-state backoff idle strategy matching `org.agrona.concurrent.BackoffIdleStrategy`
/// (with `saturating_mul(2)` fixing Java's `<< 1` signed overflow).
#[derive(Debug, Clone)]
pub struct BackoffIdleStrategy {
    max_spins: u64,
    max_yields: u64,
    min_park_period_ns: u64,
    max_park_period_ns: u64,
    inner: CachePadded<BackoffStateInner>,
}

impl BackoffIdleStrategy {
    pub const ALIAS: &'static str = "backoff";
    pub const DEFAULT_MAX_SPINS: u64 = 10;
    pub const DEFAULT_MAX_YIELDS: u64 = 5;
    pub const DEFAULT_MIN_PARK_PERIOD_NS: u64 = 1_000;
    pub const DEFAULT_MAX_PARK_PERIOD_NS: u64 = 1_000_000;

    #[inline]
    pub const fn new() -> Self {
        Self::with_params(
            Self::DEFAULT_MAX_SPINS,
            Self::DEFAULT_MAX_YIELDS,
            Self::DEFAULT_MIN_PARK_PERIOD_NS,
            Self::DEFAULT_MAX_PARK_PERIOD_NS,
        )
    }

    #[inline]
    pub const fn with_params(
        max_spins: u64,
        max_yields: u64,
        min_park_period_ns: u64,
        max_park_period_ns: u64,
    ) -> Self {
        let min_park_period_ns = if min_park_period_ns > max_park_period_ns {
            max_park_period_ns
        } else {
            min_park_period_ns
        };
        Self {
            max_spins,
            max_yields,
            min_park_period_ns,
            max_park_period_ns,
            inner: CachePadded::new(BackoffStateInner {
                state: BackoffState::NotIdle,
                spins: 0,
                yields: 0,
                park_period_ns: 0,
            }),
        }
    }

    #[inline]
    pub fn state(&self) -> BackoffState {
        self.inner.state
    }
}

impl Default for BackoffIdleStrategy {
    fn default() -> Self {
        Self::new()
    }
}

impl IdleStrategy for BackoffIdleStrategy {
    #[inline]
    fn idle(&mut self, work_count: i32) {
        if work_count > 0 {
            self.reset();
        } else {
            self.idle_once();
        }
    }

    #[inline]
    fn idle_once(&mut self) {
        match self.inner.state {
            BackoffState::NotIdle => {
                self.inner.state = BackoffState::Spinning;
                self.inner.spins = self.inner.spins.saturating_add(1);
            }
            BackoffState::Spinning => {
                ThreadHints::on_spin_wait();
                self.inner.spins = self.inner.spins.saturating_add(1);
                if self.inner.spins > self.max_spins {
                    self.inner.state = BackoffState::Yielding;
                    self.inner.yields = 0;
                }
            }
            BackoffState::Yielding => {
                self.inner.yields = self.inner.yields.saturating_add(1);
                if self.inner.yields > self.max_yields {
                    self.inner.state = BackoffState::Parking;
                    self.inner.park_period_ns = self.min_park_period_ns;
                } else {
                    thread::yield_now();
                }
            }
            BackoffState::Parking => {
                thread::park_timeout(Duration::from_nanos(self.inner.park_period_ns));
                self.inner.park_period_ns = self
                    .inner
                    .park_period_ns
                    .saturating_mul(2)
                    .min(self.max_park_period_ns);
            }
        }
    }

    #[inline]
    fn reset(&mut self) {
        self.inner.spins = 0;
        self.inner.yields = 0;
        self.inner.park_period_ns = self.min_park_period_ns;
        self.inner.state = BackoffState::NotIdle;
    }

    #[inline]
    fn alias(&self) -> &'static str {
        Self::ALIAS
    }
}

/// Externally controlled idle strategy backed by a [`StatusIndicatorReader`]
/// (`alias = "controllable"`).
#[derive(Debug)]
pub struct ControllableIdleStrategy<S: StatusIndicatorReader> {
    status_indicator: S,
}

impl<S: StatusIndicatorReader> ControllableIdleStrategy<S> {
    pub const ALIAS: &'static str = "controllable";
    pub const NOT_CONTROLLED: i32 = 0;
    pub const NOOP: i32 = 1;
    pub const BUSY_SPIN: i32 = 2;
    pub const YIELD: i32 = 3;
    pub const PARK: i32 = 4;
    const PARK_PERIOD_NANOSECONDS: u64 = 1_000;

    #[inline]
    pub fn new(status_indicator: S) -> Self {
        Self { status_indicator }
    }
}

impl<S: StatusIndicatorReader> IdleStrategy for ControllableIdleStrategy<S> {
    #[inline]
    fn idle(&mut self, work_count: i32) {
        if work_count > 0 {
            return;
        }
        self.idle_once();
    }

    #[inline]
    fn idle_once(&mut self) {
        let status = self.status_indicator.get_volatile() as i32;
        match status {
            Self::NOOP => {}
            Self::BUSY_SPIN => ThreadHints::on_spin_wait(),
            Self::YIELD => thread::yield_now(),
            _ => thread::park_timeout(Duration::from_nanos(Self::PARK_PERIOD_NANOSECONDS)),
        }
    }

    #[inline]
    fn reset(&mut self) {}

    #[inline]
    fn alias(&self) -> &'static str {
        Self::ALIAS
    }
}

macro_rules! impl_display_alias {
    ($ty:ty) => {
        impl fmt::Display for $ty {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.alias())
            }
        }
    };
}

impl_display_alias!(NoOpIdleStrategy);
impl_display_alias!(BusySpinIdleStrategy);
impl_display_alias!(YieldingIdleStrategy);
impl_display_alias!(SleepingIdleStrategy);
impl_display_alias!(SleepingMillisIdleStrategy);
impl_display_alias!(BackoffIdleStrategy);

impl<S: StatusIndicatorReader> fmt::Display for ControllableIdleStrategy<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.alias())
    }
}
