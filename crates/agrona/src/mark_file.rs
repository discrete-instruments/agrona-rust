use std::convert::Infallible;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::thread;

use crate::buffer::{AtomicBuffer, DirectBuffer, UnsafeBuffer};
use crate::error::{AgronaError, Closeable};
use crate::io_util::{IoUtil, MapMode, MappedFile};

/// Shared-memory mark file used to detect active instances and signal readiness across processes,
/// matching `org.agrona.MarkFile`.
#[derive(Debug)]
pub struct MarkFile {
    version_field_offset: usize,
    timestamp_field_offset: usize,
    mark_file: PathBuf,
    mapped: Option<MappedFile>,
    buffer: UnsafeBuffer,
    is_closed: AtomicBool,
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
        if version_field_offset
            .checked_add(4)
            .map_or(true, |end| end > timestamp_field_offset)
        {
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
        let buffer = unsafe { mapped.as_unsafe_buffer() };

        Ok(Self {
            version_field_offset,
            timestamp_field_offset,
            mark_file,
            mapped: Some(mapped),
            buffer,
            is_closed: AtomicBool::new(false),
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

        let buffer = unsafe { mapped.as_unsafe_buffer() };
        Ok(Self {
            version_field_offset,
            timestamp_field_offset,
            mark_file,
            mapped: Some(mapped),
            buffer,
            is_closed: AtomicBool::new(false),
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
        // SAFETY: `mapped` is moved into `Self` and stays alive until `close()` / `drop()`,
        // which clears `self.buffer = UnsafeBuffer::empty()` before dropping `self.mapped`.
        let buffer = unsafe { mapped.as_unsafe_buffer() };
        Ok(Self {
            version_field_offset,
            timestamp_field_offset,
            mark_file: PathBuf::new(),
            mapped: Some(mapped),
            buffer,
            is_closed: AtomicBool::new(false),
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
        Ok(Self {
            version_field_offset,
            timestamp_field_offset,
            mark_file: PathBuf::new(),
            mapped: None,
            buffer,
            is_closed: AtomicBool::new(false),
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
        if directory.is_dir() {
            logger(&format!(
                "WARN: directory already exists: {}",
                directory.display()
            ));
            if !dir_delete_on_start && mark_file.exists() {
                let min_off = version_field_offset.min(timestamp_field_offset);
                let max_end = version_field_offset
                    .max(timestamp_field_offset)
                    + 8;
                let file_len = fs::metadata(mark_file)?.len() as usize;
                if file_len >= max_end {
                    let mapped = IoUtil::map_existing_file_range(
                        mark_file,
                        MapMode::ReadWrite,
                        min_off,
                        max_end - min_off,
                    )?;
                    let rel_v = version_field_offset - min_off;
                    let rel_t = timestamp_field_offset - min_off;
                    if Self::is_active(&mapped, rel_v, rel_t, timeout_ms, now_ms, version_check)? {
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

    pub fn is_active_with_clock<V>(
        mapped: &dyn AtomicBuffer,
        version_field_offset: usize,
        timestamp_field_offset: usize,
        timeout_ms: i64,
        mut clock_ms: impl FnMut() -> i64,
        version_check: &mut V,
    ) -> Result<bool, AgronaError>
    where
        V: FnMut(i32) -> Result<(), AgronaError>,
    {
        if mapped.capacity() < timestamp_field_offset + 8 {
            return Ok(false);
        }
        let version = mapped.get_i32_volatile(version_field_offset);
        if version != 0 {
            version_check(version)?;
        }
        let ts = mapped.get_i64_volatile(timestamp_field_offset);
        Ok((clock_ms().saturating_sub(ts)) <= timeout_ms)
    }

    pub fn is_active<V>(
        mapped: &dyn AtomicBuffer,
        version_field_offset: usize,
        timestamp_field_offset: usize,
        timeout_ms: i64,
        now_ms: i64,
        version_check: &mut V,
    ) -> Result<bool, AgronaError>
    where
        V: FnMut(i32) -> Result<(), AgronaError>,
    {
        Self::is_active_with_clock(
            mapped,
            version_field_offset,
            timestamp_field_offset,
            timeout_ms,
            || now_ms,
            version_check,
        )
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
        let mut opts = OpenOptions::new();
        opts.read(true).write(true);
        if !should_pre_exist {
            opts.create_new(true);
        }
        let file = opts.open(mark_file)?;
        let current_len = file.metadata()?.len() as usize;
        let map_len = total_file_length.max(current_len);
        if current_len < total_file_length {
            file.set_len(total_file_length as u64)?;
        }
        #[cfg(unix)]
        let mapped = {
            use std::os::unix::io::AsRawFd;
            MappedFile::map_fd(file.as_raw_fd(), MapMode::ReadWrite, 0, map_len)?
        };
        #[cfg(windows)]
        let mapped = {
            use std::os::windows::io::AsRawHandle;
            MappedFile::map_handle(file.as_raw_handle(), MapMode::ReadWrite, 0, map_len)?
        };
        #[cfg(not(any(unix, windows)))]
        let mapped = {
            drop(file);
            IoUtil::map_existing_file_range(mark_file, MapMode::ReadWrite, 0, map_len)?
        };
        if should_pre_exist {
            if mapped.capacity() < timestamp_field_offset + 8 {
                return Err(AgronaError::InvalidState(
                    "existing mark file too small".to_string(),
                ));
            }
            let version = mapped.get_i32_volatile(version_field_offset);
            version_check(version)?;
            let ts = mapped.get_i64_volatile(timestamp_field_offset);
            // Strict `<` matching Java `MarkFile.mapNewOrExistingMarkFile`.
            if (now_ms.saturating_sub(ts)) < timeout_ms {
                return Err(AgronaError::InvalidState(format!(
                    "active mark file detected: {}",
                    mark_file.display()
                )));
            }
            if !mapped.compare_and_set_i64(
                timestamp_field_offset,
                ts,
                Self::ACTIVATION_IN_PROGRESS_TIMESTAMP,
            ) {
                return Err(AgronaError::InvalidState(
                    "concurrent mark file activation detected".to_string(),
                ));
            }
        }
        if current_len < total_file_length && total_file_length > 0 {
            mapped.put_u8_plain(total_file_length - 1, 0);
        }

        Ok(mapped)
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
                if (meta.len() as usize) >= min_length && (meta.len() as usize) >= 12 {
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
        let canonical_service = fs::canonicalize(service_dir)?;
        let actual_parent = actual_file
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let canonical_actual_parent = fs::canonicalize(actual_parent)?;
        let link_file = service_dir.join(link_filename);

        if canonical_service == canonical_actual_parent {
            let _ = IoUtil::delete_if_exists(&link_file)?;
        } else {
            let mut f = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&link_file)?;
            let parent_str = canonical_actual_parent.to_string_lossy();
            f.write_all(parent_str.as_bytes())?;
        }
        Ok(())
    }

    #[inline]
    pub fn signal_ready(&self, version: i32) {
        self.buffer.put_i32_release(self.version_field_offset, version);
    }

    #[inline]
    pub fn version_volatile(&self) -> i32 {
        self.buffer.get_i32_volatile(self.version_field_offset)
    }

    #[inline]
    pub fn version_plain(&self) -> i32 {
        self.version_weak()
    }

    #[inline]
    pub fn version_weak(&self) -> i32 {
        self.buffer.get_i32_plain(self.version_field_offset)
    }

    #[inline]
    pub fn timestamp_release(&self, timestamp_ms: i64) {
        self.buffer
            .put_i64_release(self.timestamp_field_offset, timestamp_ms);
    }

    #[inline]
    pub fn timestamp_ordered(&self, timestamp_ms: i64) {
        self.timestamp_release(timestamp_ms);
    }

    #[inline]
    pub fn timestamp_volatile(&self) -> i64 {
        self.buffer.get_i64_volatile(self.timestamp_field_offset)
    }

    #[inline]
    pub fn timestamp_plain(&self) -> i64 {
        self.timestamp_weak()
    }

    #[inline]
    pub fn timestamp_weak(&self) -> i64 {
        self.buffer.get_i64_plain(self.timestamp_field_offset)
    }

    #[inline]
    pub fn mapped_file(&self) -> Option<&MappedFile> {
        self.mapped.as_ref()
    }

    #[inline]
    pub fn parent_directory(&self) -> Option<&Path> {
        self.mark_file
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
    }

    #[inline]
    pub fn buffer(&self) -> &UnsafeBuffer {
        &self.buffer
    }

    #[inline]
    pub fn mark_file_path(&self) -> &Path {
        &self.mark_file
    }

    #[inline]
    pub fn is_closed(&self) -> bool {
        self.is_closed.load(Ordering::Acquire)
    }

    pub fn close(&mut self) {
        if self
            .is_closed
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            self.buffer = UnsafeBuffer::empty();
            self.mapped = None;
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
