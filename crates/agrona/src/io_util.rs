use core::ops::Deref;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicU8, Ordering};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::buffer::{AtomicBuffer, DirectBuffer, MutableDirectBuffer, UnsafeBuffer};
use crate::error::ErrorHandler;

pub const BLOCK_SIZE: usize = 4 * 1024;
const ATOMIC_ALIGNMENT: usize = 8;
static ZERO_BLOCK: [u8; BLOCK_SIZE] = [0u8; BLOCK_SIZE];
static PAGE_SIZE: OnceLock<usize> = OnceLock::new();
#[cfg(windows)]
static ALLOC_GRANULARITY: OnceLock<usize> = OnceLock::new();

#[cfg(unix)]
#[inline]
fn os_page_size() -> usize {
    *PAGE_SIZE.get_or_init(|| {
        let ps = unsafe { crate::sys::unix::sysconf(crate::sys::unix::_SC_PAGESIZE) };
        if ps <= 0 || !(ps as usize).is_power_of_two() {
            BLOCK_SIZE
        } else {
            ps as usize
        }
    })
}

#[cfg(windows)]
#[inline]
fn os_page_size() -> usize {
    *PAGE_SIZE.get_or_init(|| unsafe {
        let mut info: crate::sys::windows::SystemInfo = core::mem::zeroed();
        crate::sys::windows::GetSystemInfo(&mut info);
        let ps = info.page_size as usize;
        if ps == 0 || !ps.is_power_of_two() {
            BLOCK_SIZE
        } else {
            ps
        }
    })
}

#[cfg(not(any(unix, windows)))]
#[inline]
fn os_page_size() -> usize {
    BLOCK_SIZE
}

#[cfg(windows)]
#[inline]
fn os_allocation_granularity() -> usize {
    *ALLOC_GRANULARITY.get_or_init(|| unsafe {
        let mut info: crate::sys::windows::SystemInfo = core::mem::zeroed();
        crate::sys::windows::GetSystemInfo(&mut info);
        let gran = info.allocation_granularity as usize;
        if gran == 0 || !gran.is_power_of_two() {
            65_536
        } else {
            gran
        }
    })
}

/// Virtual-memory access pattern hints for [`MappedFile::advise`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryAdvice {
    Normal,
    Random,
    Sequential,
    WillNeed,
    DontNeed,
    HugePage,
    NoHugePage,
    DontDump,
}

/// Mapping access mode for [`IoUtil`] memory-mapped files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapMode {
    ReadOnly,
    ReadWrite,
    Private,
}

/// Safe RAII POSIX `mmap` wrapper implementing [`DirectBuffer`], [`MutableDirectBuffer`],
/// and [`AtomicBuffer`].
#[derive(Debug)]
pub struct MappedFile {
    mapping_ptr: NonNull<u8>,
    mapping_len: usize,
    user_ptr: NonNull<u8>,
    user_len: usize,
    read_only: bool,
}

unsafe impl Send for MappedFile {}
unsafe impl Sync for MappedFile {}

impl MappedFile {
    /// Returns an `UnsafeBuffer` view over the mapped region.
    ///
    /// # Safety
    ///
    /// The returned `UnsafeBuffer` does not carry a lifetime tying it to `self`.
    /// Caller must ensure `self` outlives all uses of the returned `UnsafeBuffer`
    /// and never write through the view when `self.is_read_only()` is `true`.
    #[inline]
    pub unsafe fn as_unsafe_buffer(&self) -> UnsafeBuffer {
        UnsafeBuffer::from_raw_parts(self.user_ptr.as_ptr(), self.user_len)
    }

    #[inline]
    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// Flushes dirty pages back to the underlying file using `msync`.
    pub fn flush(&self, synchronous: bool) -> io::Result<()> {
        if self.mapping_len == 0 {
            return Ok(());
        }
        #[cfg(unix)]
        {
            let flags = if synchronous {
                crate::sys::unix::MS_SYNC
            } else {
                crate::sys::unix::MS_ASYNC
            };
            let rc = unsafe {
                crate::sys::unix::msync(
                    self.mapping_ptr.as_ptr() as *mut core::ffi::c_void,
                    self.mapping_len,
                    flags,
                )
            };
            if rc != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
        #[cfg(windows)]
        {
            let rc = unsafe {
                crate::sys::windows::FlushViewOfFile(
                    self.user_ptr.as_ptr() as *const core::ffi::c_void,
                    self.user_len,
                )
            };
            if rc == 0 {
                return Err(io::Error::last_os_error());
            }
            let _ = synchronous;
            Ok(())
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = synchronous;
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "msync is only supported on Unix and Windows",
            ))
        }
    }

    /// Faults every OS page in the mapped region into memory via relaxed reads, eliminating
    /// minor page faults on latency-critical threads.
    pub fn pre_touch(&self) {
        if self.user_len == 0 {
            return;
        }
        let step = os_page_size();
        let ptr = self.user_ptr.as_ptr();
        let mut off = 0usize;
        while off < self.user_len {
            let b = unsafe { (&*(ptr.add(off) as *const AtomicU8)).load(Ordering::Relaxed) };
            core::hint::black_box(b);
            off = off.saturating_add(step);
        }
        let tail = unsafe { (&*(ptr.add(self.user_len - 1) as *const AtomicU8)).load(Ordering::Relaxed) };
        core::hint::black_box(tail);
    }

    /// Faults every OS page as writable via relaxed no-op `fetch_or(0)`, preventing CoW/dirty
    /// page faults on first write without disturbing existing bytes.
    pub fn pre_touch_write(&self) {
        self.assert_writable();
        if self.user_len == 0 {
            return;
        }
        let step = os_page_size();
        let ptr = self.user_ptr.as_ptr();
        let mut off = 0usize;
        while off < self.user_len {
            unsafe { (&*(ptr.add(off) as *const AtomicU8)).fetch_or(0, Ordering::Relaxed) };
            off = off.saturating_add(step);
        }
        unsafe {
            (&*(ptr.add(self.user_len - 1) as *const AtomicU8)).fetch_or(0, Ordering::Relaxed)
        };
    }

    /// Supplies virtual-memory access pattern advice (`madvise` on Unix). Returns `Ok(())` when
    /// an optional platform hint (`HugePage`, `NoHugePage`, `DontDump`) is not available on this OS.
    pub fn advise(&self, advice: MemoryAdvice) -> io::Result<()> {
        if self.mapping_len == 0 {
            return Ok(());
        }
        #[cfg(unix)]
        {
            let raw_advice = match advice {
                MemoryAdvice::Normal => Some(crate::sys::unix::MADV_NORMAL),
                MemoryAdvice::Random => Some(crate::sys::unix::MADV_RANDOM),
                MemoryAdvice::Sequential => Some(crate::sys::unix::MADV_SEQUENTIAL),
                MemoryAdvice::WillNeed => Some(crate::sys::unix::MADV_WILLNEED),
                MemoryAdvice::DontNeed => Some(crate::sys::unix::MADV_DONTNEED),
                #[cfg(all(
                    target_os = "linux",
                    not(any(target_arch = "mips", target_arch = "mips64", target_arch = "xtensa"))
                ))]
                MemoryAdvice::HugePage => Some(crate::sys::unix::MADV_HUGEPAGE),
                #[cfg(all(
                    target_os = "linux",
                    not(any(target_arch = "mips", target_arch = "mips64", target_arch = "xtensa"))
                ))]
                MemoryAdvice::NoHugePage => Some(crate::sys::unix::MADV_NOHUGEPAGE),
                #[cfg(all(
                    target_os = "linux",
                    not(any(target_arch = "mips", target_arch = "mips64", target_arch = "xtensa"))
                ))]
                MemoryAdvice::DontDump => Some(crate::sys::unix::MADV_DONTDUMP),
                #[cfg(not(all(
                    target_os = "linux",
                    not(any(target_arch = "mips", target_arch = "mips64", target_arch = "xtensa"))
                )))]
                MemoryAdvice::HugePage | MemoryAdvice::NoHugePage | MemoryAdvice::DontDump => None,
            };
            if let Some(code) = raw_advice {
                let rc = unsafe {
                    crate::sys::unix::madvise(
                        self.mapping_ptr.as_ptr() as *mut core::ffi::c_void,
                        self.mapping_len,
                        code,
                    )
                };
                if rc != 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        }
        #[cfg(not(unix))]
        {
            let _ = advice;
            Ok(())
        }
    }

    /// Pins the mapped region in physical RAM (`mlock` on Unix, `VirtualLock` on Windows).
    pub fn lock_memory(&self) -> io::Result<()> {
        if self.mapping_len == 0 {
            return Ok(());
        }
        #[cfg(unix)]
        {
            let rc = unsafe {
                crate::sys::unix::mlock(
                    self.mapping_ptr.as_ptr() as *const core::ffi::c_void,
                    self.mapping_len,
                )
            };
            if rc != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
        #[cfg(windows)]
        {
            let rc = unsafe {
                crate::sys::windows::VirtualLock(
                    self.mapping_ptr.as_ptr() as *const core::ffi::c_void,
                    self.mapping_len,
                )
            };
            if rc == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
        #[cfg(not(any(unix, windows)))]
        {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "mlock is only supported on Unix and Windows",
            ))
        }
    }

    /// Unlocks previously pinned memory (`munlock` on Unix, `VirtualUnlock` on Windows).
    pub fn unlock_memory(&self) -> io::Result<()> {
        if self.mapping_len == 0 {
            return Ok(());
        }
        #[cfg(unix)]
        {
            let rc = unsafe {
                crate::sys::unix::munlock(
                    self.mapping_ptr.as_ptr() as *const core::ffi::c_void,
                    self.mapping_len,
                )
            };
            if rc != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
        #[cfg(windows)]
        {
            let rc = unsafe {
                crate::sys::windows::VirtualUnlock(
                    self.mapping_ptr.as_ptr() as *const core::ffi::c_void,
                    self.mapping_len,
                )
            };
            if rc == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
        #[cfg(not(any(unix, windows)))]
        {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "munlock is only supported on Unix and Windows",
            ))
        }
    }

    #[cfg(unix)]
    pub(crate) fn map_fd(
        fd: std::os::unix::io::RawFd,
        mode: MapMode,
        offset: usize,
        length: usize,
    ) -> io::Result<Self> {
        let read_only = mode == MapMode::ReadOnly;
        if length == 0 {
            // SAFETY: `ATOMIC_ALIGNMENT` is a non-zero power of 2 (8).
            let dangling = unsafe { NonNull::new_unchecked(ATOMIC_ALIGNMENT as *mut u8) };
            return Ok(Self {
                mapping_ptr: dangling,
                mapping_len: 0,
                user_ptr: dangling,
                user_len: 0,
                read_only,
            });
        }

        let page_size = os_page_size();
        let aligned_offset = offset & !(page_size - 1);
        let delta = offset - aligned_offset;
        let mapping_len = length
            .checked_add(delta)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "mmap length overflow"))?;

        let (prot, flags) = match mode {
            MapMode::ReadOnly => (crate::sys::unix::PROT_READ, crate::sys::unix::MAP_SHARED),
            MapMode::ReadWrite => (
                crate::sys::unix::PROT_READ | crate::sys::unix::PROT_WRITE,
                crate::sys::unix::MAP_SHARED,
            ),
            MapMode::Private => (
                crate::sys::unix::PROT_READ | crate::sys::unix::PROT_WRITE,
                crate::sys::unix::MAP_PRIVATE,
            ),
        };

        let raw = unsafe {
            crate::sys::unix::mmap(
                core::ptr::null_mut(),
                mapping_len,
                prot,
                flags,
                fd,
                aligned_offset as i64,
            )
        };
        if raw == crate::sys::unix::MAP_FAILED || raw.is_null() {
            return Err(io::Error::last_os_error());
        }

        let mapping_ptr = unsafe { NonNull::new_unchecked(raw as *mut u8) };
        let user_ptr = unsafe { NonNull::new_unchecked((raw as *mut u8).add(delta)) };

        Ok(Self {
            mapping_ptr,
            mapping_len,
            user_ptr,
            user_len: length,
            read_only,
        })
    }

    #[cfg(windows)]
    pub(crate) fn map_handle(
        handle: std::os::windows::io::RawHandle,
        mode: MapMode,
        offset: usize,
        length: usize,
    ) -> io::Result<Self> {
        let read_only = mode == MapMode::ReadOnly;
        if length == 0 {
            // SAFETY: `ATOMIC_ALIGNMENT` is a non-zero power of 2 (8).
            let dangling = unsafe { NonNull::new_unchecked(ATOMIC_ALIGNMENT as *mut u8) };
            return Ok(Self {
                mapping_ptr: dangling,
                mapping_len: 0,
                user_ptr: dangling,
                user_len: 0,
                read_only,
            });
        }

        let gran = os_allocation_granularity();
        let aligned_offset = offset & !(gran - 1);
        let delta = offset - aligned_offset;
        let mapping_len = length
            .checked_add(delta)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "mmap length overflow"))?;

        let (protect, access) = match mode {
            MapMode::ReadOnly => (
                crate::sys::windows::PAGE_READONLY,
                crate::sys::windows::FILE_MAP_READ,
            ),
            MapMode::ReadWrite => (
                crate::sys::windows::PAGE_READWRITE,
                crate::sys::windows::FILE_MAP_WRITE,
            ),
            MapMode::Private => (
                crate::sys::windows::PAGE_WRITECOPY,
                crate::sys::windows::FILE_MAP_COPY,
            ),
        };

        let mapping = unsafe {
            crate::sys::windows::CreateFileMappingW(
                handle as crate::sys::windows::Handle,
                core::ptr::null(),
                protect,
                0,
                0,
                core::ptr::null(),
            )
        };
        if mapping.is_null() {
            return Err(io::Error::last_os_error());
        }

        let off_u64 = aligned_offset as u64;
        let view = unsafe {
            crate::sys::windows::MapViewOfFile(
                mapping,
                access,
                (off_u64 >> 32) as crate::sys::windows::Dword,
                off_u64 as crate::sys::windows::Dword,
                mapping_len,
            )
        };
        if view.is_null() {
            let err = io::Error::last_os_error();
            unsafe {
                let _ = crate::sys::windows::CloseHandle(mapping);
            }
            return Err(err);
        }
        unsafe {
            let _ = crate::sys::windows::CloseHandle(mapping);
        }

        let mapping_ptr = unsafe { NonNull::new_unchecked(view as *mut u8) };
        let user_ptr = unsafe { NonNull::new_unchecked((view as *mut u8).add(delta)) };

        Ok(Self {
            mapping_ptr,
            mapping_len,
            user_ptr,
            user_len: length,
            read_only,
        })
    }
}

impl Drop for MappedFile {
    fn drop(&mut self) {
        #[cfg(unix)]
        if self.mapping_len > 0 {
            unsafe {
                let _ = crate::sys::unix::munmap(
                    self.mapping_ptr.as_ptr() as *mut core::ffi::c_void,
                    self.mapping_len,
                );
            }
        }
        #[cfg(windows)]
        if self.mapping_len > 0 {
            unsafe {
                let _ = crate::sys::windows::UnmapViewOfFile(
                    self.mapping_ptr.as_ptr() as *const core::ffi::c_void,
                );
            }
        }
    }
}

impl DirectBuffer for MappedFile {
    #[inline]
    fn capacity(&self) -> usize {
        self.user_len
    }

    #[inline]
    fn as_ptr(&self) -> *const u8 {
        self.user_ptr.as_ptr()
    }
}

impl MutableDirectBuffer for MappedFile {
    #[inline]
    fn as_mut_ptr(&mut self) -> *mut u8 {
        assert!(!self.read_only, "cannot mutably access a ReadOnly MappedFile");
        self.user_ptr.as_ptr()
    }
}

impl AtomicBuffer for MappedFile {
    #[inline]
    fn raw_ptr(&self) -> *mut u8 {
        self.user_ptr.as_ptr()
    }

    #[inline]
    fn assert_writable(&self) {
        assert!(!self.read_only, "cannot mutably access a ReadOnly MappedFile");
    }
}

impl AsRef<[u8]> for MappedFile {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl Deref for MappedFile {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        self.as_slice()
    }
}

/// File system, temporary directory, and memory-mapped file utilities matching `org.agrona.IoUtil`.
pub struct IoUtil;

impl IoUtil {
    pub const BLOCK_SIZE: usize = BLOCK_SIZE;

    /// Returns the cached operating-system virtual memory page size in bytes.
    #[inline]
    pub fn page_size() -> usize {
        os_page_size()
    }

    /// Fills `[position .. position + length]` of `file` with `value` in 4096-byte blocks.
    pub fn fill(file: &mut File, position: u64, mut length: usize, value: u8) -> io::Result<()> {
        let custom_block;
        let block: &[u8; BLOCK_SIZE] = if value == 0 {
            &ZERO_BLOCK
        } else {
            custom_block = [value; BLOCK_SIZE];
            &custom_block
        };

        file.seek(SeekFrom::Start(position))?;
        while length > 0 {
            let chunk = length.min(BLOCK_SIZE);
            file.write_all(&block[..chunk])?;
            length -= chunk;
        }
        Ok(())
    }

    /// Recursively deletes `path`, never following symlinks (`NOFOLLOW_LINKS`).
    pub fn delete(path: &Path, ignore_failures: bool) -> io::Result<()> {
        match fs::symlink_metadata(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => {
                if ignore_failures {
                    Ok(())
                } else {
                    Err(e)
                }
            }
            Ok(meta) => {
                if meta.file_type().is_dir() {
                    let entries = match fs::read_dir(path) {
                        Ok(entries) => entries,
                        Err(e) => {
                            return if ignore_failures { Ok(()) } else { Err(e) };
                        }
                    };
                    for entry in entries {
                        match entry {
                            Ok(ent) => {
                                Self::delete(&ent.path(), ignore_failures)?;
                            }
                            Err(e) if !ignore_failures => return Err(e),
                            Err(_) => {}
                        }
                    }
                    match fs::remove_dir(path) {
                        Ok(()) => Ok(()),
                        Err(e) if ignore_failures || e.kind() == io::ErrorKind::NotFound => Ok(()),
                        Err(e) => Err(e),
                    }
                } else {
                    match fs::remove_file(path) {
                        Ok(()) => Ok(()),
                        Err(e) if ignore_failures || e.kind() == io::ErrorKind::NotFound => Ok(()),
                        Err(e) => Err(e),
                    }
                }
            }
        }
    }

    pub fn delete_with_handler(path: &Path, error_handler: &dyn ErrorHandler) {
        if let Err(err) = Self::delete(path, false) {
            error_handler.on_error(&err);
        }
    }

    pub fn delete_if_exists(path: &Path) -> io::Result<bool> {
        match fs::symlink_metadata(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
            Ok(meta) => {
                if meta.file_type().is_dir() {
                    fs::remove_dir(path)?;
                } else {
                    fs::remove_file(path)?;
                }
                Ok(true)
            }
        }
    }

    pub fn delete_if_exists_with_handler(path: &Path, error_handler: &dyn ErrorHandler) -> bool {
        match Self::delete_if_exists(path) {
            Ok(deleted) => deleted,
            Err(err) => {
                error_handler.on_error(&err);
                false
            }
        }
    }

    pub fn ensure_directory_exists(directory: &Path, label: &str) -> io::Result<()> {
        if !directory.exists() {
            fs::create_dir_all(directory).map_err(|e| {
                io::Error::new(
                    e.kind(),
                    format!("could not create {label} directory {}: {e}", directory.display()),
                )
            })?;
        } else if !directory.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{label} path {} exists and is not a directory", directory.display()),
            ));
        }
        Ok(())
    }

    pub fn ensure_directory_is_recreated<F>(
        directory: &Path,
        label: &str,
        mut callback: F,
    ) -> io::Result<()>
    where
        F: FnMut(&Path, &str),
    {
        if directory.exists() {
            Self::delete(directory, false)?;
            callback(directory, label);
        }
        fs::create_dir_all(directory)
    }

    pub fn create_empty_file(
        file: &Path,
        length: u64,
        fill_with_zeros: bool,
    ) -> io::Result<File> {
        if let Some(parent) = file.parent() {
            if !parent.as_os_str().is_empty() {
                Self::ensure_directory_exists(parent, "parent")?;
            }
        }
        let mut f = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(file)?;
        f.set_len(length)?;
        if fill_with_zeros && length > 0 {
            Self::fill(&mut f, 0, length as usize, 0)?;
        }
        Ok(f)
    }

    /// Creates a brand-new file (`create_new`), sizes it to `length`, maps it read/write, and
    /// optionally faults in every 4096-byte page with a zero byte.
    pub fn map_new_file(
        file: &Path,
        length: usize,
        fill_with_zeros: bool,
    ) -> io::Result<MappedFile> {
        if let Some(parent) = file.parent() {
            if !parent.as_os_str().is_empty() {
                Self::ensure_directory_exists(parent, "parent")?;
            }
        }
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(file)?;
        f.set_len(length as u64)?;

        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            let mapped = MappedFile::map_fd(f.as_raw_fd(), MapMode::ReadWrite, 0, length)?;
            drop(f);
            if fill_with_zeros && length > 0 {
                let mut pos = 0usize;
                while pos < length {
                    mapped.put_u8_plain(pos, 0);
                    pos += BLOCK_SIZE;
                }
            }
            Ok(mapped)
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            let mapped = MappedFile::map_handle(f.as_raw_handle(), MapMode::ReadWrite, 0, length)?;
            drop(f);
            if fill_with_zeros && length > 0 {
                let mut pos = 0usize;
                while pos < length {
                    mapped.put_u8_plain(pos, 0);
                    pos += BLOCK_SIZE;
                }
            }
            Ok(mapped)
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = fill_with_zeros;
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "mmap is only supported on Unix and Windows",
            ))
        }
    }

    pub fn map_existing_file(file: &Path, mode: MapMode) -> io::Result<MappedFile> {
        Self::check_file_exists(file)?;
        let len = fs::metadata(file)?.len() as usize;
        Self::map_existing_file_range(file, mode, 0, len)
    }

    pub fn map_existing_file_range(
        file: &Path,
        mode: MapMode,
        offset: usize,
        length: usize,
    ) -> io::Result<MappedFile> {
        Self::check_file_exists(file)?;
        let mut opts = OpenOptions::new();
        opts.read(true);
        if mode != MapMode::ReadOnly {
            opts.write(true);
        }
        let f = opts.open(file)?;
        if mode == MapMode::ReadWrite {
            let required_len = offset
                .checked_add(length)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "mmap length overflow"))?
                as u64;
            if f.metadata()?.len() < required_len {
                f.set_len(required_len)?;
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            MappedFile::map_fd(f.as_raw_fd(), mode, offset, length)
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            MappedFile::map_handle(f.as_raw_handle(), mode, offset, length)
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (f, offset, length);
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "mmap is only supported on Unix and Windows",
            ))
        }
    }

    pub fn check_file_exists(file: &Path) -> io::Result<()> {
        if !file.exists() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("file does not exist: {}", file.display()),
            ));
        }
        Ok(())
    }

    pub fn tmp_dir_name() -> String {
        let mut dir: PathBuf = std::env::temp_dir();
        let mut s = dir.to_string_lossy().into_owned();
        if !s.ends_with(std::path::MAIN_SEPARATOR) {
            dir.push("");
            s = dir.to_string_lossy().into_owned();
            if !s.ends_with(std::path::MAIN_SEPARATOR) {
                s.push(std::path::MAIN_SEPARATOR);
            }
        }
        s
    }

    pub fn remove_trailing_slashes(s: &mut String) {
        while s.len() > 1 && (s.ends_with('/') || s.ends_with('\\')) {
            s.pop();
        }
    }
}
