#[cfg(unix)]
use core::sync::atomic::AtomicI32;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use std::io::{self, Write};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

struct BarrierState {
    wait_done: bool,
    close_done: bool,
    handler: Option<Box<dyn FnOnce() + Send>>,
}

struct BarrierInner {
    signaled: AtomicBool,
    removed: AtomicBool,
    state: Mutex<BarrierState>,
    wait_cv: Condvar,
    close_cv: Condvar,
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
            removed: AtomicBool::new(false),
            state: Mutex::new(BarrierState {
                wait_done: false,
                close_done: false,
                handler,
            }),
            wait_cv: Condvar::new(),
            close_cv: Condvar::new(),
        });
        let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
        reg.push(Arc::clone(&inner));
        Self { inner }
    }

    /// Signals this barrier, waking any waiting thread and invoking its handler once.
    pub fn signal(&self) {
        Self::signal_inner(&self.inner, false);
    }

    fn signal_inner(inner: &Arc<BarrierInner>, skip_registry_remove: bool) {
        if inner
            .signaled
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            if !skip_registry_remove {
                let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
                reg.retain(|b| !Arc::ptr_eq(b, inner));
            }
            let cb = {
                let mut st = inner.state.lock().unwrap_or_else(|e| e.into_inner());
                st.wait_done = true;
                inner.wait_cv.notify_all();
                st.handler.take()
            };
            if let Some(cb) = cb {
                cb();
            }
        }
    }

    /// Signals and clears all currently registered barriers, propagating the first panic if any
    /// handler panics.
    pub fn signal_all() {
        let snapshot: Vec<Arc<BarrierInner>> = {
            let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
            core::mem::take(&mut *reg)
        };
        let mut first_panic: Option<Box<dyn core::any::Any + Send>> = None;
        for inner in snapshot {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                Self::signal_inner(&inner, true);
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

    /// Unregisters this barrier without signaling it; dropping it afterward will not invoke the
    /// shutdown handler.
    pub fn remove(&self) {
        self.inner.removed.store(true, Ordering::Release);
        let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
        reg.retain(|b| !Arc::ptr_eq(b, &self.inner));
    }

    /// Blocks until [`Self::signal`] or [`Self::signal_all`] is called.
    pub fn await_signal(&self) {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        while !st.wait_done {
            st = self
                .inner
                .wait_cv
                .wait(st)
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Waits up to `timeout` for this barrier to be signaled, returning `true` if signaled.
    pub fn await_timeout(&self, timeout: Duration) -> bool {
        let (guard, _) = self
            .inner
            .wait_cv
            .wait_timeout_while(
                self.inner.state.lock().unwrap_or_else(|e| e.into_inner()),
                timeout,
                |st| !st.wait_done,
            )
            .unwrap_or_else(|e| e.into_inner());
        guard.wait_done
    }

    #[inline]
    pub fn is_signaled(&self) -> bool {
        self.inner.signaled.load(Ordering::Acquire)
    }

    /// Signals this barrier and marks it closed (waking [`Self::await_termination`]).
    pub fn close(&self) {
        struct CloseGuard<'a>(&'a BarrierInner);
        impl Drop for CloseGuard<'_> {
            fn drop(&mut self) {
                let mut st = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
                st.close_done = true;
                self.0.close_cv.notify_all();
            }
        }
        let _guard = CloseGuard(&self.inner);
        Self::signal_inner(&self.inner, false);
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
            if timeout.is_zero() {
                let st = b.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.close_done {
                    completed += 1;
                } else {
                    let _ = writeln!(
                        out,
                        "WARN: ShutdownSignalBarrier hasn't terminated in 0 seconds! Did you forget to call `close()` on it?"
                    );
                    let _st = b
                        .close_cv
                        .wait_while(st, |st| !st.close_done)
                        .unwrap_or_else(|e| e.into_inner());
                    completed += 1;
                }
                continue;
            }
            let (guard, _) = b
                .close_cv
                .wait_timeout_while(
                    b.state.lock().unwrap_or_else(|e| e.into_inner()),
                    timeout,
                    |st| !st.close_done,
                )
                .unwrap_or_else(|e| e.into_inner());
            if guard.close_done {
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

    /// Installs async-signal-safe POSIX `SIGINT`/`SIGTERM` hooks using a non-blocking self-pipe
    /// that triggers [`Self::signal_all`] when a signal arrives.
    pub fn install_os_signal_hooks() -> io::Result<()> {
        #[cfg(unix)]
        {
            static HOOK_INIT: Mutex<bool> = Mutex::new(false);
            static SIGNAL_WRITE_FD: AtomicI32 = AtomicI32::new(-1);

            extern "C" fn os_signal_handler(_sig: i32) {
                let fd = SIGNAL_WRITE_FD.load(Ordering::Relaxed);
                if fd >= 0 {
                    let byte: u8 = 1;
                    unsafe {
                        let saved = crate::sys::unix::last_errno();
                        let _ = crate::sys::unix::write(
                            fd,
                            &byte as *const u8 as *const core::ffi::c_void,
                            1,
                        );
                        crate::sys::unix::set_errno(saved);
                    }
                }
            }

            let mut initialized = HOOK_INIT.lock().unwrap_or_else(|e| e.into_inner());
            if *initialized {
                return Ok(());
            }

            let mut fds = [0i32; 2];
            if unsafe { crate::sys::unix::pipe(fds.as_mut_ptr()) } != 0 {
                return Err(io::Error::last_os_error());
            }
            let read_fd = fds[0];
            let write_fd = fds[1];

            let close_pipe = || unsafe {
                let _ = crate::sys::unix::close(read_fd);
                let _ = crate::sys::unix::close(write_fd);
            };

            // Mark both pipe ends FD_CLOEXEC and the write end O_NONBLOCK.
            for &fd in &[read_fd, write_fd] {
                let fd_flags = unsafe { crate::sys::unix::fcntl(fd, crate::sys::unix::F_GETFD, 0) };
                if fd_flags < 0
                    || unsafe {
                        crate::sys::unix::fcntl(
                            fd,
                            crate::sys::unix::F_SETFD,
                            fd_flags | crate::sys::unix::FD_CLOEXEC,
                        )
                    } < 0
                {
                    let err = io::Error::last_os_error();
                    close_pipe();
                    return Err(err);
                }
            }

            let fl_flags =
                unsafe { crate::sys::unix::fcntl(write_fd, crate::sys::unix::F_GETFL, 0) };
            if fl_flags < 0
                || unsafe {
                    crate::sys::unix::fcntl(
                        write_fd,
                        crate::sys::unix::F_SETFL,
                        fl_flags | crate::sys::unix::O_NONBLOCK,
                    )
                } < 0
            {
                let err = io::Error::last_os_error();
                close_pipe();
                return Err(err);
            }

            SIGNAL_WRITE_FD.store(write_fd, Ordering::Release);

            let install_res: io::Result<()> = (|| {
                #[cfg(any(
                    target_vendor = "apple",
                    all(
                        target_os = "linux",
                        any(
                            target_arch = "x86_64",
                            target_arch = "aarch64",
                            target_arch = "x86",
                            target_arch = "arm",
                            target_arch = "riscv64",
                            target_arch = "riscv32",
                            target_arch = "powerpc64",
                            target_arch = "powerpc"
                        ),
                        not(target_env = "uclibc")
                    )
                ))]
                unsafe {
                    let mut sa: crate::sys::unix::SigAction = core::mem::zeroed();
                    sa.sa_handler = os_signal_handler as *const () as usize;
                    sa.sa_flags = crate::sys::unix::SA_RESTART;
                    if crate::sys::unix::sigaction(
                        crate::sys::unix::SIGINT,
                        &sa,
                        core::ptr::null_mut(),
                    ) != 0
                        || crate::sys::unix::sigaction(
                            crate::sys::unix::SIGTERM,
                            &sa,
                            core::ptr::null_mut(),
                        ) != 0
                    {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                }
                #[cfg(not(any(
                    target_vendor = "apple",
                    all(
                        target_os = "linux",
                        any(
                            target_arch = "x86_64",
                            target_arch = "aarch64",
                            target_arch = "x86",
                            target_arch = "arm",
                            target_arch = "riscv64",
                            target_arch = "riscv32",
                            target_arch = "powerpc64",
                            target_arch = "powerpc"
                        ),
                        not(target_env = "uclibc")
                    )
                )))]
                unsafe {
                    if crate::sys::unix::signal(crate::sys::unix::SIGINT, os_signal_handler)
                        == usize::MAX
                        || crate::sys::unix::signal(crate::sys::unix::SIGTERM, os_signal_handler)
                            == usize::MAX
                    {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                }
            })();

            if let Err(err) = install_res {
                SIGNAL_WRITE_FD.store(-1, Ordering::Release);
                close_pipe();
                return Err(err);
            }

            if let Err(err) = std::thread::Builder::new()
                .name("ShutdownSignalBarrier".to_string())
                .spawn(move || {
                    let mut buf = [0u8; 64];
                    loop {
                        let n = unsafe {
                            crate::sys::unix::read(
                                read_fd,
                                buf.as_mut_ptr() as *mut core::ffi::c_void,
                                buf.len(),
                            )
                        };
                        if n > 0 {
                            let _ = std::panic::catch_unwind(ShutdownSignalBarrier::signal_all);
                        } else if n == 0
                            || unsafe { crate::sys::unix::last_errno() } != crate::sys::unix::EINTR
                        {
                            break;
                        }
                    }
                    SIGNAL_WRITE_FD.store(-1, Ordering::Release);
                    unsafe {
                        let _ = crate::sys::unix::close(read_fd);
                    }
                })
            {
                SIGNAL_WRITE_FD.store(-1, Ordering::Release);
                close_pipe();
                return Err(err);
            }

            *initialized = true;
            Ok(())
        }
        #[cfg(windows)]
        {
            static HOOK_INIT: Mutex<bool> = Mutex::new(false);

            unsafe extern "system" fn console_ctrl_handler(
                ctrl_type: crate::sys::windows::Dword,
            ) -> crate::sys::windows::Bool {
                match ctrl_type {
                    crate::sys::windows::CTRL_C_EVENT
                    | crate::sys::windows::CTRL_BREAK_EVENT
                    | crate::sys::windows::CTRL_CLOSE_EVENT
                    | crate::sys::windows::CTRL_SHUTDOWN_EVENT => {
                        let _ = std::panic::catch_unwind(ShutdownSignalBarrier::signal_all);
                        1
                    }
                    _ => 0,
                }
            }

            let mut initialized = HOOK_INIT
                .lock()
                .expect("poisoned ShutdownSignalBarrier init");
            if *initialized {
                return Ok(());
            }
            if unsafe { crate::sys::windows::SetConsoleCtrlHandler(Some(console_ctrl_handler), 1) }
                == 0
            {
                return Err(io::Error::last_os_error());
            }
            *initialized = true;
            Ok(())
        }
        #[cfg(not(any(unix, windows)))]
        {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "OS signal hooks are only supported on Unix and Windows",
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
        if self.inner.removed.load(Ordering::Acquire) {
            let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            st.close_done = true;
            self.inner.close_cv.notify_all();
        } else {
            self.close();
        }
    }
}
