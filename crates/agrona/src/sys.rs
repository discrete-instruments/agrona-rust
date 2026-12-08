#![allow(dead_code)]

//! Minimal POSIX FFI bindings with zero external crate dependencies.

#[cfg(unix)]
pub mod unix {
    use core::ffi::{c_int, c_long, c_void};

    #[cfg(any(target_pointer_width = "64", target_vendor = "apple"))]
    pub type OffT = i64;
    #[cfg(not(any(target_pointer_width = "64", target_vendor = "apple")))]
    pub type OffT = isize;

    #[cfg(target_vendor = "apple")]
    pub mod consts {
        pub const PROT_NONE: i32 = 0x00;
        pub const PROT_READ: i32 = 0x01;
        pub const PROT_WRITE: i32 = 0x02;
        pub const MAP_SHARED: i32 = 0x0001;
        pub const MAP_PRIVATE: i32 = 0x0002;
        pub const MS_ASYNC: i32 = 0x0001;
        pub const MS_SYNC: i32 = 0x0010;
        pub const _SC_PAGESIZE: i32 = 29;
        pub const _SC_NPROCESSORS_CONF: i32 = 57;
        pub const SIGHUP: i32 = 1;
        pub const SIGINT: i32 = 2;
        pub const SIGTERM: i32 = 15;
        pub const EINTR: i32 = 4;
        pub const EAGAIN: i32 = 35;
        pub const EINVAL: i32 = 22;
        pub const F_GETFL: i32 = 3;
        pub const F_SETFL: i32 = 4;
        pub const O_NONBLOCK: i32 = 0x0004;
        pub const SA_RESTART: i32 = 0x0002;
        pub const CLOCK_REALTIME: i32 = 0;
        pub const CLOCK_MONOTONIC: i32 = 6;
    }

    #[cfg(target_os = "linux")]
    pub mod consts {
        pub const PROT_NONE: i32 = 0x00;
        pub const PROT_READ: i32 = 0x01;
        pub const PROT_WRITE: i32 = 0x02;
        pub const MAP_SHARED: i32 = 0x0001;
        pub const MAP_PRIVATE: i32 = 0x0002;
        pub const MS_ASYNC: i32 = 1;
        pub const MS_SYNC: i32 = 4;
        pub const _SC_PAGESIZE: i32 = 30;
        pub const _SC_NPROCESSORS_CONF: i32 = 83;
        pub const SIGHUP: i32 = 1;
        pub const SIGINT: i32 = 2;
        pub const SIGTERM: i32 = 15;
        pub const EINTR: i32 = 4;
        pub const EAGAIN: i32 = 11;
        pub const EINVAL: i32 = 22;
        pub const F_GETFL: i32 = 3;
        pub const F_SETFL: i32 = 4;
        #[cfg(any(target_arch = "mips", target_arch = "mips64"))]
        pub const O_NONBLOCK: i32 = 0x0080;
        #[cfg(any(target_arch = "powerpc", target_arch = "powerpc64", target_arch = "sparc64"))]
        pub const O_NONBLOCK: i32 = 0x0800;
        #[cfg(not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_arch = "powerpc",
            target_arch = "powerpc64",
            target_arch = "sparc64"
        )))]
        pub const O_NONBLOCK: i32 = 0x0800;
        pub const SA_RESTART: i32 = 0x1000_0000;
        pub const CLOCK_REALTIME: i32 = 0;
        pub const CLOCK_MONOTONIC: i32 = 1;
    }

    #[cfg(any(target_os = "freebsd", target_os = "dragonfly"))]
    pub mod consts {
        pub const PROT_NONE: i32 = 0x00;
        pub const PROT_READ: i32 = 0x01;
        pub const PROT_WRITE: i32 = 0x02;
        pub const MAP_SHARED: i32 = 0x0001;
        pub const MAP_PRIVATE: i32 = 0x0002;
        pub const MS_ASYNC: i32 = 0x0001;
        pub const MS_SYNC: i32 = 0x0000;
        pub const _SC_PAGESIZE: i32 = 47;
        pub const _SC_NPROCESSORS_CONF: i32 = 57;
        pub const SIGHUP: i32 = 1;
        pub const SIGINT: i32 = 2;
        pub const SIGTERM: i32 = 15;
        pub const EINTR: i32 = 4;
        pub const EAGAIN: i32 = 35;
        pub const EINVAL: i32 = 22;
        pub const F_GETFL: i32 = 3;
        pub const F_SETFL: i32 = 4;
        pub const O_NONBLOCK: i32 = 0x0004;
        pub const SA_RESTART: i32 = 0x0002;
        pub const CLOCK_REALTIME: i32 = 0;
        pub const CLOCK_MONOTONIC: i32 = 4;
    }

    #[cfg(any(target_os = "openbsd", target_os = "netbsd"))]
    pub mod consts {
        pub const PROT_NONE: i32 = 0x00;
        pub const PROT_READ: i32 = 0x01;
        pub const PROT_WRITE: i32 = 0x02;
        pub const MAP_SHARED: i32 = 0x0001;
        pub const MAP_PRIVATE: i32 = 0x0002;
        pub const MS_ASYNC: i32 = 0x0001;
        pub const MS_SYNC: i32 = 0x0004;
        pub const _SC_PAGESIZE: i32 = 28;
        pub const _SC_NPROCESSORS_CONF: i32 = 502;
        pub const SIGHUP: i32 = 1;
        pub const SIGINT: i32 = 2;
        pub const SIGTERM: i32 = 15;
        pub const EINTR: i32 = 4;
        pub const EAGAIN: i32 = 35;
        pub const EINVAL: i32 = 22;
        pub const F_GETFL: i32 = 3;
        pub const F_SETFL: i32 = 4;
        pub const O_NONBLOCK: i32 = 0x0004;
        pub const SA_RESTART: i32 = 0x0002;
        pub const CLOCK_REALTIME: i32 = 0;
        pub const CLOCK_MONOTONIC: i32 = 3;
    }

    #[cfg(not(any(
        target_vendor = "apple",
        target_os = "linux",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "openbsd",
        target_os = "netbsd"
    )))]
    pub mod consts {
        pub const PROT_NONE: i32 = 0x00;
        pub const PROT_READ: i32 = 0x01;
        pub const PROT_WRITE: i32 = 0x02;
        pub const MAP_SHARED: i32 = 0x0001;
        pub const MAP_PRIVATE: i32 = 0x0002;
        pub const MS_ASYNC: i32 = 1;
        pub const MS_SYNC: i32 = 4;
        pub const _SC_PAGESIZE: i32 = 30;
        pub const _SC_NPROCESSORS_CONF: i32 = 83;
        pub const SIGHUP: i32 = 1;
        pub const SIGINT: i32 = 2;
        pub const SIGTERM: i32 = 15;
        pub const EINTR: i32 = 4;
        pub const EAGAIN: i32 = 11;
        pub const EINVAL: i32 = 22;
        pub const F_GETFL: i32 = 3;
        pub const F_SETFL: i32 = 4;
        pub const O_NONBLOCK: i32 = 0x0800;
        pub const SA_RESTART: i32 = 0x0002;
        pub const CLOCK_REALTIME: i32 = 0;
        pub const CLOCK_MONOTONIC: i32 = 1;
    }

    pub use consts::*;
    pub const MAP_FAILED: *mut c_void = usize::MAX as *mut c_void;

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct Timespec {
        pub tv_sec: i64,
        pub tv_nsec: c_long,
    }

    pub type SighandlerT = extern "C" fn(c_int);

    #[cfg(target_vendor = "apple")]
    #[repr(C)]
    pub struct SigAction {
        pub sa_handler: usize,
        pub sa_mask: u32,
        pub sa_flags: c_int,
    }

    #[cfg(target_os = "linux")]
    #[repr(C)]
    pub struct SigAction {
        pub sa_handler: usize,
        pub sa_mask: [u64; 16],
        pub sa_flags: c_int,
        pub sa_restorer: usize,
    }

    extern "C" {
        pub fn mmap(
            addr: *mut c_void,
            len: usize,
            prot: c_int,
            flags: c_int,
            fd: c_int,
            offset: OffT,
        ) -> *mut c_void;
        pub fn munmap(addr: *mut c_void, len: usize) -> c_int;
        pub fn msync(addr: *mut c_void, len: usize, flags: c_int) -> c_int;
        pub fn sysconf(name: c_int) -> c_long;
        pub fn pipe(fds: *mut c_int) -> c_int;
        pub fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
        pub fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
        pub fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
        pub fn close(fd: c_int) -> c_int;
        pub fn signal(sig: c_int, handler: SighandlerT) -> usize;
        pub fn getpid() -> c_int;
        pub fn clock_gettime(clk_id: c_int, tp: *mut Timespec) -> c_int;
        #[cfg(target_vendor = "apple")]
        pub fn __error() -> *mut c_int;
        #[cfg(target_os = "linux")]
        pub fn __errno_location() -> *mut c_int;
        #[cfg(any(target_vendor = "apple", target_os = "linux"))]
        pub fn sigaction(
            sig: c_int,
            act: *const SigAction,
            oldact: *mut SigAction,
        ) -> c_int;
    }

    #[inline]
    pub unsafe fn last_errno() -> i32 {
        #[cfg(target_vendor = "apple")]
        {
            *__error()
        }
        #[cfg(target_os = "linux")]
        {
            *__errno_location()
        }
        #[cfg(not(any(target_vendor = "apple", target_os = "linux")))]
        {
            std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
        }
    }

    #[inline]
    pub unsafe fn set_errno(val: i32) {
        #[cfg(target_vendor = "apple")]
        {
            *__error() = val;
        }
        #[cfg(target_os = "linux")]
        {
            *__errno_location() = val;
        }
        #[cfg(not(any(target_vendor = "apple", target_os = "linux")))]
        {
            let _ = val;
        }
    }

    #[cfg(target_os = "linux")]
    extern "C" {
        pub fn sched_setaffinity(pid: c_int, cpusetsize: usize, mask: *const usize) -> c_int;
        pub fn sched_getaffinity(pid: c_int, cpusetsize: usize, mask: *mut usize) -> c_int;
    }
}
