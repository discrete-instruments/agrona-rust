use core::convert::Infallible;
use core::time::Duration;
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Instant;

use crate::buffer::{AtomicBuffer, UnsafeBuffer};
use crate::error::{AgronaError, Closeable};
use crate::io_util::{IoUtil, MapMode, MappedFile};

#[derive(Debug)]
enum MarkFileBacking {
    Mapped(MappedFile),
    Raw {
        buffer: UnsafeBuffer,
        read_only: bool,
    },
    Closed,
}

/// Shared-memory mark file used to detect active instances and signal readiness across processes,
/// matching `org.agrona.MarkFile`.
#[derive(Debug)]
pub struct MarkFile {
    version_field_offset: usize,
    timestamp_field_offset: usize,
    mark_file: PathBuf,
    backing: MarkFileBacking,
    is_closed: bool,
}

impl MarkFile {
    pub const ACTIVATION_IN_PROGRESS_TIMESTAMP: i64 = i64::MAX;

    pub fn validate_offsets(
        version_field_offset: usize,
        timestamp_field_offset: usize,
    ) -> Result<(), AgronaError> {
        if (version_field_offset & 3) != 0 {
            return Err(AgronaError::Unaligned(format!(
                "version_field_offset={version_field_offset} must be 4-byte aligned"
            )));
        }
        if (timestamp_field_offset & 7) != 0 {
            return Err(AgronaError::Unaligned(format!(
                "timestamp_field_offset={timestamp_field_offset} must be 8-byte aligned"
            )));
        }
        let version_end = version_field_offset.checked_add(4).ok_or_else(|| {
            AgronaError::InvalidArgument(format!(
                "version_field_offset={version_field_offset} + 4 overflows usize"
            ))
        })?;
        if timestamp_field_offset.checked_add(8).is_none() {
            return Err(AgronaError::InvalidArgument(format!(
                "timestamp_field_offset={timestamp_field_offset} + 8 overflows usize"
            )));
        }
        if version_end > timestamp_field_offset {
            return Err(AgronaError::InvalidArgument(format!(
                "version_field_offset={version_field_offset} + 4 must be <= timestamp_field_offset={timestamp_field_offset}"
            )));
        }
        Ok(())
    }

    /// Creates or opens a mark file in `directory`, checking for an active existing instance via
    /// `(now - timestamp) < timeout_ms` and claiming activation via CAS to `i64::MAX`.
    #[allow(clippy::too_many_arguments)]
    pub fn create_or_open<V, F>(
        directory: &Path,
        filename: &str,
        dir_delete_on_start: bool,
        mark_file_exists: bool,
        version_field_offset: usize,
        timestamp_field_offset: usize,
        total_file_length: usize,
        timeout_ms: i64,
        now_ms: i64,
        mut version_check: V,
        mut logger: F,
    ) -> Result<Self, AgronaError>
    where
        V: FnMut(i32) -> Result<(), AgronaError>,
        F: FnMut(&str),
    {
        Self::validate_offsets(version_field_offset, timestamp_field_offset)?;
        if total_file_length < timestamp_field_offset + 8 {
            return Err(AgronaError::InvalidArgument(format!(
                "total_file_length={total_file_length} < timestamp_field_offset + 8 ({})",
                timestamp_field_offset + 8
            )));
        }

        let mark_file = directory.join(filename);
        let should_pre_exist = if dir_delete_on_start || !mark_file_exists {
            Self::ensure_directory_exists(
                directory,
                &mark_file,
                dir_delete_on_start,
                version_field_offset,
                timestamp_field_offset,
                timeout_ms,
                now_ms,
                &mut version_check,
                &mut logger,
            )?;
            false
        } else {
            true
        };

        let mapped = Self::map_new_or_existing_mark_file(
            &mark_file,
            should_pre_exist,
            version_field_offset,
            timestamp_field_offset,
            total_file_length,
            timeout_ms,
            now_ms,
            version_check,
        )?;

        Ok(Self {
            version_field_offset,
            timestamp_field_offset,
            mark_file,
            backing: MarkFileBacking::Mapped(mapped),
            is_closed: false,
        })
    }

    /// Maps an existing mark file, polling up to `timeout_ms` for existence, version, and timestamp.
    #[allow(clippy::too_many_arguments)]
    pub fn map_existing<V, F>(
        directory: &Path,
        filename: &str,
        version_field_offset: usize,
        timestamp_field_offset: usize,
        timeout_ms: i64,
        mut current_time_ms: impl FnMut() -> i64,
        mut version_check: V,
        mut logger: F,
    ) -> Result<Self, AgronaError>
    where
        V: FnMut(i32) -> Result<(), AgronaError>,
        F: FnMut(&str),
    {
        Self::validate_offsets(version_field_offset, timestamp_field_offset)?;
        let mark_file = directory.join(filename);
        let deadline_ms = current_time_ms().saturating_add(timeout_ms);

        let mapped = Self::wait_for_file_mapping(
            &mark_file,
            timestamp_field_offset + 8,
            deadline_ms,
            &mut current_time_ms,
            &mut logger,
        )?;

        if mapped.capacity() < timestamp_field_offset + 8 {
            return Err(AgronaError::InvalidState(format!(
                "mark file capacity={} < required={}",
                mapped.capacity(),
                timestamp_field_offset + 8
            )));
        }

        let mut version = mapped.get_i32_volatile(version_field_offset);
        while version == 0 {
            if current_time_ms() > deadline_ms {
                return Err(AgronaError::InvalidState(
                    "timeout waiting for mark file version".to_string(),
                ));
            }
            thread::sleep(Duration::from_millis(1));
            version = mapped.get_i32_volatile(version_field_offset);
        }
        version_check(version)?;

        while mapped.get_i64_volatile(timestamp_field_offset) == 0 {
            if current_time_ms() > deadline_ms {
                return Err(AgronaError::InvalidState(
                    "timeout waiting for mark file timestamp".to_string(),
                ));
            }
            thread::sleep(Duration::from_millis(1));
        }

        Ok(Self {
            version_field_offset,
            timestamp_field_offset,
            mark_file,
            backing: MarkFileBacking::Mapped(mapped),
            is_closed: false,
        })
    }

    /// Wraps an already-constructed `MappedFile` taking ownership of its mapping.
    pub fn from_mapped(
        mapped: MappedFile,
        version_field_offset: usize,
        timestamp_field_offset: usize,
    ) -> Result<Self, AgronaError> {
        Self::validate_offsets(version_field_offset, timestamp_field_offset)?;
        if mapped.capacity() < timestamp_field_offset + 8 {
            return Err(AgronaError::InvalidArgument(
                "mapped file too small for mark file offsets".to_string(),
            ));
        }
        Ok(Self {
            version_field_offset,
            timestamp_field_offset,
            mark_file: PathBuf::new(),
            backing: MarkFileBacking::Mapped(mapped),
            is_closed: false,
        })
    }

    /// Wraps an already-constructed buffer without file mapping.
    pub fn from_buffer(
        buffer: UnsafeBuffer,
        version_field_offset: usize,
        timestamp_field_offset: usize,
    ) -> Result<Self, AgronaError> {
        Self::validate_offsets(version_field_offset, timestamp_field_offset)?;
        if buffer.capacity() < timestamp_field_offset + 8 {
            return Err(AgronaError::InvalidArgument(
                "buffer too small for mark file offsets".to_string(),
            ));
        }
        let read_only = !buffer.is_writable();
        Ok(Self {
            version_field_offset,
            timestamp_field_offset,
            mark_file: PathBuf::new(),
            backing: MarkFileBacking::Raw { buffer, read_only },
            is_closed: false,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn ensure_directory_exists<V, F>(
        directory: &Path,
        mark_file: &Path,
        dir_delete_on_start: bool,
        version_field_offset: usize,
        timestamp_field_offset: usize,
        timeout_ms: i64,
        now_ms: i64,
        version_check: &mut V,
        logger: &mut F,
    ) -> Result<(), AgronaError>
    where
        V: FnMut(i32) -> Result<(), AgronaError>,
        F: FnMut(&str),
    {
        Self::validate_offsets(version_field_offset, timestamp_field_offset)?;
        if directory.is_dir() {
            logger(&format!(
                "WARN: directory already exists: {}",
                directory.display()
            ));
            if !dir_delete_on_start && mark_file.exists() {
                let min_off = version_field_offset.min(timestamp_field_offset);
                let max_end = version_field_offset.max(timestamp_field_offset) + 8;
                let file_len =
                    usize::try_from(fs::metadata(mark_file)?.len()).unwrap_or(usize::MAX);
                if file_len >= max_end {
                    let mapped = IoUtil::map_existing_file_range(
                        mark_file,
                        MapMode::ReadWrite,
                        min_off,
                        max_end - min_off,
                    )?;
                    let rel_v = version_field_offset - min_off;
                    let rel_t = timestamp_field_offset - min_off;
                    let start = Instant::now();
                    if Self::is_active_with_clock(
                        &mapped,
                        rel_v,
                        rel_t,
                        timeout_ms,
                        || {
                            now_ms.saturating_add(
                                i64::try_from(start.elapsed().as_millis()).unwrap_or(i64::MAX),
                            )
                        },
                        version_check,
                    )? {
                        return Err(AgronaError::InvalidState(format!(
                            "active mark file detected: {}",
                            mark_file.display()
                        )));
                    }
                }
            }
            IoUtil::delete(directory, false)?;
        }

        fs::create_dir_all(directory)?;
        Ok(())
    }

    fn is_active_impl<B, V>(
        mapped: &B,
        version_field_offset: usize,
        timestamp_field_offset: usize,
        timeout_ms: i64,
        mut clock_ms: impl FnMut() -> i64,
        version_check: &mut V,
        allow_poll: bool,
    ) -> Result<bool, AgronaError>
    where
        B: AtomicBuffer + ?Sized,
        V: FnMut(i32) -> Result<(), AgronaError>,
    {
        Self::validate_offsets(version_field_offset, timestamp_field_offset)?;
        let required_end = timestamp_field_offset + 8;
        if mapped.capacity() < required_end || mapped.capacity() < version_field_offset + 4 {
            return Ok(false);
        }
        let mut version = mapped.get_i32_volatile(version_field_offset);
        if version == 0 {
            if mapped.get_i64_volatile(timestamp_field_offset)
                == Self::ACTIVATION_IN_PROGRESS_TIMESTAMP
            {
                return Ok(true);
            }
            if !allow_poll {
                return Err(AgronaError::InvalidState(
                    "mark file version is 0 (activation not complete)".to_string(),
                ));
            }
            let max_wait_ms = timeout_ms.max(0);
            let deadline_ms = clock_ms().saturating_add(max_wait_ms);
            let wall_start = Instant::now();
            let wall_limit = Duration::from_millis(u64::try_from(max_wait_ms).unwrap_or(u64::MAX));
            while version == 0 {
                if mapped.get_i64_volatile(timestamp_field_offset)
                    == Self::ACTIVATION_IN_PROGRESS_TIMESTAMP
                {
                    return Ok(true);
                }
                if clock_ms() >= deadline_ms || wall_start.elapsed() >= wall_limit {
                    return Err(AgronaError::InvalidState(
                        "timed out waiting for mark file version to become non-zero".to_string(),
                    ));
                }
                thread::sleep(Duration::from_millis(1));
                version = mapped.get_i32_volatile(version_field_offset);
            }
        }
        version_check(version)?;
        let ts = mapped.get_i64_volatile(timestamp_field_offset);
        Ok((clock_ms().saturating_sub(ts)) <= timeout_ms)
    }

    pub fn is_active_with_clock<B, V>(
        mapped: &B,
        version_field_offset: usize,
        timestamp_field_offset: usize,
        timeout_ms: i64,
        clock_ms: impl FnMut() -> i64,
        version_check: &mut V,
    ) -> Result<bool, AgronaError>
    where
        B: AtomicBuffer + ?Sized,
        V: FnMut(i32) -> Result<(), AgronaError>,
    {
        Self::is_active_impl(
            mapped,
            version_field_offset,
            timestamp_field_offset,
            timeout_ms,
            clock_ms,
            version_check,
            true,
        )
    }

    pub fn is_active<B, V>(
        mapped: &B,
        version_field_offset: usize,
        timestamp_field_offset: usize,
        timeout_ms: i64,
        now_ms: i64,
        version_check: &mut V,
    ) -> Result<bool, AgronaError>
    where
        B: AtomicBuffer + ?Sized,
        V: FnMut(i32) -> Result<(), AgronaError>,
    {
        Self::is_active_impl(
            mapped,
            version_field_offset,
            timestamp_field_offset,
            timeout_ms,
            || now_ms,
            version_check,
            false,
        )
    }

    fn map_mark_file_handle(
        file: &File,
        _mark_file: &Path,
        len: usize,
    ) -> Result<MappedFile, AgronaError> {
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            MappedFile::map_fd(file.as_raw_fd(), MapMode::ReadWrite, 0, len)
                .map_err(AgronaError::from)
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            MappedFile::map_handle(file.as_raw_handle(), MapMode::ReadWrite, 0, len)
                .map_err(AgronaError::from)
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = file;
            IoUtil::map_existing_file_range(_mark_file, MapMode::ReadWrite, 0, len)
                .map_err(AgronaError::from)
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn map_new_or_existing_mark_file<V>(
        mark_file: &Path,
        should_pre_exist: bool,
        version_field_offset: usize,
        timestamp_field_offset: usize,
        total_file_length: usize,
        timeout_ms: i64,
        now_ms: i64,
        mut version_check: V,
    ) -> Result<MappedFile, AgronaError>
    where
        V: FnMut(i32) -> Result<(), AgronaError>,
    {
        Self::validate_offsets(version_field_offset, timestamp_field_offset)?;
        if total_file_length < timestamp_field_offset + 8 {
            return Err(AgronaError::InvalidArgument(format!(
                "total_file_length={total_file_length} < timestamp_field_offset + 8 ({})",
                timestamp_field_offset + 8
            )));
        }

        let mut opts = OpenOptions::new();
        opts.read(true).write(true);
        if !should_pre_exist {
            opts.create_new(true);
        }
        let file = opts.open(mark_file)?;

        let result = (|| -> Result<MappedFile, AgronaError> {
            let current_len = usize::try_from(file.metadata()?.len()).map_err(|_| {
                AgronaError::InvalidArgument("mark file length overflows usize".to_string())
            })?;

            let mapped = if should_pre_exist {
                if current_len < timestamp_field_offset + 8 {
                    return Err(AgronaError::InvalidState(
                        "existing mark file too small".to_string(),
                    ));
                }
                let m = Self::map_mark_file_handle(&file, mark_file, current_len)?;
                let version = m.get_i32_volatile(version_field_offset);
                version_check(version)?;
                let ts = m.get_i64_volatile(timestamp_field_offset);
                // Strict `<` matching Java `MarkFile.mapNewOrExistingMarkFile`.
                if (now_ms.saturating_sub(ts)) < timeout_ms {
                    return Err(AgronaError::InvalidState(format!(
                        "active mark file detected: {}",
                        mark_file.display()
                    )));
                }
                if !m.compare_and_set_i64(
                    timestamp_field_offset,
                    ts,
                    Self::ACTIVATION_IN_PROGRESS_TIMESTAMP,
                ) {
                    return Err(AgronaError::InvalidState(
                        "concurrent mark file activation detected".to_string(),
                    ));
                }
                if current_len < total_file_length {
                    drop(m);
                    file.set_len(total_file_length as u64)?;
                    Self::map_mark_file_handle(&file, mark_file, total_file_length)?
                } else {
                    m
                }
            } else {
                let map_len = total_file_length.max(current_len);
                if current_len < total_file_length {
                    file.set_len(total_file_length as u64)?;
                }
                Self::map_mark_file_handle(&file, mark_file, map_len)?
            };

            let map_len = mapped.capacity();
            let touch_start = if should_pre_exist { current_len } else { 0 };
            if touch_start < map_len {
                let mut offset = touch_start;
                while offset < map_len {
                    mapped.put_u8_plain(offset, 0);
                    offset = offset.saturating_add(4096);
                }
                mapped.put_u8_plain(map_len - 1, 0);
            }

            Ok(mapped)
        })();

        if result.is_err() && !should_pre_exist {
            drop(file);
            let _ = fs::remove_file(mark_file);
        }
        result
    }

    pub fn wait_for_file_mapping<F>(
        mark_file: &Path,
        min_length: usize,
        deadline_ms: i64,
        current_time_ms: &mut impl FnMut() -> i64,
        logger: &mut F,
    ) -> Result<MappedFile, AgronaError>
    where
        F: FnMut(&str),
    {
        loop {
            if let Ok(meta) = fs::metadata(mark_file) {
                let len = usize::try_from(meta.len()).unwrap_or(usize::MAX);
                if len >= min_length && len >= 12 {
                    break;
                }
            }
            if current_time_ms() > deadline_ms {
                return Err(AgronaError::InvalidState(format!(
                    "mark file did not appear within timeout: {}",
                    mark_file.display()
                )));
            }
            logger(&format!("waiting for mark file: {}", mark_file.display()));
            thread::sleep(Duration::from_millis(16));
        }

        IoUtil::map_existing_file(mark_file, MapMode::ReadWrite).map_err(AgronaError::from)
    }

    /// Creates or deletes the `<service_dir>/<link_filename>` pointing to `actual_file`'s parent
    /// canonical path (written as US-ASCII with no trailing newline).
    pub fn ensure_mark_file_link(
        service_dir: &Path,
        actual_file: &Path,
        link_filename: &str,
    ) -> io::Result<()> {
        if link_filename.is_empty()
            || Path::new(link_filename).file_name() != Some(OsStr::new(link_filename))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "link_filename must be a single file name without path separators",
            ));
        }
        let canonical_service = fs::canonicalize(service_dir)?;
        let actual_parent = actual_file
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let canonical_actual_parent = fs::canonicalize(actual_parent)?;
        let link_file = canonical_service.join(link_filename);

        if canonical_service == canonical_actual_parent {
            let _ = IoUtil::delete_if_exists(&link_file)?;
        } else {
            let ascii_bytes: Vec<u8> = canonical_actual_parent
                .to_string_lossy()
                .chars()
                .map(|c| if c.is_ascii() { c as u8 } else { b'?' })
                .collect();
            let mut f = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&link_file)?;
            f.write_all(&ascii_bytes)?;
        }
        Ok(())
    }

    #[inline]
    fn active_buffer(&self) -> &dyn AtomicBuffer {
        assert!(!self.is_closed, "mark file is closed");
        match &self.backing {
            MarkFileBacking::Mapped(mapped) => mapped,
            MarkFileBacking::Raw { buffer, .. } => buffer,
            MarkFileBacking::Closed => unreachable!(),
        }
    }

    #[inline]
    fn writable_buffer(&self) -> &dyn AtomicBuffer {
        assert!(!self.is_closed, "mark file is closed");
        match &self.backing {
            MarkFileBacking::Mapped(mapped) => {
                assert!(mapped.is_writable(), "mark file mapping is read-only");
                mapped
            }
            MarkFileBacking::Raw { buffer, read_only } => {
                assert!(
                    !*read_only && buffer.is_writable(),
                    "mark file buffer is read-only"
                );
                buffer
            }
            MarkFileBacking::Closed => unreachable!(),
        }
    }

    #[inline]
    pub fn signal_ready(&self, version: i32) {
        self.writable_buffer()
            .put_i32_release(self.version_field_offset, version);
    }

    #[inline]
    pub fn version_volatile(&self) -> i32 {
        self.active_buffer()
            .get_i32_volatile(self.version_field_offset)
    }

    #[inline]
    pub fn version_plain(&self) -> i32 {
        self.version_weak()
    }

    #[inline]
    pub fn version_weak(&self) -> i32 {
        self.active_buffer()
            .get_i32_plain(self.version_field_offset)
    }

    #[inline]
    pub fn timestamp_release(&self, timestamp_ms: i64) {
        self.writable_buffer()
            .put_i64_release(self.timestamp_field_offset, timestamp_ms);
    }

    #[inline]
    pub fn timestamp_ordered(&self, timestamp_ms: i64) {
        self.timestamp_release(timestamp_ms);
    }

    #[inline]
    pub fn timestamp_volatile(&self) -> i64 {
        self.active_buffer()
            .get_i64_volatile(self.timestamp_field_offset)
    }

    #[inline]
    pub fn timestamp_plain(&self) -> i64 {
        self.timestamp_weak()
    }

    #[inline]
    pub fn timestamp_weak(&self) -> i64 {
        self.active_buffer()
            .get_i64_plain(self.timestamp_field_offset)
    }

    #[inline]
    pub fn mapped_file(&self) -> Option<&MappedFile> {
        match &self.backing {
            MarkFileBacking::Mapped(mapped) => Some(mapped),
            _ => None,
        }
    }

    #[inline]
    pub fn parent_directory(&self) -> Option<&Path> {
        self.mark_file
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
    }

    #[inline]
    pub fn buffer(&self) -> &dyn AtomicBuffer {
        self.active_buffer()
    }

    /// Returns a non-owning `UnsafeBuffer` view into this mark file's backing storage.
    ///
    /// # Safety
    /// The returned `UnsafeBuffer` must not outlive `self` or be used after `close()`.
    #[inline]
    pub unsafe fn as_unsafe_buffer(&self) -> UnsafeBuffer {
        assert!(!self.is_closed, "mark file is closed");
        match &self.backing {
            MarkFileBacking::Mapped(mapped) => unsafe { mapped.as_unsafe_buffer() },
            MarkFileBacking::Raw { buffer, .. } => *buffer,
            MarkFileBacking::Closed => unreachable!(),
        }
    }

    #[inline]
    pub fn mark_file_path(&self) -> &Path {
        &self.mark_file
    }

    #[inline]
    pub fn is_closed(&self) -> bool {
        self.is_closed
    }

    pub fn close(&mut self) {
        if !self.is_closed {
            self.is_closed = true;
            self.backing = MarkFileBacking::Closed;
        }
    }

    pub fn delete_directory(&mut self, ignore_failures: bool) -> io::Result<()> {
        self.close();
        if let Some(parent) = self.mark_file.parent() {
            if !parent.as_os_str().is_empty() {
                return IoUtil::delete(parent, ignore_failures);
            }
        }
        Ok(())
    }
}

impl Closeable for MarkFile {
    type Error = Infallible;

    fn close(&mut self) -> Result<(), Self::Error> {
        self.close();
        Ok(())
    }
}

impl Drop for MarkFile {
    fn drop(&mut self) {
        self.close();
    }
}
