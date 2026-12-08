use core::sync::atomic::{AtomicU8, Ordering};

pub const DISABLE_ON_SPIN_WAIT_PROP_NAME: &str = "org.agrona.hints.disable.onSpinWait";

// 0 = uninitialized, 1 = disabled, 2 = enabled
static SPIN_WAIT_STATE: AtomicU8 = AtomicU8::new(0);

#[cold]
#[inline(never)]
fn init_spin_wait_state() -> u8 {
    #[cfg(feature = "std")]
    let disabled = std::env::var(DISABLE_ON_SPIN_WAIT_PROP_NAME)
        .or_else(|_| std::env::var("AGRONA_DISABLE_ON_SPIN_WAIT"))
        .map(|v| v == "true")
        .unwrap_or(false);
    #[cfg(not(feature = "std"))]
    let disabled = false;
    let val = if disabled { 1 } else { 2 };
    match SPIN_WAIT_STATE.compare_exchange(0, val, Ordering::Relaxed, Ordering::Relaxed) {
        Ok(_) => val,
        Err(existing) => existing,
    }
}

#[cold]
#[inline(never)]
fn init_and_spin() {
    if init_spin_wait_state() == 2 {
        core::hint::spin_loop();
    }
}

/// CPU spin-wait hint matching `org.agrona.hints.ThreadHints`.
pub struct ThreadHints;

impl ThreadHints {
    pub const DISABLE_ON_SPIN_WAIT_PROP_NAME: &'static str = DISABLE_ON_SPIN_WAIT_PROP_NAME;

    #[inline(always)]
    pub fn on_spin_wait() {
        let state = SPIN_WAIT_STATE.load(Ordering::Relaxed);
        if state == 2 {
            core::hint::spin_loop();
        } else if state == 0 {
            init_and_spin();
        }
    }

    #[inline]
    pub fn set_spin_wait_enabled(enabled: bool) {
        SPIN_WAIT_STATE.store(if enabled { 2 } else { 1 }, Ordering::Relaxed);
    }

    #[inline]
    pub fn is_spin_wait_enabled() -> bool {
        let mut state = SPIN_WAIT_STATE.load(Ordering::Relaxed);
        if state == 0 {
            state = init_spin_wait_state();
        }
        state == 2
    }
}
