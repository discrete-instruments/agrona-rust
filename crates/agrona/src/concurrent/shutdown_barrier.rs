use core::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use core::time::Duration;
use std::io::{self, Write};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

struct BarrierInner {
    signaled: AtomicBool,
    wait_done: Mutex<bool>,
    wait_cv: Condvar,
    close_done: Mutex<bool>,
    close_cv: Condvar,
    handler: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

static BARRIERS: OnceLock<Mutex<Vec<Arc<BarrierInner>>>> = OnceLock::new();

fn registry() -> &'static Mutex<Vec<Arc<BarrierInner>>> {
    BARRIERS.get_or_init(|| Mutex::new(Vec::new()))
}

/// Process-wide shutdown coordination barrier matching
/// `org.agrona.concurrent.ShutdownSignalBarrier`.
pub struct ShutdownSignalBarrier {
    inner: Arc<BarrierInner>,
}

impl ShutdownSignalBarrier {
    pub fn new() -> Self {
        Self::create(None)
    }

    pub fn with_handler<F>(handler: F) -> Self
    where
        F: FnOnce() + Send + 'static,
    {
        Self::create(Some(Box::new(handler)))
    }

    fn create(handler: Option<Box<dyn FnOnce() + Send>>) -> Self {
        let inner = Arc::new(BarrierInner {
            signaled: AtomicBool::new(false),
            wait_done: Mutex::new(false),
            wait_cv: Condvar::new(),
            close_done: Mutex::new(false),
            close_cv: Condvar::new(),
            handler: Mutex::new(handler),
        });
        let mut reg = registry().lock().expect("poisoned barrier registry");
        reg.push(Arc::clone(&inner));
        Self { inner }
    }

    /// Signals this barrier, waking any waiting thread and invoking its handler once.
    pub fn signal(&self) {
        Self::signal_inner(&self.inner);
    }

    fn signal_inner(inner: &Arc<BarrierInner>) {
        if inner
            .signaled
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            {
                let mut reg = registry().lock().expect("poisoned barrier registry");
                reg.retain(|b| !Arc::ptr_eq(b, inner));
            }
            {
                let mut done = inner.wait_done.lock().expect("poisoned wait_done");
                *done = true;
                inner.wait_cv.notify_all();
            }
            if let Some(cb) = inner.handler.lock().expect("poisoned handler").take() {
                cb();
            }
        }
    }

    /// Signals and clears all currently registered barriers, propagating the first panic if any
    /// handler panics.
    pub fn signal_all() {
        let snapshot: Vec<Arc<BarrierInner>> = {
            let mut reg = registry().lock().expect("poisoned barrier registry");
            core::mem::take(&mut *reg)
        };
        let mut first_panic: Option<Box<dyn core::any::Any + Send>> = None;
        for inner in snapshot {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                Self::signal_inner(&inner);
            }));
            if let Err(p) = res {
                if first_panic.is_none() {
                    first_panic = Some(p);
                }
            }
        }
        if let Some(p) = first_panic {
            std::panic::resume_unwind(p);
        }
    }

    /// Unregisters this barrier without signaling it.
    pub fn remove(&self) {
        let mut reg = registry().lock().expect("poisoned barrier registry");
        reg.retain(|b| !Arc::ptr_eq(b, &self.inner));
    }

    /// Blocks until [`Self::signal`] or [`Self::signal_all`] is called.
    pub fn await_signal(&self) {
        let mut done = self.inner.wait_done.lock().expect("poisoned wait_done");
        while !*done {
            done = self.inner.wait_cv.wait(done).expect("poisoned wait_cv");
        }
    }

    /// Waits up to `timeout` for this barrier to be signaled, returning `true` if signaled.
    pub fn await_timeout(&self, timeout: Duration) -> bool {
        let (guard, _) = self
            .inner
            .wait_cv
            .wait_timeout_while(
                self.inner.wait_done.lock().expect("poisoned wait_done"),
                timeout,
                |done| !*done,
            )
            .expect("poisoned wait_cv");
        *guard
    }

    #[inline]
    pub fn is_signaled(&self) -> bool {
        self.inner.signaled.load(Ordering::SeqCst)
    }

    /// Signals this barrier and marks it closed (waking [`Self::await_termination`]).
    pub fn close(&self) {
        struct CloseGuard<'a>(&'a BarrierInner);
        impl Drop for CloseGuard<'_> {
            fn drop(&mut self) {
                let mut closed = self.0.close_done.lock().expect("poisoned close_done");
                *closed = true;
                self.0.close_cv.notify_all();
            }
        }
        let _guard = CloseGuard(&self.inner);
        Self::signal_inner(&self.inner);
    }

    /// Waits for every barrier in `barriers` to be closed, printing warnings on timeout.
    pub fn await_termination(
        barriers: &[&ShutdownSignalBarrier],
        timeout: Duration,
        out: &mut impl Write,
    ) {
        let mut completed = 0usize;
        while completed < barriers.len() {
            let b = &barriers[completed].inner;
            let (guard, _) = b
                .close_cv
                .wait_timeout_while(
                    b.close_done.lock().expect("poisoned close_done"),
                    timeout,
                    |closed| !*closed,
                )
                .expect("poisoned close_cv");
            if *guard {
                completed += 1;
            } else {
                let _ = writeln!(
                    out,
                    "WARN: ShutdownSignalBarrier hasn't terminated in {} seconds! Did you forget to call `close()` on it?",
                    timeout.as_secs()
                );
            }
        }
    }

    /// Installs async-signal-safe POSIX `SIGINT`/`SIGTERM` hooks using a self-pipe that triggers
    /// [`Self::signal_all`] when a signal arrives.
    pub fn install_os_signal_hooks() -> io::Result<()> {
        #[cfg(unix)]
        {
            static HOOKS_INSTALLED: OnceLock<()> = OnceLock::new();
            static SIGNAL_WRITE_FD: AtomicI32 = AtomicI32::new(-1);

            extern "C" fn os_signal_handler(_sig: i32) {
                let fd = SIGNAL_WRITE_FD.load(Ordering::Relaxed);
                if fd >= 0 {
                    let byte: u8 = 1;
                    unsafe {
                        let _ = crate::sys::unix::write(
                            fd,
                            &byte as *const u8 as *const core::ffi::c_void,
                            1,
                        );
                    }
                }
            }

            if HOOKS_INSTALLED.get().is_some() {
                return Ok(());
            }

            let mut fds = [0i32; 2];
            if unsafe { crate::sys::unix::pipe(fds.as_mut_ptr()) } != 0 {
                return Err(io::Error::last_os_error());
            }
            let read_fd = fds[0];
            let write_fd = fds[1];
            SIGNAL_WRITE_FD.store(write_fd, Ordering::Release);

            std::thread::Builder::new()
                .name("ShutdownSignalBarrier".to_string())
                .spawn(move || {
                    let mut buf = [0u8; 1];
                    loop {
                        let n = unsafe {
                            crate::sys::unix::read(
                                read_fd,
                                buf.as_mut_ptr() as *mut core::ffi::c_void,
                                1,
                            )
                        };
                        if n > 0 {
                            let _ = std::panic::catch_unwind(ShutdownSignalBarrier::signal_all);
                        } else if n == 0 {
                            break;
                        }
                    }
                    unsafe {
                        let _ = crate::sys::unix::close(read_fd);
                    }
                })?;

            unsafe {
                let _ = crate::sys::unix::signal(crate::sys::unix::SIGINT, os_signal_handler);
                let _ = crate::sys::unix::signal(crate::sys::unix::SIGTERM, os_signal_handler);
            }
            let _ = HOOKS_INSTALLED.set(());
            Ok(())
        }
        #[cfg(not(unix))]
        {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "OS signal hooks are only supported on Unix",
            ))
        }
    }
}

impl Default for ShutdownSignalBarrier {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for ShutdownSignalBarrier {
    fn drop(&mut self) {
        self.close();
    }
}
