#[cfg(feature = "alloc")]
use alloc::sync::Arc;
#[cfg(feature = "std")]
use core::sync::atomic::AtomicBool;
use core::sync::atomic::{AtomicI64, Ordering};
#[cfg(feature = "std")]
use core::sync::atomic::AtomicU64;
#[cfg(feature = "std")]
use core::time::Duration;
#[cfg(feature = "std")]
use std::sync::{Mutex, OnceLock};
#[cfg(feature = "std")]
use std::thread::{self, JoinHandle};
#[cfg(all(feature = "std", not(unix)))]
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::concurrent::CachePadded;
#[cfg(feature = "std")]
use crate::hints::ThreadHints;

/// Clock yielding milliseconds since Unix epoch (1970-01-01T00:00:00Z).
pub trait EpochClock: Send + Sync {
    fn time(&self) -> i64;
}

/// Clock yielding microseconds since Unix epoch.
pub trait EpochMicroClock: Send + Sync {
    fn micro_time(&self) -> i64;
}

/// Clock yielding nanoseconds since Unix epoch.
pub trait EpochNanoClock: Send + Sync {
    fn nano_time(&self) -> i64;
}

/// Monotonic nanosecond clock from an arbitrary origin.
pub trait NanoClock: Send + Sync {
    fn nano_time(&self) -> i64;
}

impl<T: EpochClock + ?Sized> EpochClock for &T {
    #[inline]
    fn time(&self) -> i64 {
        (**self).time()
    }
}

#[cfg(feature = "alloc")]
impl<T: EpochClock + ?Sized> EpochClock for Arc<T> {
    #[inline]
    fn time(&self) -> i64 {
        (**self).time()
    }
}

impl<T: EpochMicroClock + ?Sized> EpochMicroClock for &T {
    #[inline]
    fn micro_time(&self) -> i64 {
        (**self).micro_time()
    }
}

#[cfg(feature = "alloc")]
impl<T: EpochMicroClock + ?Sized> EpochMicroClock for Arc<T> {
    #[inline]
    fn micro_time(&self) -> i64 {
        (**self).micro_time()
    }
}

impl<T: EpochNanoClock + ?Sized> EpochNanoClock for &T {
    #[inline]
    fn nano_time(&self) -> i64 {
        (**self).nano_time()
    }
}

#[cfg(feature = "alloc")]
impl<T: EpochNanoClock + ?Sized> EpochNanoClock for Arc<T> {
    #[inline]
    fn nano_time(&self) -> i64 {
        (**self).nano_time()
    }
}

impl<T: NanoClock + ?Sized> NanoClock for &T {
    #[inline]
    fn nano_time(&self) -> i64 {
        (**self).nano_time()
    }
}

#[cfg(feature = "alloc")]
impl<T: NanoClock + ?Sized> NanoClock for Arc<T> {
    #[inline]
    fn nano_time(&self) -> i64 {
        (**self).nano_time()
    }
}

/// Adapter turning a closure `Fn() -> i64` into an [`EpochClock`] or [`NanoClock`].
#[derive(Debug, Clone, Copy)]
pub struct FnClock<F>(pub F);

impl<F: Fn() -> i64 + Send + Sync> EpochClock for FnClock<F> {
    #[inline]
    fn time(&self) -> i64 {
        (self.0)()
    }
}

impl<F: Fn() -> i64 + Send + Sync> NanoClock for FnClock<F> {
    #[inline]
    fn nano_time(&self) -> i64 {
        (self.0)()
    }
}

impl<F: Fn() -> i64 + Send + Sync> EpochMicroClock for FnClock<F> {
    #[inline]
    fn micro_time(&self) -> i64 {
        (self.0)()
    }
}

impl<F: Fn() -> i64 + Send + Sync> EpochNanoClock for FnClock<F> {
    #[inline]
    fn nano_time(&self) -> i64 {
        (self.0)()
    }
}

/// High-resolution wall-clock helpers matching `org.agrona.concurrent.HighResolutionClock`.
#[cfg(feature = "std")]
pub struct HighResolutionClock;

#[cfg(feature = "std")]
impl HighResolutionClock {
    #[cfg(unix)]
    #[inline]
    fn realtime_timespec() -> crate::sys::unix::Timespec {
        let mut ts = crate::sys::unix::Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        unsafe {
            let _ = crate::sys::unix::clock_gettime(crate::sys::unix::CLOCK_REALTIME, &mut ts);
        }
        ts
    }

    #[inline]
    pub fn epoch_millis() -> i64 {
        #[cfg(unix)]
        #[allow(clippy::unnecessary_cast)]
        {
            let ts = Self::realtime_timespec();
            (ts.tv_sec as i64)
                .wrapping_mul(1_000)
                .wrapping_add((ts.tv_nsec as i64) / 1_000_000)
        }
        #[cfg(not(unix))]
        {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0)
        }
    }

    #[inline]
    pub fn epoch_micros() -> i64 {
        #[cfg(unix)]
        #[allow(clippy::unnecessary_cast)]
        {
            let ts = Self::realtime_timespec();
            (ts.tv_sec as i64)
                .wrapping_mul(1_000_000)
                .wrapping_add((ts.tv_nsec as i64) / 1_000)
        }
        #[cfg(not(unix))]
        {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| (d.as_secs() as i64) * 1_000_000 + (d.subsec_nanos() as i64) / 1_000)
                .unwrap_or(0)
        }
    }

    #[inline]
    pub fn epoch_nanos() -> i64 {
        #[cfg(unix)]
        #[allow(clippy::unnecessary_cast)]
        {
            let ts = Self::realtime_timespec();
            (ts.tv_sec as i64)
                .wrapping_mul(1_000_000_000)
                .wrapping_add(ts.tv_nsec as i64)
        }
        #[cfg(not(unix))]
        {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| {
                    (d.as_secs() as i64)
                        .wrapping_mul(1_000_000_000)
                        .wrapping_add(d.subsec_nanos() as i64)
                })
                .unwrap_or(0)
        }
    }
}

#[cfg(feature = "std")]
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemEpochClock;

#[cfg(feature = "std")]
impl SystemEpochClock {
    pub const INSTANCE: Self = Self;
}

#[cfg(feature = "std")]
impl EpochClock for SystemEpochClock {
    #[inline]
    fn time(&self) -> i64 {
        HighResolutionClock::epoch_millis()
    }
}

#[cfg(feature = "std")]
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemEpochMicroClock;

#[cfg(feature = "std")]
impl SystemEpochMicroClock {
    pub const INSTANCE: Self = Self;
}

#[cfg(feature = "std")]
impl EpochMicroClock for SystemEpochMicroClock {
    #[inline]
    fn micro_time(&self) -> i64 {
        HighResolutionClock::epoch_micros()
    }
}

#[cfg(feature = "std")]
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemEpochNanoClock;

#[cfg(feature = "std")]
impl SystemEpochNanoClock {
    pub const INSTANCE: Self = Self;
}

#[cfg(feature = "std")]
impl EpochNanoClock for SystemEpochNanoClock {
    #[inline]
    fn nano_time(&self) -> i64 {
        HighResolutionClock::epoch_nanos()
    }
}

#[cfg(all(feature = "std", not(unix)))]
static MONOTONIC_ORIGIN: OnceLock<Instant> = OnceLock::new();

#[cfg(feature = "std")]
#[inline]
fn monotonic_nanos() -> i64 {
    #[cfg(unix)]
    #[allow(clippy::unnecessary_cast)]
    {
        let mut ts = crate::sys::unix::Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        unsafe {
            let _ = crate::sys::unix::clock_gettime(crate::sys::unix::CLOCK_MONOTONIC, &mut ts);
        }
        (ts.tv_sec as i64)
            .wrapping_mul(1_000_000_000)
            .wrapping_add(ts.tv_nsec as i64)
    }
    #[cfg(not(unix))]
    {
        let origin = MONOTONIC_ORIGIN.get_or_init(Instant::now);
        Instant::now().saturating_duration_since(*origin).as_nanos() as i64
    }
}

#[cfg(feature = "std")]
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemNanoClock;

#[cfg(feature = "std")]
impl SystemNanoClock {
    pub const INSTANCE: Self = Self;
}

#[cfg(feature = "std")]
impl NanoClock for SystemNanoClock {
    #[inline]
    fn nano_time(&self) -> i64 {
        monotonic_nanos()
    }
}

/// Cache-line padded mutable cached epoch millisecond clock.
#[derive(Debug, Default)]
pub struct CachedEpochClock {
    time_ms: CachePadded<AtomicI64>,
}

impl CachedEpochClock {
    #[inline]
    pub const fn new() -> Self {
        Self {
            time_ms: CachePadded::new(AtomicI64::new(0)),
        }
    }

    #[inline]
    pub fn update(&self, time_ms: i64) {
        self.time_ms.store(time_ms, Ordering::Release);
    }

    #[inline]
    pub fn advance(&self, delta_ms: i64) {
        let cur = self.time_ms.load(Ordering::Relaxed);
        self.time_ms
            .store(cur.wrapping_add(delta_ms), Ordering::Release);
    }
}

impl EpochClock for CachedEpochClock {
    #[inline]
    fn time(&self) -> i64 {
        self.time_ms.load(Ordering::Acquire)
    }
}

/// Cache-line padded mutable cached nanosecond clock.
#[derive(Debug, Default)]
pub struct CachedNanoClock {
    time_ns: CachePadded<AtomicI64>,
}

impl CachedNanoClock {
    #[inline]
    pub const fn new() -> Self {
        Self {
            time_ns: CachePadded::new(AtomicI64::new(0)),
        }
    }

    #[inline]
    pub fn update(&self, time_ns: i64) {
        self.time_ns.store(time_ns, Ordering::Release);
    }

    #[inline]
    pub fn advance(&self, delta_ns: i64) {
        let cur = self.time_ns.load(Ordering::Relaxed);
        self.time_ns
            .store(cur.wrapping_add(delta_ns), Ordering::Release);
    }
}

impl NanoClock for CachedNanoClock {
    #[inline]
    fn nano_time(&self) -> i64 {
        self.time_ns.load(Ordering::Acquire)
    }
}

#[cfg(feature = "std")]
struct SeqlockSnapshot {
    version: AtomicU64,
    initial_epoch_ns: AtomicI64,
    initial_mono_ns: AtomicI64,
    within_threshold: AtomicBool,
}

/// Epoch nanosecond clock calibrated from monotonic `CLOCK_MONOTONIC` samples using a lock-free
/// single-cache-line seqlock snapshot (zero heap allocations on resample).
#[cfg(feature = "std")]
pub struct OffsetEpochNanoClock {
    max_measurement_retries: usize,
    measurement_threshold_ns: i64,
    resample_interval_ns: i64,
    snapshot: CachePadded<SeqlockSnapshot>,
    sample_lock: Mutex<()>,
}

#[cfg(feature = "std")]
impl OffsetEpochNanoClock {
    pub const DEFAULT_MAX_MEASUREMENT_RETRIES: usize = 100;
    pub const DEFAULT_MEASUREMENT_THRESHOLD_NS: i64 = 250;
    pub const DEFAULT_RESAMPLE_INTERVAL_NS: i64 = 3_600_000_000_000;

    pub fn new() -> Self {
        Self::with_params(
            Self::DEFAULT_MAX_MEASUREMENT_RETRIES,
            Self::DEFAULT_MEASUREMENT_THRESHOLD_NS,
            Self::DEFAULT_RESAMPLE_INTERVAL_NS,
        )
    }

    pub fn with_params(
        max_measurement_retries: usize,
        measurement_threshold_ns: i64,
        resample_interval_ns: i64,
    ) -> Self {
        let clock = Self {
            max_measurement_retries,
            measurement_threshold_ns,
            resample_interval_ns,
            snapshot: CachePadded::new(SeqlockSnapshot {
                version: AtomicU64::new(0),
                initial_epoch_ns: AtomicI64::new(0),
                initial_mono_ns: AtomicI64::new(0),
                within_threshold: AtomicBool::new(false),
            }),
            sample_lock: Mutex::new(()),
        };
        clock.sample();
        clock
    }

    fn sample_locked(&self) {
        let mut best_window = i64::MAX;
        let mut best_epoch_ns = 0i64;
        let mut best_mono_ns = 0i64;
        let mut met_threshold = false;

        for _ in 0..self.max_measurement_retries {
            let first = monotonic_nanos();
            let epoch_ns = HighResolutionClock::epoch_nanos();
            let second = monotonic_nanos();
            let window = second - first;

            if window < self.measurement_threshold_ns {
                best_epoch_ns = epoch_ns;
                best_mono_ns = first + ((second - first) >> 1);
                met_threshold = true;
                break;
            } else if window < best_window {
                best_window = window;
                best_epoch_ns = epoch_ns;
                best_mono_ns = first + ((second - first) >> 1);
            }
        }

        let v = self.snapshot.version.load(Ordering::Relaxed);
        self.snapshot.version.store(v + 1, Ordering::Relaxed);
        core::sync::atomic::fence(Ordering::Release);
        self.snapshot
            .initial_epoch_ns
            .store(best_epoch_ns, Ordering::Relaxed);
        self.snapshot
            .initial_mono_ns
            .store(best_mono_ns, Ordering::Relaxed);
        self.snapshot
            .within_threshold
            .store(met_threshold, Ordering::Relaxed);
        self.snapshot.version.store(v + 2, Ordering::Release);
    }

    pub fn sample(&self) {
        let _guard = self.sample_lock.lock().expect("poisoned OffsetEpochNanoClock");
        self.sample_locked();
    }

    #[inline]
    pub fn is_within_threshold(&self) -> bool {
        self.snapshot.within_threshold.load(Ordering::Acquire)
    }

    #[inline]
    fn read_snapshot(&self) -> (i64, i64) {
        loop {
            let v1 = self.snapshot.version.load(Ordering::Acquire);
            if (v1 & 1) != 0 {
                ThreadHints::on_spin_wait();
                continue;
            }
            let epoch_ns = self.snapshot.initial_epoch_ns.load(Ordering::Relaxed);
            let mono_ns = self.snapshot.initial_mono_ns.load(Ordering::Relaxed);
            core::sync::atomic::fence(Ordering::Acquire);
            if self.snapshot.version.load(Ordering::Relaxed) == v1 {
                return (epoch_ns, mono_ns);
            }
        }
    }
}

#[cfg(feature = "std")]
impl Default for OffsetEpochNanoClock {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(feature = "std")]
impl EpochNanoClock for OffsetEpochNanoClock {
    #[inline]
    fn nano_time(&self) -> i64 {
        let (epoch_ns, mono_ns) = self.read_snapshot();
        let now_mono = monotonic_nanos();
        let adj = now_mono - mono_ns;

        if adj >= 0 && adj <= self.resample_interval_ns {
            return epoch_ns.wrapping_add(adj);
        }

        let _guard = self.sample_lock.lock().expect("poisoned OffsetEpochNanoClock");
        let (cur_epoch, cur_mono) = self.read_snapshot();
        let check_adj = monotonic_nanos() - cur_mono;
        let (final_epoch, final_mono) =
            if check_adj < 0 || check_adj > self.resample_interval_ns {
                self.sample_locked();
                self.read_snapshot()
            } else {
                (cur_epoch, cur_mono)
            };
        let final_adj = (monotonic_nanos() - final_mono).max(0);
        final_epoch.wrapping_add(final_adj)
    }
}

#[cfg(feature = "std")]
struct TimerHackState {
    stop_flag: Arc<AtomicBool>,
    handle: JoinHandle<()>,
}

#[cfg(feature = "std")]
static TIMER_HACK_LOCK: OnceLock<Mutex<Option<TimerHackState>>> = OnceLock::new();
#[cfg(feature = "std")]
static TIMER_HACK_ENABLED: AtomicBool = AtomicBool::new(false);

/// High-resolution timer helper matching `org.agrona.concurrent.HighResolutionTimer`
/// (including commit #415 thread-safe enable/disable).
#[cfg(feature = "std")]
pub struct HighResolutionTimer;

#[cfg(feature = "std")]
impl HighResolutionTimer {
    #[inline]
    pub fn is_enabled() -> bool {
        TIMER_HACK_ENABLED.load(Ordering::SeqCst)
    }

    pub fn enable() {
        let lock = TIMER_HACK_LOCK.get_or_init(|| Mutex::new(None));
        let mut guard = lock.lock().expect("poisoned HighResolutionTimer lock");
        if guard.is_some() {
            return;
        }
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);
        let handle = thread::Builder::new()
            .name("high-resolution-timer-hack".to_string())
            .spawn(move || {
                while !stop_clone.load(Ordering::Acquire) {
                    thread::park_timeout(Duration::from_secs(3600));
                }
            })
            .expect("spawn high-resolution-timer-hack");
        *guard = Some(TimerHackState { stop_flag, handle });
        TIMER_HACK_ENABLED.store(true, Ordering::SeqCst);
    }

    pub fn disable() {
        let lock = TIMER_HACK_LOCK.get_or_init(|| Mutex::new(None));
        let mut guard = lock.lock().expect("poisoned HighResolutionTimer lock");
        TIMER_HACK_ENABLED.store(false, Ordering::SeqCst);
        if let Some(state) = guard.take() {
            state.stop_flag.store(true, Ordering::Release);
            state.handle.thread().unpark();
            let _ = state.handle.join();
        }
    }
}
