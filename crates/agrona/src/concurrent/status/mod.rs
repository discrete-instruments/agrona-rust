use core::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use crate::bit_util::{CACHE_LINE_LENGTH, SIZE_OF_INT, SIZE_OF_LONG};
use crate::buffer::{AtomicBuffer, UnsafeBuffer, UnsafeBufferMut, UnsafeBufferRef};
use crate::concurrent::clocks::{CachedEpochClock, EpochClock};
use crate::error::AgronaError;

const MAX_LABEL_LEN: usize = CACHE_LINE_LENGTH * 6 - SIZE_OF_INT;
const MAX_KEY_LEN: usize = CACHE_LINE_LENGTH * 2 - SIZE_OF_LONG - SIZE_OF_LONG; // 112

/// Character encoding selector for counter labels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CounterCharset {
    #[default]
    Utf8,
    Ascii,
}

/// Reader for off-heap counters and their metadata matching
/// `org.agrona.concurrent.status.CountersReader` byte-for-byte.
pub struct CountersReader<M: AtomicBuffer = UnsafeBuffer, V: AtomicBuffer = UnsafeBuffer> {
    meta_data_buffer: M,
    values_buffer: V,
    max_counter_id: i32,
    charset: CounterCharset,
}

impl<M: AtomicBuffer, V: AtomicBuffer> CountersReader<M, V> {
    pub const DEFAULT_TYPE_ID: i32 = 0;
    pub const DEFAULT_REGISTRATION_ID: i64 = 0;
    pub const DEFAULT_OWNER_ID: i64 = 0;
    pub const DEFAULT_REFERENCE_ID: i64 = 0;
    pub const NULL_COUNTER_ID: i32 = -1;

    pub const RECORD_UNUSED: i32 = 0;
    pub const RECORD_ALLOCATED: i32 = 1;
    pub const RECORD_RECLAIMED: i32 = -1;

    pub const NOT_FREE_TO_REUSE: i64 = i64::MAX;

    pub const COUNTER_LENGTH: usize = CACHE_LINE_LENGTH * 2; // 128
    pub const REGISTRATION_ID_OFFSET: usize = SIZE_OF_LONG; // 8
    pub const OWNER_ID_OFFSET: usize = Self::REGISTRATION_ID_OFFSET + SIZE_OF_LONG; // 16
    pub const REFERENCE_ID_OFFSET: usize = Self::OWNER_ID_OFFSET + SIZE_OF_LONG; // 24

    pub const TYPE_ID_OFFSET: usize = SIZE_OF_INT; // 4
    pub const FREE_FOR_REUSE_DEADLINE_OFFSET: usize = Self::TYPE_ID_OFFSET + SIZE_OF_INT; // 8
    pub const KEY_OFFSET: usize = Self::FREE_FOR_REUSE_DEADLINE_OFFSET + SIZE_OF_LONG; // 16
    pub const LABEL_OFFSET: usize = CACHE_LINE_LENGTH * 2; // 128
    pub const FULL_LABEL_LENGTH: usize = CACHE_LINE_LENGTH * 6; // 384
    pub const MAX_LABEL_LENGTH: usize = MAX_LABEL_LEN; // 380
    pub const MAX_KEY_LENGTH: usize = MAX_KEY_LEN; // 112
    pub const METADATA_LENGTH: usize = Self::LABEL_OFFSET + Self::FULL_LABEL_LENGTH; // 512

    #[inline]
    pub const fn counter_offset(counter_id: i32) -> usize {
        (counter_id as usize) * Self::COUNTER_LENGTH
    }

    #[inline]
    pub const fn meta_data_offset(counter_id: i32) -> usize {
        (counter_id as usize) * Self::METADATA_LENGTH
    }

    #[inline]
    fn checked_counter_offset(counter_id: i32) -> Result<usize, AgronaError> {
        if counter_id < 0 {
            return Err(AgronaError::InvalidArgument(format!(
                "counter_id must be >= 0: counter_id={counter_id}"
            )));
        }
        (counter_id as usize)
            .checked_mul(Self::COUNTER_LENGTH)
            .ok_or_else(|| {
                AgronaError::OutOfBounds(format!("counter_id={counter_id} value offset overflow"))
            })
    }

    pub fn new(meta_data_buffer: M, values_buffer: V) -> Result<Self, AgronaError> {
        Self::with_charset(meta_data_buffer, values_buffer, CounterCharset::Utf8)
    }

    pub fn with_charset(
        meta_data_buffer: M,
        values_buffer: V,
        charset: CounterCharset,
    ) -> Result<Self, AgronaError> {
        meta_data_buffer.verify_alignment()?;
        values_buffer.verify_alignment()?;
        let required_meta = values_buffer.capacity().checked_mul(4).ok_or_else(|| {
            AgronaError::InvalidArgument("values_buffer capacity overflow".to_string())
        })?;
        if meta_data_buffer.capacity() < required_meta {
            return Err(AgronaError::InvalidArgument(format!(
                "metadata buffer capacity={} < required {}",
                meta_data_buffer.capacity(),
                required_meta
            )));
        }
        let num_counters = values_buffer.capacity() / Self::COUNTER_LENGTH;
        if num_counters > (i32::MAX as usize) + 1 {
            return Err(AgronaError::InvalidArgument(format!(
                "values_buffer capacity={} exceeds maximum representable counter count",
                values_buffer.capacity()
            )));
        }
        let max_counter_id = if num_counters == 0 {
            -1
        } else {
            (num_counters - 1) as i32
        };
        Ok(Self {
            meta_data_buffer,
            values_buffer,
            max_counter_id,
            charset,
        })
    }

    #[inline]
    pub fn meta_data_buffer(&self) -> &M {
        &self.meta_data_buffer
    }

    #[inline]
    pub fn values_buffer(&self) -> &V {
        &self.values_buffer
    }

    #[inline]
    pub fn max_counter_id(&self) -> i32 {
        self.max_counter_id
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        if self.max_counter_id < 0 {
            0
        } else {
            (self.max_counter_id as usize) + 1
        }
    }

    #[inline]
    pub fn charset(&self) -> CounterCharset {
        self.charset
    }

    #[inline]
    pub fn validate_counter_id(&self, counter_id: i32) -> Result<(), AgronaError> {
        if counter_id < 0 || counter_id > self.max_counter_id {
            return Err(AgronaError::InvalidArgument(format!(
                "counter_id={counter_id} out of range 0..={}",
                self.max_counter_id
            )));
        }
        Ok(())
    }

    #[inline]
    pub fn get_counter_value(&self, counter_id: i32) -> Result<i64, AgronaError> {
        self.validate_counter_id(counter_id)?;
        Ok(self
            .values_buffer
            .get_i64_acquire(Self::counter_offset(counter_id)))
    }

    #[inline]
    pub fn get_counter_registration_id(&self, counter_id: i32) -> Result<i64, AgronaError> {
        self.validate_counter_id(counter_id)?;
        Ok(self
            .values_buffer
            .get_i64_acquire(Self::counter_offset(counter_id) + Self::REGISTRATION_ID_OFFSET))
    }

    #[inline]
    pub fn get_counter_owner_id(&self, counter_id: i32) -> Result<i64, AgronaError> {
        self.validate_counter_id(counter_id)?;
        Ok(self
            .values_buffer
            .get_i64_opaque(Self::counter_offset(counter_id) + Self::OWNER_ID_OFFSET))
    }

    #[inline]
    pub fn get_counter_reference_id(&self, counter_id: i32) -> Result<i64, AgronaError> {
        self.validate_counter_id(counter_id)?;
        Ok(self
            .values_buffer
            .get_i64_opaque(Self::counter_offset(counter_id) + Self::REFERENCE_ID_OFFSET))
    }

    #[inline]
    pub fn get_counter_state(&self, counter_id: i32) -> Result<i32, AgronaError> {
        self.validate_counter_id(counter_id)?;
        Ok(self
            .meta_data_buffer
            .get_i32_acquire(Self::meta_data_offset(counter_id)))
    }

    #[inline]
    pub fn get_counter_type_id(&self, counter_id: i32) -> Result<i32, AgronaError> {
        self.validate_counter_id(counter_id)?;
        Ok(self
            .meta_data_buffer
            .get_i32_opaque(Self::meta_data_offset(counter_id) + Self::TYPE_ID_OFFSET))
    }

    #[inline]
    pub fn get_free_for_reuse_deadline(&self, counter_id: i32) -> Result<i64, AgronaError> {
        self.validate_counter_id(counter_id)?;
        Ok(self.meta_data_buffer.get_i64_opaque(
            Self::meta_data_offset(counter_id) + Self::FREE_FOR_REUSE_DEADLINE_OFFSET,
        ))
    }

    pub fn get_counter_label(&self, counter_id: i32) -> Result<String, AgronaError> {
        self.validate_counter_id(counter_id)?;
        Ok(self.label_value(Self::meta_data_offset(counter_id)))
    }

    pub fn get_counter_key(&self, counter_id: i32, dst: &mut [u8; 112]) -> Result<(), AgronaError> {
        self.validate_counter_id(counter_id)?;
        let off = Self::meta_data_offset(counter_id) + Self::KEY_OFFSET;
        self.meta_data_buffer.get_bytes_relaxed(off, dst);
        Ok(())
    }

    fn read_label<'a>(
        &self,
        meta_offset: usize,
        buf: &'a mut [u8; MAX_LABEL_LEN],
        fallback: &'a mut String,
    ) -> &'a str {
        let label_size = self
            .meta_data_buffer
            .get_i32_acquire(meta_offset + Self::LABEL_OFFSET)
            .clamp(0, Self::MAX_LABEL_LENGTH as i32) as usize;
        if label_size == 0 {
            return "";
        }
        let slice = &mut buf[..label_size];
        self.meta_data_buffer
            .get_bytes_relaxed(meta_offset + Self::LABEL_OFFSET + SIZE_OF_INT, slice);
        match self.charset {
            CounterCharset::Utf8 => match core::str::from_utf8(slice) {
                Ok(s) => s,
                Err(_) => {
                    *fallback = String::from_utf8_lossy(slice).into_owned();
                    fallback.as_str()
                }
            },
            CounterCharset::Ascii => {
                for b in slice.iter_mut() {
                    if *b > 127 {
                        *b = b'?';
                    }
                }
                // SAFETY: every byte is <= 127, so `slice` is valid ASCII UTF-8.
                unsafe { core::str::from_utf8_unchecked(slice) }
            }
        }
    }

    fn label_value(&self, meta_offset: usize) -> String {
        let mut buf = [0u8; MAX_LABEL_LEN];
        let mut fallback = String::new();
        self.read_label(meta_offset, &mut buf, &mut fallback)
            .to_owned()
    }

    pub fn for_each<F: FnMut(i32, &str)>(&self, mut consumer: F) {
        let mut buf = [0u8; MAX_LABEL_LEN];
        let mut fallback = String::new();
        for counter_id in 0..=self.max_counter_id {
            let meta_offset = Self::meta_data_offset(counter_id);
            let state = self.meta_data_buffer.get_i32_acquire(meta_offset);
            if state == Self::RECORD_ALLOCATED {
                let label = self.read_label(meta_offset, &mut buf, &mut fallback);
                consumer(counter_id, label);
            } else if state == Self::RECORD_UNUSED {
                break;
            }
        }
    }

    pub fn for_each_value<F: FnMut(i64, i32, &str)>(&self, mut consumer: F) {
        let mut buf = [0u8; MAX_LABEL_LEN];
        let mut fallback = String::new();
        for counter_id in 0..=self.max_counter_id {
            let meta_offset = Self::meta_data_offset(counter_id);
            let state = self.meta_data_buffer.get_i32_acquire(meta_offset);
            if state == Self::RECORD_ALLOCATED {
                let value = self
                    .values_buffer
                    .get_i64_acquire(Self::counter_offset(counter_id));
                let label = self.read_label(meta_offset, &mut buf, &mut fallback);
                consumer(value, counter_id, label);
            } else if state == Self::RECORD_UNUSED {
                break;
            }
        }
    }

    pub fn for_each_metadata<F: FnMut(i32, i32, UnsafeBufferRef<'_>, &str)>(
        &self,
        mut consumer: F,
    ) {
        let mut label_buf = [0u8; MAX_LABEL_LEN];
        let mut fallback = String::new();
        let mut key_buf = [0u8; MAX_KEY_LEN];
        for counter_id in 0..=self.max_counter_id {
            let meta_offset = Self::meta_data_offset(counter_id);
            let state = self.meta_data_buffer.get_i32_acquire(meta_offset);
            if state == Self::RECORD_ALLOCATED {
                let type_id = self
                    .meta_data_buffer
                    .get_i32_opaque(meta_offset + Self::TYPE_ID_OFFSET);
                let label = self.read_label(meta_offset, &mut label_buf, &mut fallback);
                self.meta_data_buffer
                    .get_bytes_relaxed(meta_offset + Self::KEY_OFFSET, &mut key_buf);
                consumer(counter_id, type_id, UnsafeBufferRef::new(&key_buf), label);
            } else if state == Self::RECORD_UNUSED {
                break;
            }
        }
    }

    pub fn find_by_registration_id(&self, registration_id: i64) -> i32 {
        for counter_id in 0..=self.max_counter_id {
            let meta_offset = Self::meta_data_offset(counter_id);
            let state = self.meta_data_buffer.get_i32_acquire(meta_offset);
            if state == Self::RECORD_ALLOCATED {
                let reg_id = self.values_buffer.get_i64_acquire(
                    Self::counter_offset(counter_id) + Self::REGISTRATION_ID_OFFSET,
                );
                if reg_id == registration_id {
                    return counter_id;
                }
            } else if state == Self::RECORD_UNUSED {
                break;
            }
        }
        Self::NULL_COUNTER_ID
    }

    pub fn find_by_type_id_and_registration_id(&self, type_id: i32, registration_id: i64) -> i32 {
        for counter_id in 0..=self.max_counter_id {
            let meta_offset = Self::meta_data_offset(counter_id);
            let state = self.meta_data_buffer.get_i32_acquire(meta_offset);
            if state == Self::RECORD_ALLOCATED {
                let rec_type_id = self
                    .meta_data_buffer
                    .get_i32_opaque(meta_offset + Self::TYPE_ID_OFFSET);
                if rec_type_id == type_id {
                    let reg_id = self.values_buffer.get_i64_acquire(
                        Self::counter_offset(counter_id) + Self::REGISTRATION_ID_OFFSET,
                    );
                    if reg_id == registration_id {
                        return counter_id;
                    }
                }
            } else if state == Self::RECORD_UNUSED {
                break;
            }
        }
        Self::NULL_COUNTER_ID
    }

    /// Iterates every allocated counter whose type matches `type_id`, yielding
    /// `(counter_id, key_view, label)` with `key_view` holding an atomic snapshot of the key bytes.
    pub fn for_each_with_type_id<F: FnMut(i32, UnsafeBufferRef<'_>, &str)>(
        &self,
        type_id: i32,
        mut consumer: F,
    ) {
        let mut label_buf = [0u8; MAX_LABEL_LEN];
        let mut fallback = String::new();
        let mut key_buf = [0u8; MAX_KEY_LEN];
        for counter_id in 0..=self.max_counter_id {
            let meta_offset = Self::meta_data_offset(counter_id);
            let state = self.meta_data_buffer.get_i32_acquire(meta_offset);
            if state == Self::RECORD_ALLOCATED {
                let rec_type_id = self
                    .meta_data_buffer
                    .get_i32_opaque(meta_offset + Self::TYPE_ID_OFFSET);
                if rec_type_id == type_id {
                    let label = self.read_label(meta_offset, &mut label_buf, &mut fallback);
                    self.meta_data_buffer
                        .get_bytes_relaxed(meta_offset + Self::KEY_OFFSET, &mut key_buf);
                    consumer(counter_id, UnsafeBufferRef::new(&key_buf), label);
                }
            } else if state == Self::RECORD_UNUSED {
                break;
            }
        }
    }

    /// Finds the first allocated counter matching `type_id` for which `key_predicate(key_view)`
    /// returns `true`, or returns [`Self::NULL_COUNTER_ID`].
    pub fn find_by_type_id_and_key<F: FnMut(UnsafeBufferRef<'_>) -> bool>(
        &self,
        type_id: i32,
        mut key_predicate: F,
    ) -> i32 {
        let mut key_buf = [0u8; MAX_KEY_LEN];
        for counter_id in 0..=self.max_counter_id {
            let meta_offset = Self::meta_data_offset(counter_id);
            let state = self.meta_data_buffer.get_i32_acquire(meta_offset);
            if state == Self::RECORD_ALLOCATED {
                let rec_type_id = self
                    .meta_data_buffer
                    .get_i32_opaque(meta_offset + Self::TYPE_ID_OFFSET);
                if rec_type_id == type_id {
                    self.meta_data_buffer
                        .get_bytes_relaxed(meta_offset + Self::KEY_OFFSET, &mut key_buf);
                    if key_predicate(UnsafeBufferRef::new(&key_buf)) {
                        return counter_id;
                    }
                }
            } else if state == Self::RECORD_UNUSED {
                break;
            }
        }
        Self::NULL_COUNTER_ID
    }
}

/// Allocator and lifecycle manager for off-heap counters matching
/// `org.agrona.concurrent.status.CountersManager`.
///
/// # Example
/// ```
/// use agrona::buffer::AtomicAlignedBuffer;
/// use agrona::concurrent::status::CountersManager;
///
/// let mut mgr = CountersManager::new(
///     AtomicAlignedBuffer::new(512 * 2),
///     AtomicAlignedBuffer::new(128 * 2),
/// )
/// .unwrap();
/// let id = mgr.allocate("frames-rx").unwrap();
/// mgr.set_counter_value(id, 42).unwrap();
/// assert_eq!(mgr.reader().get_counter_value(id).unwrap(), 42);
/// ```
pub struct CountersManager<
    M: AtomicBuffer = UnsafeBuffer,
    V: AtomicBuffer = UnsafeBuffer,
    C: EpochClock = CachedEpochClock,
> {
    reader: CountersReader<M, V>,
    epoch_clock: C,
    free_to_reuse_timeout_ms: i64,
    high_water_mark_id: i32,
    free_list: VecDeque<i32>,
}

impl<M: AtomicBuffer, V: AtomicBuffer> CountersManager<M, V, CachedEpochClock> {
    pub fn new(meta_data_buffer: M, values_buffer: V) -> Result<Self, AgronaError> {
        Self::with_clock(
            meta_data_buffer,
            values_buffer,
            CounterCharset::Utf8,
            CachedEpochClock::new(),
            0,
        )
    }
}

impl<M: AtomicBuffer, V: AtomicBuffer, C: EpochClock> CountersManager<M, V, C> {
    pub fn with_clock(
        meta_data_buffer: M,
        values_buffer: V,
        charset: CounterCharset,
        epoch_clock: C,
        free_to_reuse_timeout_ms: i64,
    ) -> Result<Self, AgronaError> {
        if !meta_data_buffer.is_writable() || !values_buffer.is_writable() {
            return Err(AgronaError::InvalidArgument(
                "CountersManager metadata and values buffers must be writable".to_string(),
            ));
        }
        let reader = CountersReader::with_charset(meta_data_buffer, values_buffer, charset)?;
        Ok(Self {
            reader,
            epoch_clock,
            free_to_reuse_timeout_ms,
            high_water_mark_id: -1,
            free_list: VecDeque::new(),
        })
    }

    #[inline]
    pub fn reader(&self) -> &CountersReader<M, V> {
        &self.reader
    }

    #[inline]
    pub fn epoch_clock(&self) -> &C {
        &self.epoch_clock
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.reader.capacity()
    }

    pub fn available(&self) -> usize {
        let mut free_reusable = 0usize;
        if !self.free_list.is_empty() {
            let now_ms = self.epoch_clock.time();
            for &id in &self.free_list {
                let deadline = self.reader.meta_data_buffer.get_i64_opaque(
                    CountersReader::<M, V>::meta_data_offset(id)
                        + CountersReader::<M, V>::FREE_FOR_REUSE_DEADLINE_OFFSET,
                );
                if now_ms >= deadline {
                    free_reusable += 1;
                }
            }
        }
        let remaining_unallocated =
            (self.capacity() as i64 - (self.high_water_mark_id as i64 + 1)).max(0) as usize;
        remaining_unallocated + free_reusable
    }

    #[inline]
    fn next_counter_id(&mut self) -> Result<(i32, bool), AgronaError> {
        if !self.free_list.is_empty() {
            let now_ms = self.epoch_clock.time();
            for idx in 0..self.free_list.len() {
                let counter_id = self.free_list[idx];
                let deadline = self.reader.meta_data_buffer.get_i64_opaque(
                    CountersReader::<M, V>::meta_data_offset(counter_id)
                        + CountersReader::<M, V>::FREE_FOR_REUSE_DEADLINE_OFFSET,
                );
                if now_ms >= deadline {
                    self.free_list.remove(idx);
                    let off = CountersReader::<M, V>::counter_offset(counter_id);
                    self.reader.values_buffer.put_i64_release(
                        off + CountersReader::<M, V>::REGISTRATION_ID_OFFSET,
                        CountersReader::<M, V>::DEFAULT_REGISTRATION_ID,
                    );
                    self.reader.values_buffer.put_i64_opaque(
                        off + CountersReader::<M, V>::OWNER_ID_OFFSET,
                        CountersReader::<M, V>::DEFAULT_OWNER_ID,
                    );
                    self.reader.values_buffer.put_i64_opaque(
                        off + CountersReader::<M, V>::REFERENCE_ID_OFFSET,
                        CountersReader::<M, V>::DEFAULT_REFERENCE_ID,
                    );
                    self.reader.values_buffer.put_i64_release(off, 0);
                    return Ok((counter_id, true));
                }
            }
        }

        let next_id = self.high_water_mark_id.checked_add(1).ok_or_else(|| {
            AgronaError::InvalidState("max counter id i32::MAX reached".to_string())
        })?;
        if next_id > self.reader.max_counter_id {
            return Err(AgronaError::InvalidState(format!(
                "unable to allocate counter, maxCounterId={} reached",
                self.reader.max_counter_id
            )));
        }
        self.high_water_mark_id = next_id;
        Ok((next_id, false))
    }

    fn allocate_with_key_bytes(
        &mut self,
        label: &str,
        type_id: i32,
        key_bytes: &[u8; 112],
    ) -> Result<i32, AgronaError> {
        let (counter_id, _) = self.next_counter_id()?;
        let meta_offset = CountersReader::<M, V>::meta_data_offset(counter_id);
        self.reader.meta_data_buffer.put_i32_opaque(
            meta_offset + CountersReader::<M, V>::TYPE_ID_OFFSET,
            type_id,
        );
        self.reader
            .meta_data_buffer
            .put_bytes_at(meta_offset + CountersReader::<M, V>::KEY_OFFSET, key_bytes);
        self.put_label_at(meta_offset, label);
        self.reader.meta_data_buffer.put_i64_opaque(
            meta_offset + CountersReader::<M, V>::FREE_FOR_REUSE_DEADLINE_OFFSET,
            CountersReader::<M, V>::NOT_FREE_TO_REUSE,
        );
        self.reader
            .meta_data_buffer
            .put_i32_release(meta_offset, CountersReader::<M, V>::RECORD_ALLOCATED);
        Ok(counter_id)
    }

    pub fn allocate(&mut self, label: &str) -> Result<i32, AgronaError> {
        self.allocate_with_type(CountersReader::<M, V>::DEFAULT_TYPE_ID, label)
    }

    pub fn allocate_with_type(&mut self, type_id: i32, label: &str) -> Result<i32, AgronaError> {
        let (counter_id, _) = self.next_counter_id()?;
        let meta_offset = CountersReader::<M, V>::meta_data_offset(counter_id);
        self.reader.meta_data_buffer.put_i32_opaque(
            meta_offset + CountersReader::<M, V>::TYPE_ID_OFFSET,
            type_id,
        );
        self.put_label_at(meta_offset, label);
        self.reader.meta_data_buffer.put_i64_opaque(
            meta_offset + CountersReader::<M, V>::FREE_FOR_REUSE_DEADLINE_OFFSET,
            CountersReader::<M, V>::NOT_FREE_TO_REUSE,
        );
        self.reader
            .meta_data_buffer
            .put_i32_release(meta_offset, CountersReader::<M, V>::RECORD_ALLOCATED);
        Ok(counter_id)
    }

    pub fn allocate_with_key<F>(
        &mut self,
        label: &str,
        type_id: i32,
        mut key_writer: F,
    ) -> Result<i32, AgronaError>
    where
        F: FnMut(&mut [u8; 112]),
    {
        let mut key_buf = [0u8; 112];
        key_writer(&mut key_buf);
        self.allocate_with_key_bytes(label, type_id, &key_buf)
    }

    pub fn allocate_with_key_buffer<F>(
        &mut self,
        label: &str,
        type_id: i32,
        mut key_writer: F,
    ) -> Result<i32, AgronaError>
    where
        F: FnMut(&mut UnsafeBufferMut<'_>),
    {
        let mut key_buf = [0u8; 112];
        {
            let mut key_view = UnsafeBufferMut::new(&mut key_buf);
            key_writer(&mut key_view);
        }
        self.allocate_with_key_bytes(label, type_id, &key_buf)
    }

    pub fn allocate_raw(
        &mut self,
        type_id: i32,
        key: &[u8],
        label: &[u8],
    ) -> Result<i32, AgronaError> {
        let (counter_id, _) = self.next_counter_id()?;
        let meta_offset = CountersReader::<M, V>::meta_data_offset(counter_id);
        self.reader.meta_data_buffer.put_i32_opaque(
            meta_offset + CountersReader::<M, V>::TYPE_ID_OFFSET,
            type_id,
        );
        let key_len = key.len().min(CountersReader::<M, V>::MAX_KEY_LENGTH);
        if key_len > 0 {
            self.reader.meta_data_buffer.put_bytes_at(
                meta_offset + CountersReader::<M, V>::KEY_OFFSET,
                &key[..key_len],
            );
        }
        let label_len = label.len().min(CountersReader::<M, V>::MAX_LABEL_LENGTH);
        if label_len > 0 {
            self.reader.meta_data_buffer.put_bytes_at(
                meta_offset + CountersReader::<M, V>::LABEL_OFFSET + SIZE_OF_INT,
                &label[..label_len],
            );
        }
        self.reader.meta_data_buffer.put_i32_release(
            meta_offset + CountersReader::<M, V>::LABEL_OFFSET,
            label_len as i32,
        );
        self.reader.meta_data_buffer.put_i64_opaque(
            meta_offset + CountersReader::<M, V>::FREE_FOR_REUSE_DEADLINE_OFFSET,
            CountersReader::<M, V>::NOT_FREE_TO_REUSE,
        );
        self.reader
            .meta_data_buffer
            .put_i32_release(meta_offset, CountersReader::<M, V>::RECORD_ALLOCATED);
        Ok(counter_id)
    }

    /// Allocates a counter and returns an [`AtomicCounter`] handle backed by a clone of `values_buffer`.
    /// Callers remain responsible for calling [`Self::free`] when the counter is no longer needed.
    pub fn new_counter(&mut self, label: &str) -> Result<AtomicCounter<V>, AgronaError>
    where
        V: Clone,
    {
        let id = self.allocate(label)?;
        AtomicCounter::new(self.reader.values_buffer.clone(), id)
    }

    /// Allocates a counter with `type_id` and returns an [`AtomicCounter`] backed by a clone of `values_buffer`.
    /// Callers remain responsible for calling [`Self::free`] when the counter is no longer needed.
    pub fn new_counter_with_type(
        &mut self,
        type_id: i32,
        label: &str,
    ) -> Result<AtomicCounter<V>, AgronaError>
    where
        V: Clone,
    {
        let id = self.allocate_with_type(type_id, label)?;
        AtomicCounter::new(self.reader.values_buffer.clone(), id)
    }

    /// Allocates a counter with key and returns an [`AtomicCounter`] backed by a clone of `values_buffer`.
    /// Callers remain responsible for calling [`Self::free`] when the counter is no longer needed.
    pub fn new_counter_with_key<F>(
        &mut self,
        label: &str,
        type_id: i32,
        key_writer: F,
    ) -> Result<AtomicCounter<V>, AgronaError>
    where
        V: Clone,
        F: FnMut(&mut [u8; 112]),
    {
        let id = self.allocate_with_key(label, type_id, key_writer)?;
        AtomicCounter::new(self.reader.values_buffer.clone(), id)
    }

    /// Allocates a counter and returns an [`UnsafeBufferPosition`] backed by a clone of `values_buffer`.
    /// Callers remain responsible for calling [`Self::free`] when the position is no longer needed.
    pub fn new_position(&mut self, label: &str) -> Result<UnsafeBufferPosition<V>, AgronaError>
    where
        V: Clone,
    {
        let id = self.allocate(label)?;
        UnsafeBufferPosition::new(self.reader.values_buffer.clone(), id)
    }

    /// Allocates a counter with `type_id` and returns an [`UnsafeBufferPosition`] backed by a clone of `values_buffer`.
    /// Callers remain responsible for calling [`Self::free`] when the position is no longer needed.
    pub fn new_position_with_type(
        &mut self,
        type_id: i32,
        label: &str,
    ) -> Result<UnsafeBufferPosition<V>, AgronaError>
    where
        V: Clone,
    {
        let id = self.allocate_with_type(type_id, label)?;
        UnsafeBufferPosition::new(self.reader.values_buffer.clone(), id)
    }

    /// Allocates a counter with key and returns an [`UnsafeBufferPosition`] backed by a clone of `values_buffer`.
    /// Callers remain responsible for calling [`Self::free`] when the position is no longer needed.
    pub fn new_position_with_key<F>(
        &mut self,
        label: &str,
        type_id: i32,
        key_writer: F,
    ) -> Result<UnsafeBufferPosition<V>, AgronaError>
    where
        V: Clone,
        F: FnMut(&mut [u8; 112]),
    {
        let id = self.allocate_with_key(label, type_id, key_writer)?;
        UnsafeBufferPosition::new(self.reader.values_buffer.clone(), id)
    }

    pub fn free(&mut self, counter_id: i32) -> Result<(), AgronaError> {
        self.reader.validate_counter_id(counter_id)?;
        let meta_offset = CountersReader::<M, V>::meta_data_offset(counter_id);
        let state = self.reader.meta_data_buffer.get_i32_volatile(meta_offset);
        if state != CountersReader::<M, V>::RECORD_ALLOCATED {
            return Err(AgronaError::InvalidState(format!(
                "counter not allocated: counter_id={counter_id} state={state}"
            )));
        }
        self.reader
            .meta_data_buffer
            .put_i32_release(meta_offset, CountersReader::<M, V>::RECORD_RECLAIMED);
        self.reader.meta_data_buffer.set_memory_at(
            meta_offset + CountersReader::<M, V>::KEY_OFFSET,
            CountersReader::<M, V>::MAX_KEY_LENGTH,
            0,
        );
        let deadline = self
            .epoch_clock
            .time()
            .saturating_add(self.free_to_reuse_timeout_ms);
        self.reader.meta_data_buffer.put_i64_opaque(
            meta_offset + CountersReader::<M, V>::FREE_FOR_REUSE_DEADLINE_OFFSET,
            deadline,
        );
        self.free_list.push_back(counter_id);
        Ok(())
    }

    pub fn set_counter_value(&mut self, counter_id: i32, value: i64) -> Result<(), AgronaError> {
        self.reader.validate_counter_id(counter_id)?;
        self.reader
            .values_buffer
            .put_i64_release(CountersReader::<M, V>::counter_offset(counter_id), value);
        Ok(())
    }

    pub fn set_counter_registration_id(
        &mut self,
        counter_id: i32,
        registration_id: i64,
    ) -> Result<(), AgronaError> {
        self.reader.validate_counter_id(counter_id)?;
        self.reader.values_buffer.put_i64_release(
            CountersReader::<M, V>::counter_offset(counter_id)
                + CountersReader::<M, V>::REGISTRATION_ID_OFFSET,
            registration_id,
        );
        Ok(())
    }

    pub fn set_counter_owner_id(
        &mut self,
        counter_id: i32,
        owner_id: i64,
    ) -> Result<(), AgronaError> {
        self.reader.validate_counter_id(counter_id)?;
        self.reader.values_buffer.put_i64_opaque(
            CountersReader::<M, V>::counter_offset(counter_id)
                + CountersReader::<M, V>::OWNER_ID_OFFSET,
            owner_id,
        );
        Ok(())
    }

    pub fn set_counter_reference_id(
        &mut self,
        counter_id: i32,
        reference_id: i64,
    ) -> Result<(), AgronaError> {
        self.reader.validate_counter_id(counter_id)?;
        self.reader.values_buffer.put_i64_opaque(
            CountersReader::<M, V>::counter_offset(counter_id)
                + CountersReader::<M, V>::REFERENCE_ID_OFFSET,
            reference_id,
        );
        Ok(())
    }

    pub fn set_counter_label(&mut self, counter_id: i32, label: &str) -> Result<(), AgronaError> {
        self.reader.validate_counter_id(counter_id)?;
        self.put_label_at(CountersReader::<M, V>::meta_data_offset(counter_id), label);
        Ok(())
    }

    pub fn set_counter_key(&mut self, counter_id: i32, key: &[u8]) -> Result<(), AgronaError> {
        self.reader.validate_counter_id(counter_id)?;
        if key.len() > CountersReader::<M, V>::MAX_KEY_LENGTH {
            return Err(AgronaError::InvalidArgument(format!(
                "key length {} > MAX_KEY_LENGTH={}",
                key.len(),
                CountersReader::<M, V>::MAX_KEY_LENGTH
            )));
        }
        let off = CountersReader::<M, V>::meta_data_offset(counter_id)
            + CountersReader::<M, V>::KEY_OFFSET;
        self.reader.meta_data_buffer.put_bytes_at(off, key);
        Ok(())
    }

    pub fn append_to_label(&mut self, counter_id: i32, suffix: &str) -> Result<(), AgronaError> {
        self.reader.validate_counter_id(counter_id)?;
        let meta_offset = CountersReader::<M, V>::meta_data_offset(counter_id);
        let existing_len =
            self.reader
                .meta_data_buffer
                .get_i32_volatile(meta_offset + CountersReader::<M, V>::LABEL_OFFSET)
                .clamp(0, CountersReader::<M, V>::MAX_LABEL_LENGTH as i32) as usize;
        let max_suffix = CountersReader::<M, V>::MAX_LABEL_LENGTH - existing_len;
        let mut buf = [0u8; MAX_LABEL_LEN];
        let encoded_len = self.encode_label_into(suffix, max_suffix, &mut buf);
        if encoded_len > 0 {
            self.reader.meta_data_buffer.put_bytes_at(
                meta_offset + CountersReader::<M, V>::LABEL_OFFSET + SIZE_OF_INT + existing_len,
                &buf[..encoded_len],
            );
            self.reader.meta_data_buffer.put_i32_release(
                meta_offset + CountersReader::<M, V>::LABEL_OFFSET,
                (existing_len + encoded_len) as i32,
            );
        }
        Ok(())
    }

    fn encode_label_into(
        &self,
        label: &str,
        max_bytes: usize,
        buf: &mut [u8; MAX_LABEL_LEN],
    ) -> usize {
        let limit = max_bytes.min(buf.len());
        match self.reader.charset {
            CounterCharset::Utf8 => {
                let bytes = label.as_bytes();
                let mut cap = bytes.len().min(limit);
                while cap > 0 && !label.is_char_boundary(cap) {
                    cap -= 1;
                }
                buf[..cap].copy_from_slice(&bytes[..cap]);
                cap
            }
            CounterCharset::Ascii => {
                if label.is_ascii() {
                    let cap = label.len().min(limit);
                    buf[..cap].copy_from_slice(&label.as_bytes()[..cap]);
                    return cap;
                }
                let mut len = 0usize;
                for c in label.chars().take(limit) {
                    buf[len] = if (c as u32) <= 127 { c as u8 } else { b'?' };
                    len += 1;
                }
                len
            }
        }
    }

    fn put_label_at(&self, meta_offset: usize, label: &str) {
        let data_off = meta_offset + CountersReader::<M, V>::LABEL_OFFSET + SIZE_OF_INT;
        let max_len = CountersReader::<M, V>::MAX_LABEL_LENGTH;
        let encoded_len = match self.reader.charset {
            CounterCharset::Utf8 => {
                let bytes = label.as_bytes();
                let mut cap = bytes.len().min(max_len);
                while cap > 0 && !label.is_char_boundary(cap) {
                    cap -= 1;
                }
                if cap > 0 {
                    self.reader
                        .meta_data_buffer
                        .put_bytes_at(data_off, &bytes[..cap]);
                }
                cap
            }
            CounterCharset::Ascii => {
                if label.is_ascii() {
                    let cap = label.len().min(max_len);
                    if cap > 0 {
                        self.reader
                            .meta_data_buffer
                            .put_bytes_at(data_off, &label.as_bytes()[..cap]);
                    }
                    cap
                } else {
                    let mut buf = [0u8; MAX_LABEL_LEN];
                    let len = self.encode_label_into(label, max_len, &mut buf);
                    if len > 0 {
                        self.reader
                            .meta_data_buffer
                            .put_bytes_at(data_off, &buf[..len]);
                    }
                    len
                }
            }
        };
        self.reader.meta_data_buffer.put_i32_release(
            meta_offset + CountersReader::<M, V>::LABEL_OFFSET,
            encoded_len as i32,
        );
    }
}

/// Thread-safe lock-protected wrapper around [`CountersManager`] while keeping reader queries
/// lock-free.
pub struct ConcurrentCountersManager<
    M: AtomicBuffer = UnsafeBuffer,
    V: AtomicBuffer = UnsafeBuffer,
    C: EpochClock = CachedEpochClock,
> {
    // Declare `reader` before `inner` so raw views drop before `inner` releases owned buffers.
    reader: CountersReader<UnsafeBuffer, UnsafeBuffer>,
    inner: Mutex<CountersManager<M, V, C>>,
}

impl<M: AtomicBuffer, V: AtomicBuffer> ConcurrentCountersManager<M, V, CachedEpochClock> {
    pub fn from_buffers(meta_data_buffer: M, values_buffer: V) -> Result<Self, AgronaError> {
        Self::new(CountersManager::new(meta_data_buffer, values_buffer)?)
    }
}

impl<M: AtomicBuffer, V: AtomicBuffer, C: EpochClock> ConcurrentCountersManager<M, V, C> {
    pub fn with_clock(
        meta_data_buffer: M,
        values_buffer: V,
        charset: CounterCharset,
        epoch_clock: C,
        free_to_reuse_timeout_ms: i64,
    ) -> Result<Self, AgronaError> {
        Self::new(CountersManager::with_clock(
            meta_data_buffer,
            values_buffer,
            charset,
            epoch_clock,
            free_to_reuse_timeout_ms,
        )?)
    }

    pub fn new(manager: CountersManager<M, V, C>) -> Result<Self, AgronaError> {
        let meta_view = unsafe {
            UnsafeBuffer::from_raw_parts(
                manager.reader.meta_data_buffer.raw_ptr(),
                manager.reader.meta_data_buffer.capacity(),
            )
        };
        let val_view = unsafe {
            UnsafeBuffer::from_raw_parts(
                manager.reader.values_buffer.raw_ptr(),
                manager.reader.values_buffer.capacity(),
            )
        };
        let reader = CountersReader::with_charset(meta_view, val_view, manager.reader.charset)?;
        Ok(Self {
            reader,
            inner: Mutex::new(manager),
        })
    }

    #[inline]
    pub fn reader(&self) -> &CountersReader<UnsafeBuffer, UnsafeBuffer> {
        &self.reader
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.reader.capacity()
    }

    pub fn available(&self) -> usize {
        self.inner
            .lock()
            .expect("poisoned ConcurrentCountersManager")
            .available()
    }

    pub fn allocate(&self, label: &str) -> Result<i32, AgronaError> {
        self.inner
            .lock()
            .expect("poisoned ConcurrentCountersManager")
            .allocate(label)
    }

    pub fn allocate_with_type(&self, type_id: i32, label: &str) -> Result<i32, AgronaError> {
        self.inner
            .lock()
            .expect("poisoned ConcurrentCountersManager")
            .allocate_with_type(type_id, label)
    }

    pub fn allocate_with_key<F>(
        &self,
        label: &str,
        type_id: i32,
        mut key_writer: F,
    ) -> Result<i32, AgronaError>
    where
        F: FnMut(&mut [u8; 112]),
    {
        let mut key_buf = [0u8; 112];
        key_writer(&mut key_buf);
        self.inner
            .lock()
            .expect("poisoned ConcurrentCountersManager")
            .allocate_with_key_bytes(label, type_id, &key_buf)
    }

    pub fn allocate_with_key_buffer<F>(
        &self,
        label: &str,
        type_id: i32,
        mut key_writer: F,
    ) -> Result<i32, AgronaError>
    where
        F: FnMut(&mut UnsafeBufferMut<'_>),
    {
        let mut key_buf = [0u8; 112];
        {
            let mut key_view = UnsafeBufferMut::new(&mut key_buf);
            key_writer(&mut key_view);
        }
        self.inner
            .lock()
            .expect("poisoned ConcurrentCountersManager")
            .allocate_with_key_bytes(label, type_id, &key_buf)
    }

    pub fn allocate_raw(&self, type_id: i32, key: &[u8], label: &[u8]) -> Result<i32, AgronaError> {
        self.inner
            .lock()
            .expect("poisoned ConcurrentCountersManager")
            .allocate_raw(type_id, key, label)
    }

    /// Allocates a counter and returns an [`AtomicCounter`] backed by a clone of `values_buffer`.
    /// Callers must call [`Self::free`] unless using [`Self::new_counter_managed`].
    pub fn new_counter(&self, label: &str) -> Result<AtomicCounter<V>, AgronaError>
    where
        V: Clone,
    {
        self.inner
            .lock()
            .expect("poisoned ConcurrentCountersManager")
            .new_counter(label)
    }

    /// Allocates a counter with `type_id` and returns an [`AtomicCounter`] backed by a clone of `values_buffer`.
    /// Callers must call [`Self::free`] unless using [`Self::new_counter_with_type_managed`].
    pub fn new_counter_with_type(
        &self,
        type_id: i32,
        label: &str,
    ) -> Result<AtomicCounter<V>, AgronaError>
    where
        V: Clone,
    {
        self.inner
            .lock()
            .expect("poisoned ConcurrentCountersManager")
            .new_counter_with_type(type_id, label)
    }

    /// Allocates a counter with key and returns an [`AtomicCounter`] backed by a clone of `values_buffer`.
    /// Callers must call [`Self::free`] unless using [`Self::new_counter_with_key_managed`].
    pub fn new_counter_with_key<F>(
        &self,
        label: &str,
        type_id: i32,
        mut key_writer: F,
    ) -> Result<AtomicCounter<V>, AgronaError>
    where
        V: Clone,
        F: FnMut(&mut [u8; 112]),
    {
        let mut key_buf = [0u8; 112];
        key_writer(&mut key_buf);
        let mut mgr = self
            .inner
            .lock()
            .expect("poisoned ConcurrentCountersManager");
        let id = mgr.allocate_with_key_bytes(label, type_id, &key_buf)?;
        AtomicCounter::new(mgr.reader.values_buffer.clone(), id)
    }

    pub fn new_position(&self, label: &str) -> Result<UnsafeBufferPosition<V>, AgronaError>
    where
        V: Clone,
    {
        self.inner
            .lock()
            .expect("poisoned ConcurrentCountersManager")
            .new_position(label)
    }

    pub fn new_position_with_type(
        &self,
        type_id: i32,
        label: &str,
    ) -> Result<UnsafeBufferPosition<V>, AgronaError>
    where
        V: Clone,
    {
        self.inner
            .lock()
            .expect("poisoned ConcurrentCountersManager")
            .new_position_with_type(type_id, label)
    }

    pub fn new_position_with_key<F>(
        &self,
        label: &str,
        type_id: i32,
        mut key_writer: F,
    ) -> Result<UnsafeBufferPosition<V>, AgronaError>
    where
        V: Clone,
        F: FnMut(&mut [u8; 112]),
    {
        let mut key_buf = [0u8; 112];
        key_writer(&mut key_buf);
        let mut mgr = self
            .inner
            .lock()
            .expect("poisoned ConcurrentCountersManager");
        let id = mgr.allocate_with_key_bytes(label, type_id, &key_buf)?;
        UnsafeBufferPosition::new(mgr.reader.values_buffer.clone(), id)
    }

    pub fn free(&self, counter_id: i32) -> Result<(), AgronaError> {
        self.inner
            .lock()
            .expect("poisoned ConcurrentCountersManager")
            .free(counter_id)
    }

    pub fn set_counter_value(&self, counter_id: i32, value: i64) -> Result<(), AgronaError> {
        self.inner
            .lock()
            .expect("poisoned ConcurrentCountersManager")
            .set_counter_value(counter_id, value)
    }

    pub fn set_counter_registration_id(
        &self,
        counter_id: i32,
        registration_id: i64,
    ) -> Result<(), AgronaError> {
        self.inner
            .lock()
            .expect("poisoned ConcurrentCountersManager")
            .set_counter_registration_id(counter_id, registration_id)
    }

    pub fn set_counter_owner_id(&self, counter_id: i32, owner_id: i64) -> Result<(), AgronaError> {
        self.inner
            .lock()
            .expect("poisoned ConcurrentCountersManager")
            .set_counter_owner_id(counter_id, owner_id)
    }

    pub fn set_counter_reference_id(
        &self,
        counter_id: i32,
        reference_id: i64,
    ) -> Result<(), AgronaError> {
        self.inner
            .lock()
            .expect("poisoned ConcurrentCountersManager")
            .set_counter_reference_id(counter_id, reference_id)
    }

    pub fn set_counter_label(&self, counter_id: i32, label: &str) -> Result<(), AgronaError> {
        self.inner
            .lock()
            .expect("poisoned ConcurrentCountersManager")
            .set_counter_label(counter_id, label)
    }

    pub fn set_counter_key(&self, counter_id: i32, key: &[u8]) -> Result<(), AgronaError> {
        self.inner
            .lock()
            .expect("poisoned ConcurrentCountersManager")
            .set_counter_key(counter_id, key)
    }

    pub fn append_to_label(&self, counter_id: i32, suffix: &str) -> Result<(), AgronaError> {
        self.inner
            .lock()
            .expect("poisoned ConcurrentCountersManager")
            .append_to_label(counter_id, suffix)
    }
}

impl<
        M: AtomicBuffer + Send + 'static,
        V: AtomicBuffer + Clone + Send + 'static,
        C: EpochClock + Send + 'static,
    > ConcurrentCountersManager<M, V, C>
{
    fn finish_managed_counter(
        self: &Arc<Self>,
        id: i32,
        values_buf: V,
    ) -> Result<AtomicCounter<V>, AgronaError> {
        let mgr_weak = Arc::downgrade(self);
        let res = AtomicCounter::with_close_hook(values_buf, id, move |cid| {
            if let Some(arc) = mgr_weak.upgrade() {
                let _ = arc.free(cid);
            }
        });
        if res.is_err() {
            let _ = self.free(id);
        }
        res
    }

    /// Allocates a counter and binds its close/drop hook to automatically free the slot on `self`.
    pub fn new_counter_managed(
        self: &Arc<Self>,
        label: &str,
    ) -> Result<AtomicCounter<V>, AgronaError> {
        self.new_counter_with_type_managed(CountersReader::<M, V>::DEFAULT_TYPE_ID, label)
    }

    /// Allocates a counter with `type_id` and binds its close/drop hook to free the slot on `self`.
    pub fn new_counter_with_type_managed(
        self: &Arc<Self>,
        type_id: i32,
        label: &str,
    ) -> Result<AtomicCounter<V>, AgronaError> {
        let (id, values_buf) = {
            let mut mgr = self
                .inner
                .lock()
                .expect("poisoned ConcurrentCountersManager");
            let id = mgr.allocate_with_type(type_id, label)?;
            (id, mgr.reader.values_buffer.clone())
        };
        self.finish_managed_counter(id, values_buf)
    }

    /// Allocates a counter with key and binds its close/drop hook to free the slot on `self`.
    pub fn new_counter_with_key_managed<F>(
        self: &Arc<Self>,
        label: &str,
        type_id: i32,
        mut key_writer: F,
    ) -> Result<AtomicCounter<V>, AgronaError>
    where
        F: FnMut(&mut [u8; 112]),
    {
        let mut key_buf = [0u8; 112];
        key_writer(&mut key_buf);
        let (id, values_buf) = {
            let mut mgr = self
                .inner
                .lock()
                .expect("poisoned ConcurrentCountersManager");
            let id = mgr.allocate_with_key_bytes(label, type_id, &key_buf)?;
            (id, mgr.reader.values_buffer.clone())
        };
        self.finish_managed_counter(id, values_buf)
    }
}

/// Off-heap 64-bit atomic counter handle matching `org.agrona.concurrent.status.AtomicCounter`.
///
/// Verifies alignment and bounds in `new()`, while `get()` and `set()` preserve Java `SeqCst`
/// (`Volatile`) semantics without redundant per-access bounds checks.
pub struct AtomicCounter<V: AtomicBuffer = UnsafeBuffer> {
    id: i32,
    value_offset: usize,
    buffer: V,
    is_closed: AtomicBool,
    on_close: Option<Box<dyn Fn(i32) + Send + Sync>>,
}

impl<V: AtomicBuffer> AtomicCounter<V> {
    pub fn new(buffer: V, counter_id: i32) -> Result<Self, AgronaError> {
        let value_offset = CountersReader::<V, V>::checked_counter_offset(counter_id)?;
        buffer.verify_alignment()?;
        if !buffer.is_writable() {
            return Err(AgronaError::InvalidArgument(
                "AtomicCounter buffer must be writable".to_string(),
            ));
        }
        if value_offset
            .checked_add(SIZE_OF_LONG)
            .map_or(true, |end| end > buffer.capacity())
        {
            return Err(AgronaError::OutOfBounds(format!(
                "counter_id={counter_id} value_offset={value_offset} out of bounds for capacity={}",
                buffer.capacity()
            )));
        }
        Ok(Self {
            id: counter_id,
            value_offset,
            buffer,
            is_closed: AtomicBool::new(false),
            on_close: None,
        })
    }

    #[inline(always)]
    fn atomic(&self) -> &AtomicI64 {
        // SAFETY: `buffer` is 8-byte aligned and `value_offset` is 128-byte aligned inside bounds.
        unsafe { &*(self.buffer.raw_ptr().add(self.value_offset) as *const AtomicI64) }
    }

    pub fn with_close_hook<F>(buffer: V, counter_id: i32, on_close: F) -> Result<Self, AgronaError>
    where
        F: Fn(i32) + Send + Sync + 'static,
    {
        let mut c = Self::new(buffer, counter_id)?;
        c.on_close = Some(Box::new(on_close));
        Ok(c)
    }

    #[inline]
    pub fn id(&self) -> i32 {
        self.id
    }

    #[inline]
    pub fn value_offset(&self) -> usize {
        self.value_offset
    }

    #[inline]
    pub fn buffer(&self) -> &V {
        &self.buffer
    }

    #[inline]
    pub fn is_closed(&self) -> bool {
        self.is_closed.load(Ordering::Acquire)
    }

    pub fn disconnect_counters_manager(&mut self) {
        self.on_close = None;
    }

    #[inline]
    pub fn get(&self) -> i64 {
        self.atomic().load(Ordering::SeqCst)
    }

    #[inline]
    pub fn get_acquire(&self) -> i64 {
        self.atomic().load(Ordering::Acquire)
    }

    #[inline]
    pub fn get_opaque(&self) -> i64 {
        self.atomic().load(Ordering::Relaxed)
    }

    #[inline]
    pub fn get_weak(&self) -> i64 {
        self.atomic().load(Ordering::Relaxed)
    }

    #[inline]
    pub fn get_plain(&self) -> i64 {
        self.atomic().load(Ordering::Relaxed)
    }

    #[inline]
    pub fn set(&self, value: i64) {
        self.atomic().store(value, Ordering::SeqCst);
    }

    #[inline]
    pub fn set_release(&self, value: i64) {
        self.atomic().store(value, Ordering::Release);
    }

    #[inline]
    pub fn set_ordered(&self, value: i64) {
        self.set_release(value);
    }

    #[inline]
    pub fn set_opaque(&self, value: i64) {
        self.atomic().store(value, Ordering::Relaxed);
    }

    #[inline]
    pub fn set_weak(&self, value: i64) {
        self.set_opaque(value);
    }

    #[inline]
    pub fn set_plain(&self, value: i64) {
        self.atomic().store(value, Ordering::Relaxed);
    }

    #[inline]
    pub fn increment(&self) -> i64 {
        self.atomic().fetch_add(1, Ordering::SeqCst)
    }

    #[inline]
    pub fn decrement(&self) -> i64 {
        self.atomic().fetch_sub(1, Ordering::SeqCst)
    }

    #[inline]
    pub fn get_and_add(&self, increment: i64) -> i64 {
        self.atomic().fetch_add(increment, Ordering::SeqCst)
    }

    #[inline]
    pub fn add_and_get(&self, increment: i64) -> i64 {
        self.atomic()
            .fetch_add(increment, Ordering::SeqCst)
            .wrapping_add(increment)
    }

    #[inline]
    pub fn get_and_set(&self, value: i64) -> i64 {
        self.atomic().swap(value, Ordering::SeqCst)
    }

    #[inline]
    pub fn compare_and_set(&self, expected: i64, update: i64) -> bool {
        self.atomic()
            .compare_exchange(expected, update, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    #[inline]
    pub fn compare_and_exchange(&self, expected: i64, update: i64) -> i64 {
        match self
            .atomic()
            .compare_exchange(expected, update, Ordering::SeqCst, Ordering::SeqCst)
        {
            Ok(v) | Err(v) => v,
        }
    }

    /// # Single-Writer Contract
    /// Performs a non-atomic load followed by a release store; safe only with a single writer.
    #[inline]
    pub fn increment_release(&self) -> i64 {
        self.get_and_add_release(1)
    }

    /// # Single-Writer Contract
    /// Performs a non-atomic load followed by a release store; safe only with a single writer.
    #[inline]
    pub fn increment_ordered(&self) -> i64 {
        self.increment_release()
    }

    /// # Single-Writer Contract
    /// Performs a non-atomic load followed by an opaque store; safe only with a single writer.
    #[inline]
    pub fn increment_opaque(&self) -> i64 {
        self.get_and_add_opaque(1)
    }

    /// # Single-Writer Contract
    /// Performs a non-atomic load followed by a release store; safe only with a single writer.
    #[inline]
    pub fn decrement_release(&self) -> i64 {
        self.get_and_add_release(-1)
    }

    /// # Single-Writer Contract
    /// Performs a non-atomic load followed by a release store; safe only with a single writer.
    #[inline]
    pub fn decrement_ordered(&self) -> i64 {
        self.decrement_release()
    }

    /// # Single-Writer Contract
    /// Performs a non-atomic load followed by an opaque store; safe only with a single writer.
    #[inline]
    pub fn decrement_opaque(&self) -> i64 {
        self.get_and_add_opaque(-1)
    }

    /// # Single-Writer Contract
    /// Performs a non-atomic load followed by a release store; safe only with a single writer.
    #[inline]
    pub fn get_and_add_release(&self, increment: i64) -> i64 {
        let cur = self.atomic().load(Ordering::Relaxed);
        self.atomic()
            .store(cur.wrapping_add(increment), Ordering::Release);
        cur
    }

    /// # Single-Writer Contract
    /// Performs a non-atomic load followed by a release store; safe only with a single writer.
    #[inline]
    pub fn get_and_add_ordered(&self, increment: i64) -> i64 {
        self.get_and_add_release(increment)
    }

    /// # Single-Writer Contract
    /// Performs a non-atomic load followed by an opaque store; safe only with a single writer.
    #[inline]
    pub fn get_and_add_opaque(&self, increment: i64) -> i64 {
        let cur = self.atomic().load(Ordering::Relaxed);
        self.atomic()
            .store(cur.wrapping_add(increment), Ordering::Relaxed);
        cur
    }

    /// # Single-Writer Contract
    /// Performs a non-atomic check-then-set; safe only with a single writer.
    #[inline]
    pub fn propose_max(&self, proposed: i64) -> bool {
        let cur = self.atomic().load(Ordering::Relaxed);
        if cur < proposed {
            self.atomic().store(proposed, Ordering::Relaxed);
            true
        } else {
            false
        }
    }

    /// # Single-Writer Contract
    /// Performs a non-atomic check-then-set; safe only with a single writer.
    #[inline]
    pub fn propose_max_opaque(&self, proposed: i64) -> bool {
        self.propose_max(proposed)
    }

    /// # Single-Writer Contract
    /// Performs a non-atomic check-then-set; safe only with a single writer.
    #[inline]
    pub fn propose_max_release(&self, proposed: i64) -> bool {
        let cur = self.atomic().load(Ordering::Relaxed);
        if cur < proposed {
            self.atomic().store(proposed, Ordering::Release);
            true
        } else {
            false
        }
    }

    /// # Single-Writer Contract
    /// Performs a non-atomic check-then-set; safe only with a single writer.
    #[inline]
    pub fn propose_max_ordered(&self, proposed: i64) -> bool {
        self.propose_max_release(proposed)
    }

    pub fn close(&self) {
        if self
            .is_closed
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            if let Some(ref hook) = self.on_close {
                hook(self.id);
            }
        }
    }
}

impl<V: AtomicBuffer> Drop for AtomicCounter<V> {
    fn drop(&mut self) {
        self.close();
    }
}

/// Readable stream/buffer position matching `org.agrona.concurrent.status.ReadablePosition`.
///
/// Note: `get()` is plain/relaxed whereas `get_volatile()` is `SeqCst` (matching Java Agrona).
pub trait ReadablePosition: Send + Sync {
    fn id(&self) -> i32;
    fn get(&self) -> i64;
    fn get_volatile(&self) -> i64;
    fn get_acquire(&self) -> i64;
    fn get_opaque(&self) -> i64;

    #[inline]
    fn is_closed(&self) -> bool {
        false
    }

    #[inline]
    fn close(&mut self) {}
}

/// Mutable stream/buffer position matching `org.agrona.concurrent.status.Position`.
pub trait Position: ReadablePosition {
    fn set(&self, value: i64);
    fn set_release(&self, value: i64);
    fn set_ordered(&self, value: i64) {
        self.set_release(value);
    }
    fn set_volatile(&self, value: i64);
    fn set_opaque(&self, value: i64);
    fn propose_max(&self, proposed: i64) -> bool;
    fn propose_max_release(&self, proposed: i64) -> bool;
    fn propose_max_ordered(&self, proposed: i64) -> bool {
        self.propose_max_release(proposed)
    }
    fn propose_max_opaque(&self, proposed: i64) -> bool;
}

/// Off-heap position backed by an [`AtomicBuffer`] (`UnsafeBufferPosition`).
pub struct UnsafeBufferPosition<V: AtomicBuffer = UnsafeBuffer> {
    id: i32,
    offset: usize,
    buffer: V,
    is_closed: AtomicBool,
    on_close: Option<Box<dyn Fn(i32) + Send + Sync>>,
}

impl<V: AtomicBuffer> UnsafeBufferPosition<V> {
    pub fn new(buffer: V, counter_id: i32) -> Result<Self, AgronaError> {
        let offset = CountersReader::<V, V>::checked_counter_offset(counter_id)?;
        buffer.verify_alignment()?;
        if offset
            .checked_add(SIZE_OF_LONG)
            .map_or(true, |end| end > buffer.capacity())
        {
            return Err(AgronaError::OutOfBounds(format!(
                "counter_id={counter_id} offset={offset} out of bounds"
            )));
        }
        Ok(Self {
            id: counter_id,
            offset,
            buffer,
            is_closed: AtomicBool::new(false),
            on_close: None,
        })
    }

    #[inline(always)]
    fn atomic(&self) -> &AtomicI64 {
        // SAFETY: `buffer` is 8-byte aligned and `offset` is verified in `new()`.
        unsafe { &*(self.buffer.raw_ptr().add(self.offset) as *const AtomicI64) }
    }

    pub fn with_close_hook<F>(buffer: V, counter_id: i32, on_close: F) -> Result<Self, AgronaError>
    where
        F: Fn(i32) + Send + Sync + 'static,
    {
        let mut p = Self::new(buffer, counter_id)?;
        p.on_close = Some(Box::new(on_close));
        Ok(p)
    }

    #[inline]
    pub fn offset(&self) -> usize {
        self.offset
    }

    #[inline]
    pub fn buffer(&self) -> &V {
        &self.buffer
    }

    #[inline]
    pub fn is_closed(&self) -> bool {
        self.is_closed.load(Ordering::Acquire)
    }

    pub fn close(&self) {
        if self
            .is_closed
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            if let Some(ref hook) = self.on_close {
                hook(self.id);
            }
        }
    }
}

impl<V: AtomicBuffer> Drop for UnsafeBufferPosition<V> {
    fn drop(&mut self) {
        self.close();
    }
}

impl<V: AtomicBuffer> ReadablePosition for UnsafeBufferPosition<V> {
    #[inline]
    fn id(&self) -> i32 {
        self.id
    }

    #[inline]
    fn get(&self) -> i64 {
        self.atomic().load(Ordering::Relaxed)
    }

    #[inline]
    fn get_volatile(&self) -> i64 {
        self.atomic().load(Ordering::SeqCst)
    }

    #[inline]
    fn get_acquire(&self) -> i64 {
        self.atomic().load(Ordering::Acquire)
    }

    #[inline]
    fn get_opaque(&self) -> i64 {
        self.atomic().load(Ordering::Relaxed)
    }

    #[inline]
    fn is_closed(&self) -> bool {
        UnsafeBufferPosition::is_closed(self)
    }

    #[inline]
    fn close(&mut self) {
        UnsafeBufferPosition::close(self);
    }
}

impl<V: AtomicBuffer> Position for UnsafeBufferPosition<V> {
    #[inline]
    fn set(&self, value: i64) {
        self.buffer.assert_writable();
        self.atomic().store(value, Ordering::Relaxed);
    }

    #[inline]
    fn set_release(&self, value: i64) {
        self.buffer.assert_writable();
        self.atomic().store(value, Ordering::Release);
    }

    #[inline]
    fn set_volatile(&self, value: i64) {
        self.buffer.assert_writable();
        self.atomic().store(value, Ordering::SeqCst);
    }

    #[inline]
    fn set_opaque(&self, value: i64) {
        self.buffer.assert_writable();
        self.atomic().store(value, Ordering::Relaxed);
    }

    /// # Single-Writer Contract
    /// Performs a non-atomic check-then-set; safe only with a single writer.
    #[inline]
    fn propose_max(&self, proposed: i64) -> bool {
        self.buffer.assert_writable();
        let cur = self.atomic().load(Ordering::Relaxed);
        if cur < proposed {
            self.atomic().store(proposed, Ordering::Relaxed);
            true
        } else {
            false
        }
    }

    /// # Single-Writer Contract
    /// Performs a non-atomic check-then-set; safe only with a single writer.
    #[inline]
    fn propose_max_release(&self, proposed: i64) -> bool {
        self.buffer.assert_writable();
        let cur = self.atomic().load(Ordering::Relaxed);
        if cur < proposed {
            self.atomic().store(proposed, Ordering::Release);
            true
        } else {
            false
        }
    }

    /// # Single-Writer Contract
    /// Performs a non-atomic check-then-set; safe only with a single writer.
    #[inline]
    fn propose_max_opaque(&self, proposed: i64) -> bool {
        self.propose_max(proposed)
    }
}

/// In-memory `AtomicI64`-backed [`Position`] matching `org.agrona.concurrent.status.AtomicLongPosition`.
#[derive(Debug)]
pub struct AtomicLongPosition {
    id: i32,
    value: AtomicI64,
    is_closed: AtomicBool,
}

impl AtomicLongPosition {
    pub fn new(id: i32) -> Self {
        Self::with_initial(id, 0)
    }

    pub fn with_initial(id: i32, initial_value: i64) -> Self {
        Self {
            id,
            value: AtomicI64::new(initial_value),
            is_closed: AtomicBool::new(false),
        }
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

impl Default for AtomicLongPosition {
    fn default() -> Self {
        Self::new(0)
    }
}

impl ReadablePosition for AtomicLongPosition {
    #[inline]
    fn id(&self) -> i32 {
        self.id
    }

    #[inline]
    fn get(&self) -> i64 {
        self.value.load(Ordering::Relaxed)
    }

    #[inline]
    fn get_volatile(&self) -> i64 {
        self.value.load(Ordering::SeqCst)
    }

    #[inline]
    fn get_acquire(&self) -> i64 {
        self.value.load(Ordering::Acquire)
    }

    #[inline]
    fn get_opaque(&self) -> i64 {
        self.value.load(Ordering::Relaxed)
    }

    #[inline]
    fn is_closed(&self) -> bool {
        AtomicLongPosition::is_closed(self)
    }

    #[inline]
    fn close(&mut self) {
        AtomicLongPosition::close(self);
    }
}

impl Position for AtomicLongPosition {
    #[inline]
    fn set(&self, value: i64) {
        self.value.store(value, Ordering::Relaxed);
    }

    #[inline]
    fn set_release(&self, value: i64) {
        self.value.store(value, Ordering::Release);
    }

    #[inline]
    fn set_volatile(&self, value: i64) {
        self.value.store(value, Ordering::SeqCst);
    }

    #[inline]
    fn set_opaque(&self, value: i64) {
        self.value.store(value, Ordering::Relaxed);
    }

    /// # Single-Writer Contract
    /// Performs a non-atomic check-then-set; safe only with a single writer.
    #[inline]
    fn propose_max(&self, proposed: i64) -> bool {
        if self.value.load(Ordering::SeqCst) < proposed {
            self.value.store(proposed, Ordering::Relaxed);
            true
        } else {
            false
        }
    }

    /// # Single-Writer Contract
    /// Performs a non-atomic check-then-set; safe only with a single writer.
    #[inline]
    fn propose_max_release(&self, proposed: i64) -> bool {
        if self.value.load(Ordering::SeqCst) < proposed {
            self.value.store(proposed, Ordering::Release);
            true
        } else {
            false
        }
    }

    /// # Single-Writer Contract
    /// Performs a non-atomic check-then-set; safe only with a single writer.
    #[inline]
    fn propose_max_opaque(&self, proposed: i64) -> bool {
        if self.value.load(Ordering::SeqCst) < proposed {
            self.value.store(proposed, Ordering::Relaxed);
            true
        } else {
            false
        }
    }
}

/// Read-only status indicator matching `org.agrona.concurrent.status.StatusIndicatorReader`.
pub trait StatusIndicatorReader: Send + Sync {
    fn id(&self) -> i32;
    fn get_volatile(&self) -> i64;
    fn get_acquire(&self) -> i64;
    fn get_opaque(&self) -> i64;
}

impl<T: StatusIndicatorReader + ?Sized> StatusIndicatorReader for &T {
    fn id(&self) -> i32 {
        (**self).id()
    }
    fn get_volatile(&self) -> i64 {
        (**self).get_volatile()
    }
    fn get_acquire(&self) -> i64 {
        (**self).get_acquire()
    }
    fn get_opaque(&self) -> i64 {
        (**self).get_opaque()
    }
}

impl<T: StatusIndicatorReader + ?Sized> StatusIndicatorReader for Arc<T> {
    fn id(&self) -> i32 {
        (**self).id()
    }
    fn get_volatile(&self) -> i64 {
        (**self).get_volatile()
    }
    fn get_acquire(&self) -> i64 {
        (**self).get_acquire()
    }
    fn get_opaque(&self) -> i64 {
        (**self).get_opaque()
    }
}

/// Mutable status indicator matching `org.agrona.concurrent.status.StatusIndicator`.
pub trait StatusIndicator: StatusIndicatorReader {
    fn set_volatile(&self, value: i64);
    fn set_release(&self, value: i64);
    fn set_ordered(&self, value: i64) {
        self.set_release(value);
    }
    fn set_opaque(&self, value: i64);
}

/// Off-heap status indicator backed by an [`AtomicBuffer`].
pub struct UnsafeBufferStatusIndicator<V: AtomicBuffer = UnsafeBuffer> {
    id: i32,
    offset: usize,
    buffer: V,
}

impl<V: AtomicBuffer> UnsafeBufferStatusIndicator<V> {
    pub fn new(buffer: V, counter_id: i32) -> Result<Self, AgronaError> {
        let offset = CountersReader::<V, V>::checked_counter_offset(counter_id)?;
        buffer.verify_alignment()?;
        if offset
            .checked_add(SIZE_OF_LONG)
            .map_or(true, |end| end > buffer.capacity())
        {
            return Err(AgronaError::OutOfBounds(format!(
                "counter_id={counter_id} offset={offset} out of bounds"
            )));
        }
        Ok(Self {
            id: counter_id,
            offset,
            buffer,
        })
    }

    #[inline(always)]
    fn atomic(&self) -> &AtomicI64 {
        // SAFETY: `buffer` is 8-byte aligned and `offset` is verified in `new()`.
        unsafe { &*(self.buffer.raw_ptr().add(self.offset) as *const AtomicI64) }
    }

    #[inline]
    pub fn offset(&self) -> usize {
        self.offset
    }

    #[inline]
    pub fn buffer(&self) -> &V {
        &self.buffer
    }
}

impl<V: AtomicBuffer> StatusIndicatorReader for UnsafeBufferStatusIndicator<V> {
    #[inline]
    fn id(&self) -> i32 {
        self.id
    }

    #[inline]
    fn get_volatile(&self) -> i64 {
        self.atomic().load(Ordering::SeqCst)
    }

    #[inline]
    fn get_acquire(&self) -> i64 {
        self.atomic().load(Ordering::Acquire)
    }

    #[inline]
    fn get_opaque(&self) -> i64 {
        self.atomic().load(Ordering::Relaxed)
    }
}

impl<V: AtomicBuffer> StatusIndicator for UnsafeBufferStatusIndicator<V> {
    #[inline]
    fn set_volatile(&self, value: i64) {
        self.buffer.assert_writable();
        self.atomic().store(value, Ordering::SeqCst);
    }

    #[inline]
    fn set_release(&self, value: i64) {
        self.buffer.assert_writable();
        self.atomic().store(value, Ordering::Release);
    }

    #[inline]
    fn set_opaque(&self, value: i64) {
        self.buffer.assert_writable();
        self.atomic().store(value, Ordering::Relaxed);
    }
}
