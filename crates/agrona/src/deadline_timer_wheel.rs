use alloc::{format, string::ToString, vec, vec::Vec};
use core::ops::{Deref, DerefMut};
use core::time::Duration;

use crate::bit_util::BitUtil;
use crate::error::AgronaError;

/// Time unit for [`DeadlineTimerWheel`] tick resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TimeUnit {
    Nanoseconds,
    Microseconds,
    Milliseconds,
    Seconds,
    Minutes,
    Hours,
    Days,
}

impl TimeUnit {
    #[inline]
    pub const fn to_nanos(self, duration: i64) -> i64 {
        match self {
            Self::Nanoseconds => duration,
            Self::Microseconds => duration.saturating_mul(1_000),
            Self::Milliseconds => duration.saturating_mul(1_000_000),
            Self::Seconds => duration.saturating_mul(1_000_000_000),
            Self::Minutes => duration.saturating_mul(60 * 1_000_000_000),
            Self::Hours => duration.saturating_mul(3_600 * 1_000_000_000),
            Self::Days => duration.saturating_mul(86_400 * 1_000_000_000),
        }
    }

    #[inline]
    pub const fn to_duration(self, amount: u64) -> Duration {
        match self {
            Self::Nanoseconds => Duration::from_nanos(amount),
            Self::Microseconds => Duration::from_micros(amount),
            Self::Milliseconds => Duration::from_millis(amount),
            Self::Seconds => Duration::from_secs(amount),
            Self::Minutes => Duration::from_secs(amount.saturating_mul(60)),
            Self::Hours => Duration::from_secs(amount.saturating_mul(3_600)),
            Self::Days => Duration::from_secs(amount.saturating_mul(86_400)),
        }
    }
}

/// Scalable deadline timer wheel with O(1) schedule and cancel, matching
/// `org.agrona.DeadlineTimerWheel` (including commit #414 re-arming during expired tick poll).
///
/// # Example
/// ```
/// use agrona::{DeadlineTimerWheel, TimeUnit};
///
/// let mut wheel = DeadlineTimerWheel::new(TimeUnit::Milliseconds, 0, 1, 8).unwrap();
/// let id = wheel.schedule_timer(5);
/// let mut expired = Vec::new();
/// for now in 0..=6 {
///     wheel.poll(now, 4, |_, _, _, tid| {
///         expired.push(tid);
///         true
///     });
/// }
/// assert_eq!(expired, vec![id]);
/// ```
#[derive(Debug, Clone)]
pub struct DeadlineTimerWheel {
    time_unit: TimeUnit,
    tick_resolution: i64,
    start_time: i64,
    current_tick: i64,
    timer_count: i64,
    ticks_per_wheel: usize,
    tick_mask: usize,
    resolution_bits_to_shift: u32,
    tick_allocation: usize,
    allocation_bits_to_shift: u32,
    poll_index: usize,
    is_polling_expired_tick: bool,
    active_poll_spoke: usize,
    active_poll_slot: usize,
    wheel: Vec<i64>,
    spoke_counts: Vec<u32>,
    free_hints: Vec<usize>,
}

struct PollScope<'a> {
    inner: &'a mut DeadlineTimerWheel,
    prev_is_polling_expired_tick: bool,
    prev_active_poll_spoke: usize,
    prev_active_poll_slot: usize,
}

impl<'a> PollScope<'a> {
    #[inline]
    fn enter(inner: &'a mut DeadlineTimerWheel, is_polling_expired_tick: bool) -> Self {
        let prev_is_polling_expired_tick = inner.is_polling_expired_tick;
        let prev_active_poll_spoke = inner.active_poll_spoke;
        let prev_active_poll_slot = inner.active_poll_slot;
        inner.is_polling_expired_tick = is_polling_expired_tick;
        inner.active_poll_spoke = usize::MAX;
        inner.active_poll_slot = usize::MAX;
        Self {
            inner,
            prev_is_polling_expired_tick,
            prev_active_poll_spoke,
            prev_active_poll_slot,
        }
    }
}

impl Deref for PollScope<'_> {
    type Target = DeadlineTimerWheel;

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.inner
    }
}

impl DerefMut for PollScope<'_> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.inner
    }
}

impl Drop for PollScope<'_> {
    fn drop(&mut self) {
        self.inner.is_polling_expired_tick = self.prev_is_polling_expired_tick;
        self.inner.active_poll_spoke = self.prev_active_poll_spoke;
        self.inner.active_poll_slot = self.prev_active_poll_slot;
    }
}

impl DeadlineTimerWheel {
    pub const NULL_DEADLINE: i64 = i64::MAX;
    pub const DEFAULT_INITIAL_TICK_ALLOCATION: usize = 16;
    #[cfg(target_pointer_width = "64")]
    const MAX_WHEEL_SLOTS: usize = 1 << 30;
    #[cfg(not(target_pointer_width = "64"))]
    const MAX_WHEEL_SLOTS: usize = 1 << 26;

    pub fn new(
        time_unit: TimeUnit,
        start_time: i64,
        tick_resolution: i64,
        ticks_per_wheel: usize,
    ) -> Result<Self, AgronaError> {
        Self::with_initial_allocation(
            time_unit,
            start_time,
            tick_resolution,
            ticks_per_wheel,
            Self::DEFAULT_INITIAL_TICK_ALLOCATION,
        )
    }

    pub fn with_initial_allocation(
        time_unit: TimeUnit,
        start_time: i64,
        tick_resolution: i64,
        ticks_per_wheel: usize,
        initial_tick_allocation: usize,
    ) -> Result<Self, AgronaError> {
        if !BitUtil::is_power_of_two_usize(ticks_per_wheel) {
            return Err(AgronaError::InvalidArgument(format!(
                "ticks_per_wheel must be a positive power of 2: {ticks_per_wheel}"
            )));
        }
        if !BitUtil::is_power_of_two_i64(tick_resolution) {
            return Err(AgronaError::InvalidArgument(format!(
                "tick_resolution must be a positive power of 2: {tick_resolution}"
            )));
        }
        if !BitUtil::is_power_of_two_usize(initial_tick_allocation) {
            return Err(AgronaError::InvalidArgument(format!(
                "initial_tick_allocation must be a positive power of 2: {initial_tick_allocation}"
            )));
        }
        let total_slots = ticks_per_wheel
            .checked_mul(initial_tick_allocation)
            .filter(|&n| n <= Self::MAX_WHEEL_SLOTS)
            .ok_or_else(|| {
                AgronaError::InvalidArgument(format!(
                    "wheel size {ticks_per_wheel} * {initial_tick_allocation} exceeds max"
                ))
            })?;

        Ok(Self {
            time_unit,
            tick_resolution,
            start_time,
            current_tick: 0,
            timer_count: 0,
            ticks_per_wheel,
            tick_mask: ticks_per_wheel - 1,
            resolution_bits_to_shift: tick_resolution.trailing_zeros(),
            tick_allocation: initial_tick_allocation,
            allocation_bits_to_shift: initial_tick_allocation.trailing_zeros(),
            poll_index: 0,
            is_polling_expired_tick: false,
            active_poll_spoke: usize::MAX,
            active_poll_slot: usize::MAX,
            wheel: vec![Self::NULL_DEADLINE; total_slots],
            spoke_counts: vec![0u32; ticks_per_wheel],
            free_hints: vec![0usize; ticks_per_wheel],
        })
    }

    #[inline]
    pub fn time_unit(&self) -> TimeUnit {
        self.time_unit
    }

    #[inline]
    pub fn tick_resolution(&self) -> i64 {
        self.tick_resolution
    }

    #[inline]
    pub fn ticks_per_wheel(&self) -> usize {
        self.ticks_per_wheel
    }

    #[inline]
    pub fn start_time(&self) -> i64 {
        self.start_time
    }

    #[inline]
    pub fn timer_count(&self) -> i64 {
        self.timer_count
    }

    #[inline]
    pub fn current_tick_time(&self) -> i64 {
        self.current_tick_time0()
    }

    #[inline]
    fn current_tick_time0(&self) -> i64 {
        ((self.current_tick.wrapping_add(1)) << self.resolution_bits_to_shift)
            .wrapping_add(self.start_time)
    }

    /// Advances `current_tick` to match `now` without expiring timers.
    #[inline]
    pub fn advance_current_tick_time(&mut self, now: i64) {
        self.current_tick = ((now.wrapping_sub(self.start_time)) >> self.resolution_bits_to_shift)
            .max(self.current_tick);
    }

    /// Resets the wheel start time. Requires `timer_count == 0`.
    pub fn reset_start_time(&mut self, start_time: i64) -> Result<(), AgronaError> {
        if self.timer_count > 0 {
            return Err(AgronaError::InvalidState(format!(
                "cannot reset start_time while timer_count={} > 0",
                self.timer_count
            )));
        }
        self.start_time = start_time;
        self.current_tick = 0;
        self.poll_index = 0;
        Ok(())
    }

    #[inline]
    fn timer_id_for_slot(spoke_index: usize, tick_array_index: usize) -> i64 {
        ((spoke_index as i64) << 32) | (tick_array_index as i64 & 0xFFFF_FFFF)
    }

    #[inline]
    fn spoke_index_from_id(timer_id: i64) -> isize {
        (timer_id >> 32) as isize
    }

    #[inline]
    fn tick_index_from_id(timer_id: i64) -> isize {
        (timer_id as i32) as isize
    }

    /// Schedules a timer at `deadline`, returning a stable `timer_id`.
    ///
    /// Rejects `deadline == NULL_DEADLINE` (`i64::MAX`).
    pub fn try_schedule_timer(&mut self, deadline: i64) -> Result<i64, AgronaError> {
        if deadline == Self::NULL_DEADLINE {
            return Err(AgronaError::InvalidArgument(
                "deadline cannot be NULL_DEADLINE".to_string(),
            ));
        }

        // Commit #414: if invoked from an expired-tick handler with an already-due deadline,
        // schedule into `current_tick + 1` so it fires on the next poll instead of waiting a
        // full wheel revolution.
        let earliest_tick = if self.is_polling_expired_tick {
            self.current_tick.wrapping_add(1)
        } else {
            self.current_tick
        };
        let reserved_slot = self.active_poll_slot;

        let deadline_tick = ((deadline.wrapping_sub(self.start_time))
            >> self.resolution_bits_to_shift)
            .max(earliest_tick);
        let spoke_index = (deadline_tick as usize) & self.tick_mask;
        let tick_start_index = spoke_index << self.allocation_bits_to_shift;

        // SAFETY: `spoke_index = deadline_tick & tick_mask < ticks_per_wheel == spoke_counts.len()`,
        // and `tick_start_index + self.tick_allocation <= self.wheel.len()`.
        let count = unsafe { *self.spoke_counts.get_unchecked(spoke_index) } as usize;
        let in_active_spoke = reserved_slot != usize::MAX && spoke_index == self.active_poll_spoke;
        if count == 0 && !(in_active_spoke && reserved_slot == 0) {
            unsafe {
                *self.wheel.get_unchecked_mut(tick_start_index) = deadline;
                *self.spoke_counts.get_unchecked_mut(spoke_index) = 1;
                *self.free_hints.get_unchecked_mut(spoke_index) = 1 & (self.tick_allocation - 1);
            }
            self.timer_count += 1;
            return Ok(Self::timer_id_for_slot(spoke_index, 0));
        }

        if count < self.tick_allocation {
            let alloc = self.tick_allocation;
            let alloc_mask = alloc - 1;
            let start_hint = unsafe { *self.free_hints.get_unchecked(spoke_index) } & alloc_mask;
            for step in 0..alloc {
                let i = (start_hint + step) & alloc_mask;
                if in_active_spoke && i == reserved_slot {
                    continue;
                }
                let idx = tick_start_index + i;
                if unsafe { *self.wheel.get_unchecked(idx) } == Self::NULL_DEADLINE {
                    unsafe {
                        *self.wheel.get_unchecked_mut(idx) = deadline;
                        *self.spoke_counts.get_unchecked_mut(spoke_index) += 1;
                        *self.free_hints.get_unchecked_mut(spoke_index) = (i + 1) & alloc_mask;
                    }
                    self.timer_count += 1;
                    return Ok(Self::timer_id_for_slot(spoke_index, i));
                }
            }
        }

        let old_allocation = self.tick_allocation;
        self.increase_capacity()?;
        let new_tick_start = spoke_index << self.allocation_bits_to_shift;
        self.wheel[new_tick_start + old_allocation] = deadline;
        self.spoke_counts[spoke_index] += 1;
        self.free_hints[spoke_index] = (old_allocation + 1) & (self.tick_allocation - 1);
        self.timer_count += 1;

        Ok(Self::timer_id_for_slot(spoke_index, old_allocation))
    }

    /// Schedules a timer at `deadline`, panicking if capacity overflows or `deadline == NULL_DEADLINE`.
    #[inline]
    pub fn schedule_timer(&mut self, deadline: i64) -> i64 {
        self.try_schedule_timer(deadline)
            .expect("failed to schedule timer")
    }

    /// Cancels `timer_id` in O(1) time. Returns `true` if the slot held an active timer.
    #[inline]
    pub fn cancel_timer(&mut self, timer_id: i64) -> bool {
        let spoke_index = Self::spoke_index_from_id(timer_id);
        let tick_index = Self::tick_index_from_id(timer_id);
        if spoke_index >= 0
            && (spoke_index as usize) < self.ticks_per_wheel
            && tick_index >= 0
            && (tick_index as usize) < self.tick_allocation
        {
            let idx =
                ((spoke_index as usize) << self.allocation_bits_to_shift) + tick_index as usize;
            if self.wheel[idx] != Self::NULL_DEADLINE {
                self.wheel[idx] = Self::NULL_DEADLINE;
                self.spoke_counts[spoke_index as usize] -= 1;
                self.free_hints[spoke_index as usize] = tick_index as usize;
                self.timer_count -= 1;
                return true;
            }
        }
        false
    }

    /// Returns the deadline for `timer_id`, or `NULL_DEADLINE` if inactive/out of bounds.
    #[inline]
    pub fn deadline(&self, timer_id: i64) -> i64 {
        let spoke_index = Self::spoke_index_from_id(timer_id);
        let tick_index = Self::tick_index_from_id(timer_id);
        if spoke_index >= 0
            && (spoke_index as usize) < self.ticks_per_wheel
            && tick_index >= 0
            && (tick_index as usize) < self.tick_allocation
        {
            let idx =
                ((spoke_index as usize) << self.allocation_bits_to_shift) + tick_index as usize;
            return self.wheel[idx];
        }
        Self::NULL_DEADLINE
    }

    /// Clears all active timers without shrinking capacity or resetting `current_tick`.
    pub fn clear(&mut self) {
        if self.timer_count == 0 {
            return;
        }
        let alloc = self.tick_allocation;
        let shift = self.allocation_bits_to_shift;
        for (spoke, count) in self.spoke_counts.iter_mut().enumerate() {
            if *count > 0 {
                let start = spoke << shift;
                self.wheel[start..start + alloc].fill(Self::NULL_DEADLINE);
                *count = 0;
            }
            self.free_hints[spoke] = 0;
        }
        self.timer_count = 0;
    }

    /// Visits all active timers as `(deadline, timer_id)`.
    pub fn for_each<F>(&self, mut consumer: F)
    where
        F: FnMut(i64, i64),
    {
        let mut remaining = self.timer_count;
        if remaining == 0 {
            return;
        }
        let alloc = self.tick_allocation;
        let shift = self.allocation_bits_to_shift;
        for (spoke, &count) in self.spoke_counts.iter().enumerate() {
            if count == 0 {
                continue;
            }
            let start = spoke << shift;
            let mut found_in_spoke = 0u32;
            for (slot, &deadline) in self.wheel[start..start + alloc].iter().enumerate() {
                if deadline != Self::NULL_DEADLINE {
                    consumer(deadline, Self::timer_id_for_slot(spoke, slot));
                    found_in_spoke += 1;
                    remaining -= 1;
                    if remaining <= 0 {
                        return;
                    }
                    if found_in_spoke == count {
                        break;
                    }
                }
            }
        }
    }

    /// Polls at most one tick, expiring up to `expiry_limit` timers whose `deadline <= now`.
    ///
    /// The handler receives `(&mut DeadlineTimerWheel, time_unit, now, timer_id)` and returns
    /// `true` to accept expiry or `false` to abort expiry and restore the timer.
    pub fn poll<F>(&mut self, now: i64, expiry_limit: usize, mut handler: F) -> usize
    where
        F: FnMut(&mut DeadlineTimerWheel, TimeUnit, i64, i64) -> bool,
    {
        let mut timers_expired = 0usize;

        if self.timer_count > 0 {
            let spoke_index = (self.current_tick as usize) & self.tick_mask;
            if unsafe { *self.spoke_counts.get_unchecked(spoke_index) } == 0 {
                if expiry_limit > 0 && now >= self.current_tick_time0() {
                    self.current_tick = self.current_tick.wrapping_add(1);
                    self.poll_index = 0;
                }
                return 0;
            }
            let length = self.tick_allocation;
            let is_expired_tick = now >= self.current_tick_time0();
            let mut scope = PollScope::enter(self, is_expired_tick);

            let mut i = 0usize;
            while i < length && expiry_limit > timers_expired {
                let poll_idx = scope.poll_index;
                let wheel_index = (spoke_index << scope.allocation_bits_to_shift) + poll_idx;
                let deadline = unsafe { *scope.wheel.get_unchecked(wheel_index) };

                if deadline != Self::NULL_DEADLINE && now >= deadline {
                    unsafe {
                        *scope.wheel.get_unchecked_mut(wheel_index) = Self::NULL_DEADLINE;
                        *scope.spoke_counts.get_unchecked_mut(spoke_index) -= 1;
                        *scope.free_hints.get_unchecked_mut(spoke_index) = poll_idx;
                    }
                    scope.timer_count -= 1;
                    timers_expired += 1;
                    scope.active_poll_spoke = spoke_index;
                    scope.active_poll_slot = poll_idx;

                    let timer_id = Self::timer_id_for_slot(spoke_index, poll_idx);
                    let time_unit = scope.time_unit;
                    let accepted = handler(&mut scope, time_unit, now, timer_id);
                    scope.active_poll_spoke = usize::MAX;
                    scope.active_poll_slot = usize::MAX;
                    if !accepted {
                        let restore_idx =
                            (spoke_index << scope.allocation_bits_to_shift) + poll_idx;
                        if unsafe { *scope.wheel.get_unchecked(restore_idx) } == Self::NULL_DEADLINE
                        {
                            unsafe {
                                *scope.wheel.get_unchecked_mut(restore_idx) = deadline;
                                *scope.spoke_counts.get_unchecked_mut(spoke_index) += 1;
                            }
                            scope.timer_count += 1;
                        }
                        return timers_expired - 1;
                    }
                }

                scope.poll_index = if poll_idx + 1 >= length {
                    0
                } else {
                    poll_idx + 1
                };
                if unsafe { *scope.spoke_counts.get_unchecked(spoke_index) } == 0 {
                    break;
                }
                i += 1;
            }

            if expiry_limit > timers_expired && now >= scope.current_tick_time0() {
                scope.current_tick = scope.current_tick.wrapping_add(1);
                scope.poll_index = 0;
            }
        } else if now >= self.current_tick_time0() {
            self.current_tick = self.current_tick.wrapping_add(1);
            self.poll_index = 0;
        }

        timers_expired
    }

    #[cold]
    #[inline(never)]
    fn increase_capacity(&mut self) -> Result<(), AgronaError> {
        let new_allocation = self
            .tick_allocation
            .checked_shl(1)
            .ok_or_else(|| AgronaError::InvalidState("tick allocation overflow".to_string()))?;
        let new_len = self
            .ticks_per_wheel
            .checked_mul(new_allocation)
            .filter(|&n| n <= Self::MAX_WHEEL_SLOTS)
            .ok_or_else(|| {
                AgronaError::InvalidState(format!(
                    "could not increase capacity: ticks={}, allocation={}",
                    self.ticks_per_wheel, new_allocation
                ))
            })?;

        let old_allocation = self.tick_allocation;
        let old_shift = self.allocation_bits_to_shift;
        let new_shift = new_allocation.trailing_zeros();

        let mut new_wheel = vec![Self::NULL_DEADLINE; new_len];
        for (spoke, &count) in self.spoke_counts.iter().enumerate() {
            if count == 0 {
                self.free_hints[spoke] = 0;
                continue;
            }
            let old_start = spoke << old_shift;
            let new_start = spoke << new_shift;
            new_wheel[new_start..new_start + old_allocation]
                .copy_from_slice(&self.wheel[old_start..old_start + old_allocation]);
            if count as usize == old_allocation {
                self.free_hints[spoke] = old_allocation;
            }
        }

        self.wheel = new_wheel;
        self.tick_allocation = new_allocation;
        self.allocation_bits_to_shift = new_shift;
        Ok(())
    }
}
