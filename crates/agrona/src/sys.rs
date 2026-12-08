#![allow(dead_code)]

//! Minimal POSIX FFI bindings with zero external crate dependencies.

#[cfg(unix)]
pub mod unix {
    use core::ffi::c_void;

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
    }

    #[cfg(not(any(target_vendor = "apple", target_os = "linux")))]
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
    }

    pub use consts::*;
    pub const MAP_FAILED: *mut c_void = usize::MAX as *mut c_void;

    pub type SighandlerT = extern "C" fn(i32);

    extern "C" {
        pub fn mmap(
            addr: *mut c_void,
            len: usize,
            prot: i32,
            flags: i32,
            fd: i32,
            offset: i64,
        ) -> *mut c_void;
        pub fn munmap(addr: *mut c_void, len: usize) -> i32;
        pub fn msync(addr: *mut c_void, len: usize, flags: i32) -> i32;
        pub fn sysconf(name: i32) -> i64;
        pub fn pipe(fds: *mut i32) -> i32;
        pub fn read(fd: i32, buf: *mut c_void, count: usize) -> isize;
        pub fn write(fd: i32, buf: *const c_void, count: usize) -> isize;
        pub fn close(fd: i32) -> i32;
        pub fn signal(sig: i32, handler: SighandlerT) -> usize;
        pub fn getpid() -> i32;
    }

    #[cfg(target_os = "linux")]
    extern "C" {
        pub fn sched_setaffinity(pid: i32, cpusetsize: usize, mask: *const usize) -> i32;
        pub fn sched_getaffinity(pid: i32, cpusetsize: usize, mask: *mut usize) -> i32;
    }
}
