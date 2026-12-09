use core::convert::Infallible;
use core::sync::atomic::{AtomicBool, Ordering};
use std::borrow::Cow;
use std::collections::HashMap;
use std::error::Error;
use std::io::{self, Write};
use std::sync::{Mutex, RwLock};

use crate::bit_util::{BitUtil, SIZE_OF_INT, SIZE_OF_LONG};
use crate::buffer::{AtomicBuffer, UnsafeBuffer};
use crate::concurrent::clocks::{EpochClock, SystemEpochClock};
use crate::error::{AgronaError, Closeable, ErrorHandler};

const MAX_CAUSE_DEPTH: usize = 32;

/// Character encoding hint for [`DistinctErrorLog`] payloads and [`ErrorLogReader`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ErrorCharset {
    #[default]
    Utf8,
    Ascii,
}

/// Callback consumer matching `org.agrona.concurrent.errors.ErrorConsumer`.
pub trait ErrorConsumer {
    fn accept(
        &mut self,
        observation_count: i32,
        first_observation_timestamp: i64,
        last_observation_timestamp: i64,
        encoded_error: &str,
    );
}

impl<F> ErrorConsumer for F
where
    F: FnMut(i32, i64, i64, &str),
{
    #[inline]
    fn accept(
        &mut self,
        observation_count: i32,
        first_observation_timestamp: i64,
        last_observation_timestamp: i64,
        encoded_error: &str,
    ) {
        self(
            observation_count,
            first_observation_timestamp,
            last_observation_timestamp,
            encoded_error,
        );
    }
}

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

    fn from_error_depth(err: &dyn Error, depth: usize) -> Self {
        Self {
            type_name: Cow::Borrowed(std::any::type_name_of_val(err)),
            message: Cow::Owned(err.to_string()),
            location: None,
            cause: if depth < MAX_CAUSE_DEPTH {
                err.source()
                    .map(|s| Box::new(Self::from_error_depth(s, depth + 1)))
            } else {
                None
            },
        }
    }

    pub fn from_error(err: &dyn Error) -> Self {
        Self::from_error_depth(err, 0)
    }

    #[track_caller]
    pub fn from_error_with_caller(err: &dyn Error) -> Self {
        let loc = core::panic::Location::caller();
        Self {
            type_name: Cow::Borrowed(std::any::type_name_of_val(err)),
            message: Cow::Owned(err.to_string()),
            location: Some((Cow::Borrowed(loc.file()), loc.line())),
            cause: err.source().map(|s| Box::new(Self::from_error_depth(s, 1))),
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
///
/// # Example
/// ```
/// use agrona::buffer::AtomicAlignedBuffer;
/// use agrona::concurrent::errors::{DistinctErrorLog, ErrorLogReader};
///
/// let log = DistinctErrorLog::new(AtomicAlignedBuffer::new(2048)).unwrap();
/// assert!(log.record_message("connection reset"));
/// assert!(log.record_message("connection reset"));
///
/// let entries = ErrorLogReader::read(log.buffer(), 0, |count, _, _, text| {
///     assert_eq!(count, 2);
///     assert_eq!(text, "connection reset");
/// });
/// assert_eq!(entries, 1);
/// ```
pub struct DistinctErrorLog<B: AtomicBuffer = UnsafeBuffer, C: EpochClock = SystemEpochClock> {
    buffer: B,
    clock: C,
    charset: ErrorCharset,
    state: RwLock<LogState>,
}

impl<B: AtomicBuffer> DistinctErrorLog<B, SystemEpochClock> {
    pub fn new(buffer: B) -> Result<Self, AgronaError> {
        Self::with_clock(buffer, SystemEpochClock::INSTANCE)
    }
}

impl<B: AtomicBuffer, C: EpochClock> DistinctErrorLog<B, C> {
    pub const LENGTH_OFFSET: usize = 0;
    pub const OBSERVATION_COUNT_OFFSET: usize = SIZE_OF_INT; // 4
    pub const LAST_OBSERVATION_TIMESTAMP_OFFSET: usize =
        Self::OBSERVATION_COUNT_OFFSET + SIZE_OF_INT; // 8
    pub const FIRST_OBSERVATION_TIMESTAMP_OFFSET: usize =
        Self::LAST_OBSERVATION_TIMESTAMP_OFFSET + SIZE_OF_LONG; // 16
    pub const ENCODED_ERROR_OFFSET: usize = Self::FIRST_OBSERVATION_TIMESTAMP_OFFSET + SIZE_OF_LONG; // 24
    pub const RECORD_ALIGNMENT: usize = SIZE_OF_LONG; // 8

    pub fn with_clock(buffer: B, clock: C) -> Result<Self, AgronaError> {
        Self::with_clock_and_charset(buffer, clock, ErrorCharset::Utf8)
    }

    pub fn with_clock_and_charset(
        buffer: B,
        clock: C,
        charset: ErrorCharset,
    ) -> Result<Self, AgronaError> {
        buffer.verify_alignment()?;
        if !buffer.is_writable() {
            return Err(AgronaError::InvalidArgument(
                "DistinctErrorLog buffer must be writable".to_string(),
            ));
        }
        Ok(Self {
            buffer,
            clock,
            charset,
            state: RwLock::new(LogState {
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
    pub fn charset(&self) -> ErrorCharset {
        self.charset
    }

    #[inline]
    fn record_observation_metrics(&self, offset: usize, timestamp_ms: i64) {
        self.buffer
            .get_and_add_i32(offset + Self::OBSERVATION_COUNT_OFFSET, 1);
        let ts_offset = offset + Self::LAST_OBSERVATION_TIMESTAMP_OFFSET;
        let mut prev = self.buffer.get_i64_acquire(ts_offset);
        while timestamp_ms > prev {
            let witness = self
                .buffer
                .compare_and_exchange_i64(ts_offset, prev, timestamp_ms);
            if witness == prev {
                break;
            }
            prev = witness;
        }
    }

    fn record_with_key_inner<E>(&self, timestamp_ms: i64, key: ErrorKey, build_encoded: E) -> bool
    where
        E: FnOnce() -> Cow<'static, str>,
    {
        {
            let state = self.state.read().unwrap_or_else(|e| e.into_inner());
            if let Some(&off) = state.observations.get(&key) {
                drop(state);
                self.record_observation_metrics(off, timestamp_ms);
                return true;
            }
        }

        let encoded = build_encoded();
        let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
        if let Some(&off) = state.observations.get(&key) {
            drop(state);
            self.record_observation_metrics(off, timestamp_ms);
            return true;
        }
        self.new_observation(&mut state, timestamp_ms, key, encoded.as_ref())
            .is_some()
    }

    /// Records an error into the log, deduplicating identical keys and updating observation count
    /// and last observation timestamp. Returns `false` if buffer capacity is exhausted.
    #[track_caller]
    pub fn record(&self, err: &dyn Error) -> bool {
        let key = ErrorKey::from_error_with_caller(err);
        let timestamp_ms = self.clock.time();
        self.record_with_key_inner(timestamp_ms, key, || {
            let mut encoded = String::new();
            Self::format_error_chain(err, &mut encoded);
            Cow::Owned(encoded)
        })
    }

    /// Records an arbitrary error message using the message text itself as the dedup key.
    pub fn record_message(&self, message: &str) -> bool {
        let timestamp_ms = self.clock.time();
        {
            let state = self.state.read().unwrap_or_else(|e| e.into_inner());
            if let Some(&off) = state.message_offsets.get(message) {
                drop(state);
                self.record_observation_metrics(off, timestamp_ms);
                return true;
            }
        }

        let key = ErrorKey::from_message(message.to_owned());
        let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
        if let Some(&off) = state
            .message_offsets
            .get(message)
            .or_else(|| state.observations.get(&key))
        {
            drop(state);
            self.record_observation_metrics(off, timestamp_ms);
            return true;
        }
        self.new_observation(&mut state, timestamp_ms, key, message)
            .is_some()
    }

    /// Records an error with an explicit deduplication `key` and encoded UTF-8 payload.
    pub fn record_with_key(&self, key: ErrorKey, encoded_utf8: &str) -> bool {
        let timestamp_ms = self.clock.time();
        self.record_with_key_inner(timestamp_ms, key, || Cow::Owned(encoded_utf8.to_owned()))
    }

    fn new_observation(
        &self,
        state: &mut LogState,
        timestamp_ms: i64,
        key: ErrorKey,
        encoded_str: &str,
    ) -> Option<usize> {
        let encoded_ascii: Vec<u8>;
        let encoded: &[u8] = if self.charset == ErrorCharset::Ascii && !encoded_str.is_ascii() {
            encoded_ascii = encoded_str
                .chars()
                .map(|c| if c.is_ascii() { c as u8 } else { b'?' })
                .collect();
            &encoded_ascii
        } else {
            encoded_str.as_bytes()
        };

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

        // Initialize payload, timestamps, and count = 1 BEFORE publishing `LENGTH_OFFSET` via Release.
        self.buffer
            .put_bytes_at(offset + Self::ENCODED_ERROR_OFFSET, encoded);
        self.buffer.put_i64_opaque(
            offset + Self::FIRST_OBSERVATION_TIMESTAMP_OFFSET,
            timestamp_ms,
        );
        self.buffer.put_i64_opaque(
            offset + Self::LAST_OBSERVATION_TIMESTAMP_OFFSET,
            timestamp_ms,
        );
        self.buffer
            .put_i32_opaque(offset + Self::OBSERVATION_COUNT_OFFSET, 1);

        state.next_offset = aligned_end;
        if key.type_name.is_empty()
            && key.location.is_none()
            && key.cause.is_none()
            && key.message.as_ref() == encoded_str
        {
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
        let mut depth = 0usize;
        while let Some(cause) = src {
            if depth >= MAX_CAUSE_DEPTH {
                let _ = writeln!(out, "... cause chain truncated at depth {MAX_CAUSE_DEPTH}");
                break;
            }
            let _ = writeln!(
                out,
                "Caused by: {}: {cause}",
                std::any::type_name_of_val(cause)
            );
            src = cause.source();
            depth += 1;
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

    /// Reads entries with `last_observation_timestamp >= since_timestamp` as UTF-8.
    #[inline]
    pub fn read<B: AtomicBuffer, F>(buffer: &B, since_timestamp: i64, consumer: F) -> usize
    where
        F: FnMut(i32, i64, i64, &str),
    {
        Self::read_with_charset(buffer, since_timestamp, ErrorCharset::Utf8, consumer)
    }

    /// Reads entries with `last_observation_timestamp >= since_timestamp`, decoding payloads
    /// according to `charset` from an atomic snapshot scratch buffer.
    pub fn read_with_charset<B: AtomicBuffer, F>(
        buffer: &B,
        since_timestamp: i64,
        charset: ErrorCharset,
        mut consumer: F,
    ) -> usize
    where
        F: FnMut(i32, i64, i64, &str),
    {
        let mut entries = 0usize;
        let mut offset = 0usize;
        let cap = buffer.capacity();
        let Some(max_start) = cap.checked_sub(DistinctErrorLog::<B>::ENCODED_ERROR_OFFSET) else {
            return 0;
        };
        let mut scratch = Vec::new();

        while offset <= max_start {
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
                    .get_i32_volatile(offset + DistinctErrorLog::<B>::OBSERVATION_COUNT_OFFSET);
                let first_ts = buffer.get_i64_opaque(
                    offset + DistinctErrorLog::<B>::FIRST_OBSERVATION_TIMESTAMP_OFFSET,
                );
                let start = offset + DistinctErrorLog::<B>::ENCODED_ERROR_OFFSET;
                let end = offset + length;
                let payload_len = end - start;
                scratch.resize(payload_len, 0);
                buffer.get_bytes_relaxed(start, &mut scratch);
                match charset {
                    ErrorCharset::Utf8 => match core::str::from_utf8(&scratch) {
                        Ok(text) => consumer(count, first_ts, last_ts, text),
                        Err(_) => {
                            let lossy = String::from_utf8_lossy(&scratch);
                            consumer(count, first_ts, last_ts, &lossy);
                        }
                    },
                    ErrorCharset::Ascii => {
                        for b in scratch.iter_mut() {
                            if *b > 127 {
                                *b = b'?';
                            }
                        }
                        // SAFETY: all bytes are <= 127, so `scratch` is valid ASCII UTF-8.
                        let text = unsafe { core::str::from_utf8_unchecked(&scratch) };
                        consumer(count, first_ts, last_ts, text);
                    }
                }
            }

            let aligned = BitUtil::align_usize(length, DistinctErrorLog::<B>::RECORD_ALIGNMENT);
            let Some(next) = offset.checked_add(aligned) else {
                break;
            };
            offset = next;
        }

        entries
    }

    /// Reads entries using an [`ErrorConsumer`] implementation.
    #[inline]
    pub fn read_with_consumer<B: AtomicBuffer, C: ErrorConsumer>(
        buffer: &B,
        since_timestamp: i64,
        mut consumer: C,
    ) -> usize {
        Self::read(buffer, since_timestamp, |count, first_ts, last_ts, text| {
            consumer.accept(count, first_ts, last_ts, text);
        })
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
        self.is_closed.load(Ordering::Acquire)
    }

    #[inline]
    pub fn close(&self) {
        self.is_closed.store(true, Ordering::Release);
    }
}

impl<B: AtomicBuffer, C: EpochClock> Closeable for LoggingErrorHandler<B, C> {
    type Error = Infallible;

    fn close(&mut self) -> Result<(), Self::Error> {
        LoggingErrorHandler::close(self);
        Ok(())
    }
}

impl<B: AtomicBuffer, C: EpochClock> Drop for LoggingErrorHandler<B, C> {
    fn drop(&mut self) {
        LoggingErrorHandler::close(self);
    }
}

impl<B: AtomicBuffer + Send + Sync, C: EpochClock> ErrorHandler for LoggingErrorHandler<B, C> {
    fn on_error(&self, err: &dyn Error) {
        if self.is_closed() {
            let mut out = self.overflow_out.lock().unwrap_or_else(|e| e.into_inner());
            let _ = writeln!(out, "error log is closed: {err}");
            return;
        }

        if !self.log.record(err) {
            let mut out = self.overflow_out.lock().unwrap_or_else(|e| e.into_inner());
            let _ = writeln!(
                out,
                "error log is full, consider increasing length of error buffer: {err}"
            );
        }
    }
}
