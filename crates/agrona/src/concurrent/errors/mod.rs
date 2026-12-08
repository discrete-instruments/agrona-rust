use core::sync::atomic::{AtomicBool, Ordering};
use std::borrow::Cow;
use std::collections::HashMap;
use std::error::Error;
use std::io::{self, Write};
use std::sync::Mutex;

use crate::bit_util::{BitUtil, SIZE_OF_INT, SIZE_OF_LONG};
use crate::buffer::{AtomicBuffer, UnsafeBuffer};
use crate::concurrent::clocks::{EpochClock, SystemEpochClock};
use crate::error::{AgronaError, ErrorHandler};

/// Deduplication key chain representing an error and its causal chain.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ErrorKey {
    pub type_name: Cow<'static, str>,
    pub message: Cow<'static, str>,
    pub location: Option<(Cow<'static, str>, u32)>,
    pub cause: Option<Box<ErrorKey>>,
}

impl ErrorKey {
    pub fn from_message(message: impl Into<Cow<'static, str>>) -> Self {
        Self {
            type_name: Cow::Borrowed(""),
            message: message.into(),
            location: None,
            cause: None,
        }
    }

    pub fn from_error(err: &dyn Error) -> Self {
        Self {
            type_name: Cow::Borrowed(std::any::type_name_of_val(err)),
            message: Cow::Owned(err.to_string()),
            location: None,
            cause: err.source().map(|s| Box::new(Self::from_error(s))),
        }
    }

    #[track_caller]
    pub fn from_error_with_caller(err: &dyn Error) -> Self {
        let loc = core::panic::Location::caller();
        Self {
            type_name: Cow::Borrowed(std::any::type_name_of_val(err)),
            message: Cow::Owned(err.to_string()),
            location: Some((Cow::Borrowed(loc.file()), loc.line())),
            cause: err.source().map(|s| Box::new(Self::from_error(s))),
        }
    }
}

struct LogState {
    next_offset: usize,
    observations: HashMap<ErrorKey, usize>,
    message_offsets: HashMap<String, usize>,
}

/// Append-only off-heap log of distinct errors with observation counts and timestamps,
/// byte-for-byte wire-compatible with `org.agrona.concurrent.errors.DistinctErrorLog`.
pub struct DistinctErrorLog<B: AtomicBuffer = UnsafeBuffer, C: EpochClock = SystemEpochClock> {
    buffer: B,
    clock: C,
    state: Mutex<LogState>,
}

impl<B: AtomicBuffer> DistinctErrorLog<B, SystemEpochClock> {
    pub fn new(buffer: B) -> Result<Self, AgronaError> {
        Self::with_clock(buffer, SystemEpochClock::INSTANCE)
    }
}

impl<B: AtomicBuffer, C: EpochClock> DistinctErrorLog<B, C> {
    pub const LENGTH_OFFSET: usize = 0;
    pub const OBSERVATION_COUNT_OFFSET: usize = SIZE_OF_INT; // 4
    pub const LAST_OBSERVATION_TIMESTAMP_OFFSET: usize = Self::OBSERVATION_COUNT_OFFSET + SIZE_OF_INT; // 8
    pub const FIRST_OBSERVATION_TIMESTAMP_OFFSET: usize =
        Self::LAST_OBSERVATION_TIMESTAMP_OFFSET + SIZE_OF_LONG; // 16
    pub const ENCODED_ERROR_OFFSET: usize = Self::FIRST_OBSERVATION_TIMESTAMP_OFFSET + SIZE_OF_LONG; // 24
    pub const RECORD_ALIGNMENT: usize = SIZE_OF_LONG; // 8

    pub fn with_clock(buffer: B, clock: C) -> Result<Self, AgronaError> {
        buffer.verify_alignment()?;
        Ok(Self {
            buffer,
            clock,
            state: Mutex::new(LogState {
                next_offset: 0,
                observations: HashMap::new(),
                message_offsets: HashMap::new(),
            }),
        })
    }

    #[inline]
    pub fn buffer(&self) -> &B {
        &self.buffer
    }

    #[inline]
    fn record_observation_metrics(&self, offset: usize, timestamp_ms: i64) {
        self.buffer
            .get_and_add_i32(offset + Self::OBSERVATION_COUNT_OFFSET, 1);
        self.buffer
            .put_i64_release(offset + Self::LAST_OBSERVATION_TIMESTAMP_OFFSET, timestamp_ms);
    }

    /// Records an error into the log, deduplicating identical keys and updating observation count
    /// and last observation timestamp. Returns `false` if buffer capacity is exhausted.
    #[track_caller]
    pub fn record(&self, err: &dyn Error) -> bool {
        let key = ErrorKey::from_error_with_caller(err);
        let timestamp_ms = self.clock.time();
        let offset = {
            let mut state = self.state.lock().expect("poisoned DistinctErrorLog");
            if let Some(&off) = state.observations.get(&key) {
                off
            } else {
                let mut encoded = String::new();
                Self::format_error_chain(err, &mut encoded);
                match self.new_observation(&mut state, timestamp_ms, key, encoded.as_bytes()) {
                    Some(off) => off,
                    None => return false,
                }
            }
        };
        self.record_observation_metrics(offset, timestamp_ms);
        true
    }

    /// Records an arbitrary UTF-8 error message using the message text itself as the dedup key.
    pub fn record_message(&self, message: &str) -> bool {
        let timestamp_ms = self.clock.time();
        let offset = {
            let mut state = self.state.lock().expect("poisoned DistinctErrorLog");
            if let Some(&off) = state.message_offsets.get(message) {
                off
            } else {
                let key = ErrorKey::from_message(message.to_owned());
                match self.new_observation(&mut state, timestamp_ms, key, message.as_bytes()) {
                    Some(off) => off,
                    None => return false,
                }
            }
        };
        self.record_observation_metrics(offset, timestamp_ms);
        true
    }

    /// Records an error with an explicit deduplication `key` and encoded UTF-8 payload.
    pub fn record_with_key(&self, key: ErrorKey, encoded_utf8: &str) -> bool {
        let timestamp_ms = self.clock.time();
        let offset = {
            let mut state = self.state.lock().expect("poisoned DistinctErrorLog");
            if let Some(&off) = state.observations.get(&key) {
                off
            } else {
                match self.new_observation(&mut state, timestamp_ms, key, encoded_utf8.as_bytes()) {
                    Some(off) => off,
                    None => return false,
                }
            }
        };
        self.record_observation_metrics(offset, timestamp_ms);
        true
    }

    fn new_observation(
        &self,
        state: &mut LogState,
        timestamp_ms: i64,
        key: ErrorKey,
        encoded: &[u8],
    ) -> Option<usize> {
        let offset = state.next_offset;
        let cap = self.buffer.capacity();
        if offset + Self::ENCODED_ERROR_OFFSET >= cap {
            return None;
        }
        let remaining_capacity = cap - Self::ENCODED_ERROR_OFFSET - offset;
        if encoded.len() > remaining_capacity {
            return None;
        }

        let length = Self::ENCODED_ERROR_OFFSET + encoded.len();
        let aligned_end = offset + BitUtil::align_usize(length, Self::RECORD_ALIGNMENT);
        if aligned_end > i32::MAX as usize {
            return None;
        }

        self.buffer
            .put_bytes_at(offset + Self::ENCODED_ERROR_OFFSET, encoded);
        self.buffer
            .put_i64_opaque(offset + Self::FIRST_OBSERVATION_TIMESTAMP_OFFSET, timestamp_ms);
        state.next_offset = aligned_end;
        if key.type_name.is_empty() && key.location.is_none() && key.cause.is_none() {
            state
                .message_offsets
                .insert(key.message.as_ref().to_owned(), offset);
        }
        state.observations.insert(key, offset);

        self.buffer
            .put_i32_release(offset + Self::LENGTH_OFFSET, length as i32);
        Some(offset)
    }

    fn format_error_chain(err: &dyn Error, out: &mut String) {
        use core::fmt::Write;
        let _ = writeln!(out, "{}: {err}", std::any::type_name_of_val(err));
        let mut src = err.source();
        while let Some(cause) = src {
            let _ = writeln!(out, "Caused by: {}: {cause}", std::any::type_name_of_val(cause));
            src = cause.source();
        }
    }
}

/// Reader for [`DistinctErrorLog`] buffers matching
/// `org.agrona.concurrent.errors.ErrorLogReader`.
pub struct ErrorLogReader;

impl ErrorLogReader {
    #[inline]
    pub fn has_errors<B: AtomicBuffer>(buffer: &B) -> bool {
        buffer.capacity() >= 4 && buffer.get_i32_volatile(0) > 0
    }

    /// Reads entries with `last_observation_timestamp >= since_timestamp`.
    ///
    /// Callback receives `(observation_count, first_observation_timestamp, last_observation_timestamp, encoded_error)`.
    pub fn read<B: AtomicBuffer, F>(
        buffer: &B,
        since_timestamp: i64,
        mut consumer: F,
    ) -> usize
    where
        F: FnMut(i32, i64, i64, &str),
    {
        let mut entries = 0usize;
        let mut offset = 0usize;
        let cap = buffer.capacity();
        let mut stack_buf = [0u8; 512];
        let mut heap_buf = Vec::new();

        while offset + DistinctErrorLog::<B>::ENCODED_ERROR_OFFSET <= cap {
            let raw_len = buffer.get_i32_volatile(offset + DistinctErrorLog::<B>::LENGTH_OFFSET);
            if raw_len <= 0 {
                break;
            }
            let length = (raw_len as usize).min(cap - offset);
            if length < DistinctErrorLog::<B>::ENCODED_ERROR_OFFSET {
                break;
            }

            let last_ts = buffer.get_i64_volatile(
                offset + DistinctErrorLog::<B>::LAST_OBSERVATION_TIMESTAMP_OFFSET,
            );
            if last_ts >= since_timestamp {
                entries += 1;
                let count = buffer
                    .get_i32_opaque(offset + DistinctErrorLog::<B>::OBSERVATION_COUNT_OFFSET);
                let first_ts = buffer.get_i64_opaque(
                    offset + DistinctErrorLog::<B>::FIRST_OBSERVATION_TIMESTAMP_OFFSET,
                );
                let text_len = length - DistinctErrorLog::<B>::ENCODED_ERROR_OFFSET;
                let bytes: &[u8] = if text_len <= stack_buf.len() {
                    let slice = &mut stack_buf[..text_len];
                    buffer.get_bytes_at(offset + DistinctErrorLog::<B>::ENCODED_ERROR_OFFSET, slice);
                    slice
                } else {
                    heap_buf.resize(text_len, 0);
                    buffer.get_bytes_at(
                        offset + DistinctErrorLog::<B>::ENCODED_ERROR_OFFSET,
                        &mut heap_buf,
                    );
                    &heap_buf
                };
                match core::str::from_utf8(bytes) {
                    Ok(text) => consumer(count, first_ts, last_ts, text),
                    Err(_) => {
                        let lossy = String::from_utf8_lossy(bytes);
                        consumer(count, first_ts, last_ts, &lossy);
                    }
                }
            }

            offset += BitUtil::align_usize(length, DistinctErrorLog::<B>::RECORD_ALIGNMENT);
        }

        entries
    }
}

/// [`ErrorHandler`] recording errors into a [`DistinctErrorLog`] and reporting overflows, matching
/// `org.agrona.concurrent.errors.LoggingErrorHandler`.
pub struct LoggingErrorHandler<B: AtomicBuffer, C: EpochClock> {
    log: DistinctErrorLog<B, C>,
    overflow_out: Mutex<Box<dyn Write + Send>>,
    is_closed: AtomicBool,
}

impl<B: AtomicBuffer, C: EpochClock> LoggingErrorHandler<B, C> {
    pub fn new(log: DistinctErrorLog<B, C>) -> Self {
        Self::with_overflow_writer(log, Box::new(io::stderr()))
    }

    pub fn with_overflow_writer(
        log: DistinctErrorLog<B, C>,
        writer: Box<dyn Write + Send>,
    ) -> Self {
        Self {
            log,
            overflow_out: Mutex::new(writer),
            is_closed: AtomicBool::new(false),
        }
    }

    #[inline]
    pub fn log(&self) -> &DistinctErrorLog<B, C> {
        &self.log
    }

    #[inline]
    pub fn is_closed(&self) -> bool {
        self.is_closed.load(Ordering::SeqCst)
    }

    #[inline]
    pub fn close(&self) {
        self.is_closed.store(true, Ordering::SeqCst);
    }
}

impl<B: AtomicBuffer + Send + Sync, C: EpochClock> ErrorHandler for LoggingErrorHandler<B, C> {
    fn on_error(&self, err: &dyn Error) {
        if self.is_closed() {
            let mut out = self.overflow_out.lock().expect("poisoned overflow_out");
            let _ = writeln!(out, "error log is closed: {err}");
            return;
        }

        if !self.log.record(err) {
            let mut out = self.overflow_out.lock().expect("poisoned overflow_out");
            let _ = writeln!(
                out,
                "error log is full, consider increasing length of error buffer: {err}"
            );
        }
    }
}
