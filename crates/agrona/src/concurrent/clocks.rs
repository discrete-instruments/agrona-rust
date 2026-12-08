use core::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use core::time::Duration;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::concurrent::CachePadded;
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

/// High-resolution wall-clock helpers matching `org.agrona.concurrent.HighResolutionClock`.
pub struct HighResolutionClock;

impl HighResolutionClock {
    #[inline]
    pub fn epoch_millis() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    }

    #[inline]
    pub fn epoch_micros() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| (d.as_secs() as i64) * 1_000_000 + (d.subsec_nanos() as i64) / 1_000)
            .unwrap_or(0)
    }

    #[inline]
    pub fn epoch_nanos() -> i64 {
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

#[derive(Debug, Clone, Copy, Default)]
pub struct SystemEpochClock;

impl SystemEpochClock {
    pub const INSTANCE: Self = Self;
}

impl EpochClock for SystemEpochClock {
    #[inline]
    fn time(&self) -> i64 {
        HighResolutionClock::epoch_millis()
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SystemEpochMicroClock;

impl EpochMicroClock for SystemEpochMicroClock {
    #[inline]
    fn micro_time(&self) -> i64 {
        HighResolutionClock::epoch_micros()
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SystemEpochNanoClock;

impl SystemEpochNanoClock {
    pub const INSTANCE: Self = Self;
}

impl EpochNanoClock for SystemEpochNanoClock {
    #[inline]
    fn nano_time(&self) -> i64 {
        HighResolutionClock::epoch_nanos()
    }
}

static MONOTONIC_ORIGIN: OnceLock<Instant> = OnceLock::new();

#[inline]
fn monotonic_nanos() -> i64 {
    let origin = MONOTONIC_ORIGIN.get_or_init(Instant::now);
    Instant::now().saturating_duration_since(*origin).as_nanos() as i64
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SystemNanoClock;

impl SystemNanoClock {
    pub const INSTANCE: Self = Self;
}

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
        self.time_ms.load(Ordering::SeqCst)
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
        self.time_ns.load(Ordering::SeqCst)
    }
}

/// Epoch nanosecond clock calibrated from monotonic `Instant` samples using a lock-free
/// seqlock snapshot (zero heap allocations on resample).
pub struct OffsetEpochNanoClock {
    max_measurement_retries: usize,
    measurement_threshold_ns: i64,
    resample_interval_ns: i64,
    version: CachePadded<AtomicU64>,
    initial_epoch_ns: AtomicI64,
    initial_mono_ns: AtomicI64,
    within_threshold: AtomicBool,
    sample_lock: Mutex<()>,
}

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
            version: CachePadded::new(AtomicU64::new(0)),
            initial_epoch_ns: AtomicI64::new(0),
            initial_mono_ns: AtomicI64::new(0),
            within_threshold: AtomicBool::new(false),
            sample_lock: Mutex::new(()),
        };
        clock.sample();
        clock
    }

    pub fn sample(&self) {
        let _guard = self.sample_lock.lock().expect("poisoned OffsetEpochNanoClock");
        let mut best_window = i64::MAX;
        let mut best_epoch_ns = 0i64;
        let mut best_mono_ns = 0i64;
        let mut met_threshold = false;

        for _ in 0..self.max_measurement_retries {
            let first = monotonic_nanos();
            let millis = HighResolutionClock::epoch_millis();
            let second = monotonic_nanos();
            let window = second - first;

            if window < self.measurement_threshold_ns {
                best_epoch_ns = millis.saturating_mul(1_000_000);
                best_mono_ns = first + ((second - first) >> 1);
                met_threshold = true;
                break;
            } else if window < best_window {
                best_window = window;
                best_epoch_ns = millis.saturating_mul(1_000_000);
                best_mono_ns = first + ((second - first) >> 1);
            }
        }

        let v = self.version.load(Ordering::Relaxed);
        self.version.store(v + 1, Ordering::Release);
        core::sync::atomic::fence(Ordering::SeqCst);
        self.initial_epoch_ns.store(best_epoch_ns, Ordering::Relaxed);
        self.initial_mono_ns.store(best_mono_ns, Ordering::Relaxed);
        self.within_threshold.store(met_threshold, Ordering::Relaxed);
        self.version.store(v + 2, Ordering::Release);
    }

    #[inline]
    pub fn is_within_threshold(&self) -> bool {
        self.within_threshold.load(Ordering::Acquire)
    }

    #[inline]
    fn read_snapshot(&self) -> (i64, i64) {
        loop {
            let v1 = self.version.load(Ordering::Acquire);
            if (v1 & 1) != 0 {
                ThreadHints::on_spin_wait();
                continue;
            }
            let epoch_ns = self.initial_epoch_ns.load(Ordering::Relaxed);
            let mono_ns = self.initial_mono_ns.load(Ordering::Relaxed);
            core::sync::atomic::fence(Ordering::Acquire);
            if self.version.load(Ordering::Relaxed) == v1 {
                return (epoch_ns, mono_ns);
            }
        }
    }
}

impl Default for OffsetEpochNanoClock {
    fn default() -> Self {
        Self::new()
    }
}

impl EpochNanoClock for OffsetEpochNanoClock {
    #[inline]
    fn nano_time(&self) -> i64 {
        let (mut epoch_ns, mut mono_ns) = self.read_snapshot();
        let mut adj = monotonic_nanos() - mono_ns;

        if adj < 0 || adj > self.resample_interval_ns {
            self.sample();
            let snap = self.read_snapshot();
            epoch_ns = snap.0;
            mono_ns = snap.1;
            adj = (monotonic_nanos() - mono_ns).max(0);
        }

        epoch_ns.wrapping_add(adj)
    }
}

struct TimerHackState {
    stop_flag: Arc<AtomicBool>,
    handle: JoinHandle<()>,
}

static TIMER_HACK_LOCK: OnceLock<Mutex<Option<TimerHackState>>> = OnceLock::new();
static TIMER_HACK_ENABLED: AtomicBool = AtomicBool::new(false);

/// High-resolution timer helper matching `org.agrona.concurrent.HighResolutionTimer`
/// (including commit #415 thread-safe enable/disable).
pub struct HighResolutionTimer;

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
