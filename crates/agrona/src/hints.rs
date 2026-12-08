use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

pub const DISABLE_ON_SPIN_WAIT_PROP_NAME: &str = "agrona.hints.disable.onSpinWait";

static SPIN_WAIT_ENABLED: OnceLock<AtomicBool> = OnceLock::new();

fn enabled_flag() -> &'static AtomicBool {
    SPIN_WAIT_ENABLED.get_or_init(|| {
        let disabled = std::env::var("AGRONA_DISABLE_ON_SPIN_WAIT")
            .map(|v| v == "true")
            .unwrap_or(false);
        AtomicBool::new(!disabled)
    })
}

/// CPU spin-wait hint matching `org.agrona.hints.ThreadHints`.
pub struct ThreadHints;

impl ThreadHints {
    pub const DISABLE_ON_SPIN_WAIT_PROP_NAME: &'static str = DISABLE_ON_SPIN_WAIT_PROP_NAME;

    #[inline(always)]
    pub fn on_spin_wait() {
        if enabled_flag().load(Ordering::Relaxed) {
            core::hint::spin_loop();
        }
    }

    #[inline]
    pub fn set_spin_wait_enabled(enabled: bool) {
        enabled_flag().store(enabled, Ordering::Relaxed);
    }

    #[inline]
    pub fn is_spin_wait_enabled() -> bool {
        enabled_flag().load(Ordering::Relaxed)
    }
}
