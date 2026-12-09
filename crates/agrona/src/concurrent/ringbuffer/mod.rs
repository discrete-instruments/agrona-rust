use alloc::format;
use core::sync::atomic::{fence, AtomicI32, AtomicI64, Ordering};

#[inline(always)]
unsafe fn load_i32(ptr: *const u8, offset: usize, order: Ordering) -> i32 {
    (&*(ptr.add(offset) as *const AtomicI32)).load(order)
}

#[inline(always)]
unsafe fn store_i32(ptr: *mut u8, offset: usize, value: i32, order: Ordering) {
    (&*(ptr.add(offset) as *const AtomicI32)).store(value, order);
}

#[inline(always)]
unsafe fn load_i64(ptr: *const u8, offset: usize, order: Ordering) -> i64 {
    (&*(ptr.add(offset) as *const AtomicI64)).load(order)
}

#[inline(always)]
unsafe fn store_i64(ptr: *mut u8, offset: usize, value: i64, order: Ordering) {
    (&*(ptr.add(offset) as *const AtomicI64)).store(value, order);
}

#[inline(always)]
unsafe fn fetch_add_i64(ptr: *mut u8, offset: usize, delta: i64, order: Ordering) -> i64 {
    (&*(ptr.add(offset) as *const AtomicI64)).fetch_add(delta, order)
}

#[inline(always)]
unsafe fn cas_i64_acqrel(ptr: *mut u8, offset: usize, expected: i64, update: i64) -> i64 {
    match (&*(ptr.add(offset) as *const AtomicI64)).compare_exchange(
        expected,
        update,
        Ordering::AcqRel,
        Ordering::Acquire,
    ) {
        Ok(v) | Err(v) => v,
    }
}

use crate::bit_util::{BitUtil, CACHE_LINE_LENGTH, SIZE_OF_INT};
use crate::buffer::{AtomicBuffer, DirectBuffer, UnsafeBuffer};
use crate::concurrent::{Action, ControlledMessageHandler, MessageHandler};
use crate::error::AgronaError;

/// Off-heap trailer layout descriptors matching `org.agrona.concurrent.ringbuffer.RingBufferDescriptor`.
pub struct RingBufferDescriptor;

impl RingBufferDescriptor {
    pub const TAIL_POSITION_OFFSET: usize = CACHE_LINE_LENGTH * 2; // 128
    pub const HEAD_CACHE_POSITION_OFFSET: usize = Self::TAIL_POSITION_OFFSET + CACHE_LINE_LENGTH * 2; // 256
    pub const HEAD_POSITION_OFFSET: usize = Self::HEAD_CACHE_POSITION_OFFSET + CACHE_LINE_LENGTH * 2; // 384
    pub const CORRELATION_COUNTER_OFFSET: usize = Self::HEAD_POSITION_OFFSET + CACHE_LINE_LENGTH * 2; // 512
    pub const CONSUMER_HEARTBEAT_OFFSET: usize = Self::CORRELATION_COUNTER_OFFSET + CACHE_LINE_LENGTH * 2; // 640
    pub const TRAILER_LENGTH: usize = Self::CONSUMER_HEARTBEAT_OFFSET + CACHE_LINE_LENGTH * 2; // 768
    pub const MAX_CAPACITY: usize = 1 << 30;

    pub fn check_capacity(capacity: usize, min_capacity: usize) -> Result<usize, AgronaError> {
        if capacity <= Self::TRAILER_LENGTH {
            return Err(AgronaError::InvalidArgument(format!(
                "capacity={capacity} must be > TRAILER_LENGTH={}",
                Self::TRAILER_LENGTH
            )));
        }
        let data_capacity = capacity - Self::TRAILER_LENGTH;
        if !BitUtil::is_power_of_two_usize(data_capacity)
            || data_capacity < min_capacity
            || data_capacity > Self::MAX_CAPACITY
        {
            return Err(AgronaError::InvalidArgument(format!(
                "capacity must be a positive power of 2 in {}..={} + TRAILER_LENGTH({}): data_capacity={}",
                min_capacity,
                Self::MAX_CAPACITY,
                Self::TRAILER_LENGTH,
                data_capacity
            )));
        }
        Ok(data_capacity)
    }
}

/// Record header descriptor matching `org.agrona.concurrent.ringbuffer.RecordDescriptor`.
pub struct RecordDescriptor;

impl RecordDescriptor {
    pub const HEADER_LENGTH: usize = SIZE_OF_INT * 2; // 8
    pub const ALIGNMENT: usize = Self::HEADER_LENGTH; // 8

    #[inline(always)]
    pub const fn length_offset(record_offset: usize) -> usize {
        record_offset
    }

    #[inline(always)]
    pub const fn type_offset(record_offset: usize) -> usize {
        record_offset + SIZE_OF_INT
    }

    #[inline(always)]
    pub const fn encoded_msg_offset(record_offset: usize) -> usize {
        record_offset + Self::HEADER_LENGTH
    }

    #[inline]
    pub fn check_type_id(msg_type_id: i32) -> Result<(), AgronaError> {
        if msg_type_id < 1 {
            return Err(AgronaError::InvalidArgument(format!(
                "message type id must be greater than zero: msg_type_id={msg_type_id}"
            )));
        }
        Ok(())
    }

    #[inline(always)]
    pub const fn make_header(length: i32, msg_type_id: i32) -> i64 {
        ((msg_type_id as i64) << 32) | ((length as u32) as i64)
    }
}

/// Common ring-buffer contract matching `org.agrona.concurrent.ringbuffer.RingBuffer`.
pub trait RingBuffer {
    const PADDING_MSG_TYPE_ID: i32 = -1;
    const INSUFFICIENT_CAPACITY: isize = -2;

    fn capacity(&self) -> usize;
    fn max_msg_length(&self) -> usize;
    fn write(&self, msg_type_id: i32, src: &[u8]) -> Result<bool, AgronaError>;

    #[inline]
    fn write_buffer(
        &self,
        msg_type_id: i32,
        src: &dyn DirectBuffer,
        src_index: usize,
        length: usize,
    ) -> Result<bool, AgronaError> {
        src.bounds_check(src_index, length);
        self.write(msg_type_id, &src.as_slice()[src_index..src_index + length])
    }

    fn try_claim(&self, msg_type_id: i32, length: usize) -> Result<isize, AgronaError>;
    fn commit(&self, index: usize) -> Result<(), AgronaError>;
    fn abort(&self, index: usize) -> Result<(), AgronaError>;
    fn read<H: MessageHandler>(&self, handler: &mut H, message_count_limit: usize) -> usize;

    #[inline]
    fn read_all<H: MessageHandler>(&self, handler: &mut H) -> usize {
        self.read(handler, usize::MAX)
    }

    #[inline]
    fn read_fn<F>(&self, mut f: F, message_count_limit: usize) -> usize
    where
        F: FnMut(i32, &UnsafeBuffer, usize, usize),
    {
        self.read(&mut f, message_count_limit)
    }

    fn controlled_read<H: ControlledMessageHandler>(
        &self,
        handler: &mut H,
        message_count_limit: usize,
    ) -> usize;

    #[inline]
    fn controlled_read_all<H: ControlledMessageHandler>(&self, handler: &mut H) -> usize {
        self.controlled_read(handler, usize::MAX)
    }

    #[inline]
    fn controlled_read_fn<F>(&self, mut f: F, message_count_limit: usize) -> usize
    where
        F: FnMut(i32, &UnsafeBuffer, usize, usize) -> Action,
    {
        self.controlled_read(&mut f, message_count_limit)
    }
    fn unblock(&self) -> bool;
    fn next_correlation_id(&self) -> i64;
    fn set_consumer_heartbeat_time(&self, time: i64);
    fn consumer_heartbeat_time(&self) -> i64;
    fn producer_position(&self) -> i64;
    fn consumer_position(&self) -> i64;
    fn size(&self) -> usize;
}

pub const PADDING_MSG_TYPE_ID: i32 = -1;
pub const INSUFFICIENT_CAPACITY: isize = -2;

/// RAII claim guard for zero-copy writes into a [`RingBuffer`].
///
/// Consuming methods [`Self::commit`] and [`Self::abort`] finalize the claimed frame, while
/// [`Drop`] automatically aborts any uncommitted claim (on early return or panic unwind) so
/// subscribers never stall waiting for an unblocker timeout.
///
/// # Example
/// ```
/// use agrona::buffer::{AlignedBuffer, DirectBuffer};
/// use agrona::concurrent::ringbuffer::{OneToOneRingBuffer, RingBuffer, RingBufferDescriptor};
///
/// let rb = OneToOneRingBuffer::new(AlignedBuffer::new(
///     256 + RingBufferDescriptor::TRAILER_LENGTH,
/// ))
/// .unwrap();
///
/// // Auto-aborts when dropped uncommitted:
/// {
///     let claim = rb.try_claim_guard(1, 8).unwrap().unwrap();
///     claim.put_bytes(0, b"dropped!").unwrap();
/// }
/// assert_eq!(rb.read_fn(|_, _, _, _| {}, 8), 0);
///
/// // Committed claim is immediately visible:
/// let claim = rb.try_claim_guard(2, 4).unwrap().unwrap();
/// claim.put_bytes(0, b"live").unwrap();
/// claim.commit().unwrap();
/// assert_eq!(rb.read_fn(|ty, b, off, len| {
///     assert_eq!(ty, 2);
///     assert_eq!(&b.as_slice()[off..off + len], b"live");
/// }, 8), 1);
/// ```
pub struct RingBufferClaim<'a, R: RingBuffer + ?Sized> {
    ring: &'a R,
    buffer: UnsafeBuffer,
    offset: usize,
    length: usize,
    completed: bool,
}

impl<'a, R: RingBuffer + ?Sized> RingBufferClaim<'a, R> {
    #[inline]
    fn from_claim(ring: &'a R, buffer: UnsafeBuffer, offset: usize, length: usize) -> Self {
        Self {
            ring,
            buffer,
            offset,
            length,
            completed: false,
        }
    }

    #[inline]
    pub fn buffer(&self) -> &UnsafeBuffer {
        &self.buffer
    }

    #[inline]
    pub fn offset(&self) -> usize {
        self.offset
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.length
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.length == 0
    }

    /// Writes `src` into the claimed frame at relative `rel_offset` using relaxed atomic stores.
    #[inline]
    pub fn put_bytes(&self, rel_offset: usize, src: &[u8]) -> Result<(), AgronaError> {
        if rel_offset
            .checked_add(src.len())
            .map_or(true, |end| end > self.length)
        {
            return Err(AgronaError::OutOfBounds(format!(
                "RingBufferClaim::put_bytes rel_offset={rel_offset}, len={} out of bounds for claim len={}",
                src.len(),
                self.length
            )));
        }
        self.buffer.put_bytes_relaxed(self.offset + rel_offset, src);
        Ok(())
    }

    /// Fills `length` bytes starting at `rel_offset` inside the claimed frame with `value`.
    #[inline]
    pub fn set_memory(
        &self,
        rel_offset: usize,
        length: usize,
        value: u8,
    ) -> Result<(), AgronaError> {
        if rel_offset
            .checked_add(length)
            .map_or(true, |end| end > self.length)
        {
            return Err(AgronaError::OutOfBounds(format!(
                "RingBufferClaim::set_memory rel_offset={rel_offset}, len={length} out of bounds for claim len={}",
                self.length
            )));
        }
        self.buffer
            .set_memory_relaxed(self.offset + rel_offset, length, value);
        Ok(())
    }

    /// Commits the claimed frame, making it visible to readers.
    #[inline]
    pub fn commit(mut self) -> Result<(), AgronaError> {
        self.completed = true;
        self.ring.commit(self.offset)
    }

    /// Aborts the claimed frame, converting it into a padding record.
    #[inline]
    pub fn abort(mut self) -> Result<(), AgronaError> {
        self.completed = true;
        self.ring.abort(self.offset)
    }
}

impl<R: RingBuffer + ?Sized> Drop for RingBufferClaim<'_, R> {
    fn drop(&mut self) {
        if !self.completed {
            let _ = self.ring.abort(self.offset);
        }
    }
}

/// Single-producer single-consumer off-heap ring buffer, byte-for-byte wire-compatible with
/// `org.agrona.concurrent.ringbuffer.OneToOneRingBuffer`.
///
/// # Example
/// ```
/// use agrona::buffer::{AlignedBuffer, DirectBuffer};
/// use agrona::concurrent::ringbuffer::{OneToOneRingBuffer, RingBuffer, RingBufferDescriptor};
///
/// let rb = OneToOneRingBuffer::new(AlignedBuffer::new(
///     256 + RingBufferDescriptor::TRAILER_LENGTH,
/// ))
/// .unwrap();
/// assert!(rb.write(7, b"ping").unwrap());
/// let read = rb.read_fn(|ty, buf, off, len| {
///     assert_eq!(ty, 7);
///     assert_eq!(&buf.as_slice()[off..off + len], b"ping");
/// }, 1);
/// assert_eq!(read, 1);
/// ```
pub struct OneToOneRingBuffer<B: AtomicBuffer = UnsafeBuffer> {
    capacity: usize,
    max_msg_length: usize,
    tail_position_index: usize,
    head_cache_position_index: usize,
    head_position_index: usize,
    correlation_id_counter_index: usize,
    consumer_heartbeat_index: usize,
    buffer: B,
}

impl<B: AtomicBuffer> OneToOneRingBuffer<B> {
    pub const MIN_CAPACITY: usize = RecordDescriptor::HEADER_LENGTH * 2; // 16

    pub fn new(buffer: B) -> Result<Self, AgronaError> {
        buffer.verify_alignment()?;
        buffer.assert_writable();
        let capacity = RingBufferDescriptor::check_capacity(buffer.capacity(), Self::MIN_CAPACITY)?;
        let max_msg_length = if capacity == Self::MIN_CAPACITY {
            0
        } else {
            (capacity >> 3).max(RecordDescriptor::HEADER_LENGTH)
        };

        Ok(Self {
            capacity,
            max_msg_length,
            tail_position_index: capacity + RingBufferDescriptor::TAIL_POSITION_OFFSET,
            head_cache_position_index: capacity + RingBufferDescriptor::HEAD_CACHE_POSITION_OFFSET,
            head_position_index: capacity + RingBufferDescriptor::HEAD_POSITION_OFFSET,
            correlation_id_counter_index: capacity
                + RingBufferDescriptor::CORRELATION_COUNTER_OFFSET,
            consumer_heartbeat_index: capacity + RingBufferDescriptor::CONSUMER_HEARTBEAT_OFFSET,
            buffer,
        })
    }

    #[inline]
    pub fn buffer(&self) -> &B {
        &self.buffer
    }

    #[inline]
    pub fn raw_buffer(&self) -> UnsafeBuffer {
        self.view()
    }

    /// Claims space for a zero-copy message and wraps it in an RAII [`RingBufferClaim`] that
    /// auto-aborts on [`Drop`] if not explicitly committed or aborted.
    #[inline]
    pub fn try_claim_guard(
        &self,
        msg_type_id: i32,
        length: usize,
    ) -> Result<Option<RingBufferClaim<'_, Self>>, AgronaError> {
        let idx = self.try_claim(msg_type_id, length)?;
        if idx < 0 {
            Ok(None)
        } else {
            Ok(Some(RingBufferClaim::from_claim(
                self,
                self.view(),
                idx as usize,
                length,
            )))
        }
    }

    #[inline]
    fn check_msg_length(&self, length: usize) -> Result<(), AgronaError> {
        if length > self.max_msg_length {
            return Err(AgronaError::InvalidArgument(format!(
                "encoded message exceeds maxMsgLength={}: length={length}",
                self.max_msg_length
            )));
        }
        Ok(())
    }

    #[inline]
    fn claim_capacity(&self, record_length: usize) -> isize {
        let mask = self.capacity - 1;
        let aligned_record_length = BitUtil::align_usize(record_length, RecordDescriptor::ALIGNMENT);
        let required_capacity = aligned_record_length + RecordDescriptor::HEADER_LENGTH;
        // SAFETY: `OneToOneRingBuffer::new` verified 8-byte alignment and capacity >= MIN_CAPACITY + TRAILER_LENGTH.
        let ptr = self.buffer.raw_ptr();

        let mut head = unsafe { load_i64(ptr, self.head_cache_position_index, Ordering::Relaxed) };
        let tail = unsafe { load_i64(ptr, self.tail_position_index, Ordering::Relaxed) };
        let available_capacity = self.capacity as i64 - (tail - head);

        if (required_capacity as i64) > available_capacity {
            head = unsafe { load_i64(ptr, self.head_position_index, Ordering::Acquire) };
            if (required_capacity as i64) > (self.capacity as i64 - (tail - head)) {
                return INSUFFICIENT_CAPACITY;
            }
            unsafe { store_i64(ptr, self.head_cache_position_index, head, Ordering::Relaxed) };
        }

        let record_index = (tail as usize) & mask;
        let to_buffer_end_length = self.capacity - record_index;
        let mut write_index = record_index as isize;
        let mut next_tail = tail + aligned_record_length as i64;
        let mut padding = 0usize;

        if aligned_record_length == to_buffer_end_length {
            unsafe {
                store_i64(ptr, self.tail_position_index, next_tail, Ordering::Release);
                // Pre-zero offset 0 so wrapped consumer sees 0 before any next claim.
                store_i64(ptr, 0, 0, Ordering::Relaxed);
            }
            return record_index as isize;
        } else if required_capacity > to_buffer_end_length {
            write_index = 0;
            let mut head_index = (head as usize) & mask;
            if required_capacity > head_index {
                head = unsafe { load_i64(ptr, self.head_position_index, Ordering::Acquire) };
                head_index = (head as usize) & mask;
                if required_capacity > head_index {
                    write_index = INSUFFICIENT_CAPACITY;
                    next_tail = tail;
                }
                unsafe { store_i64(ptr, self.head_cache_position_index, head, Ordering::Relaxed) };
            }
            padding = to_buffer_end_length;
            next_tail += padding as i64;
        }

        unsafe { store_i64(ptr, self.tail_position_index, next_tail, Ordering::Release) };

        if padding != 0 {
            // Pre-zero offset 0 before publishing padding record so consumer does not read stale
            // data at offset 0 even when write_index == INSUFFICIENT_CAPACITY.
            unsafe {
                store_i64(ptr, 0, 0, Ordering::Relaxed);
                store_i32(
                    ptr,
                    RecordDescriptor::length_offset(record_index),
                    -(padding as i32),
                    Ordering::Release,
                );
                fence(Ordering::Release);
                store_i32(
                    ptr,
                    RecordDescriptor::type_offset(record_index),
                    PADDING_MSG_TYPE_ID,
                    Ordering::Relaxed,
                );
                store_i32(
                    ptr,
                    RecordDescriptor::length_offset(record_index),
                    padding as i32,
                    Ordering::Release,
                );
            }
        }

        if write_index != INSUFFICIENT_CAPACITY {
            unsafe {
                store_i64(
                    ptr,
                    (write_index as usize) + aligned_record_length,
                    0,
                    Ordering::Relaxed,
                );
            }
        }

        write_index
    }

    fn compute_record_index(&self, index: usize) -> Result<usize, AgronaError> {
        let record_index = index.wrapping_sub(RecordDescriptor::HEADER_LENGTH);
        if index < RecordDescriptor::HEADER_LENGTH
            || record_index > self.capacity - RecordDescriptor::HEADER_LENGTH
            || (record_index & (RecordDescriptor::ALIGNMENT - 1)) != 0
        {
            return Err(AgronaError::InvalidArgument(format!(
                "invalid message index {index}: capacity={}",
                self.capacity
            )));
        }
        Ok(record_index)
    }

    #[inline]
    fn view(&self) -> UnsafeBuffer {
        unsafe { UnsafeBuffer::from_raw_parts(self.buffer.raw_ptr(), self.capacity) }
    }
}

impl<B: AtomicBuffer> RingBuffer for OneToOneRingBuffer<B> {
    #[inline]
    fn capacity(&self) -> usize {
        self.capacity
    }

    #[inline]
    fn max_msg_length(&self) -> usize {
        self.max_msg_length
    }

    fn write(&self, msg_type_id: i32, src: &[u8]) -> Result<bool, AgronaError> {
        RecordDescriptor::check_type_id(msg_type_id)?;
        let length = src.len();
        self.check_msg_length(length)?;

        let record_length = RecordDescriptor::HEADER_LENGTH + length;
        let record_index = self.claim_capacity(record_length);
        if record_index == INSUFFICIENT_CAPACITY {
            return Ok(false);
        }
        let rec_idx = record_index as usize;
        let ptr = self.buffer.raw_ptr();
        unsafe {
            store_i32(
                ptr,
                RecordDescriptor::length_offset(rec_idx),
                -(record_length as i32),
                Ordering::Release,
            );
            fence(Ordering::Release);
            if length > 0 {
                core::ptr::copy_nonoverlapping(
                    src.as_ptr(),
                    ptr.add(RecordDescriptor::encoded_msg_offset(rec_idx)),
                    length,
                );
            }
            store_i32(
                ptr,
                RecordDescriptor::type_offset(rec_idx),
                msg_type_id,
                Ordering::Relaxed,
            );
            store_i32(
                ptr,
                RecordDescriptor::length_offset(rec_idx),
                record_length as i32,
                Ordering::Release,
            );
        }
        Ok(true)
    }

    fn try_claim(&self, msg_type_id: i32, length: usize) -> Result<isize, AgronaError> {
        RecordDescriptor::check_type_id(msg_type_id)?;
        self.check_msg_length(length)?;

        let record_length = RecordDescriptor::HEADER_LENGTH + length;
        let record_index = self.claim_capacity(record_length);
        if record_index == INSUFFICIENT_CAPACITY {
            return Ok(INSUFFICIENT_CAPACITY);
        }
        let rec_idx = record_index as usize;
        let ptr = self.buffer.raw_ptr();
        unsafe {
            store_i32(
                ptr,
                RecordDescriptor::length_offset(rec_idx),
                -(record_length as i32),
                Ordering::Release,
            );
            fence(Ordering::Release);
            store_i32(
                ptr,
                RecordDescriptor::type_offset(rec_idx),
                msg_type_id,
                Ordering::Relaxed,
            );
        }
        Ok(RecordDescriptor::encoded_msg_offset(rec_idx) as isize)
    }

    fn commit(&self, index: usize) -> Result<(), AgronaError> {
        let record_index = self.compute_record_index(index)?;
        let ptr = self.buffer.raw_ptr();
        let record_length =
            unsafe { load_i32(ptr, RecordDescriptor::length_offset(record_index), Ordering::Relaxed) };
        if record_length >= 0 {
            let msg_type_id =
                unsafe { load_i32(ptr, RecordDescriptor::type_offset(record_index), Ordering::Relaxed) };
            return Err(AgronaError::InvalidState(format!(
                "cannot commit already {} message at index {index}",
                if msg_type_id == PADDING_MSG_TYPE_ID {
                    "aborted"
                } else {
                    "committed"
                }
            )));
        }
        unsafe {
            store_i32(
                ptr,
                RecordDescriptor::length_offset(record_index),
                -record_length,
                Ordering::Release,
            );
        }
        Ok(())
    }

    fn abort(&self, index: usize) -> Result<(), AgronaError> {
        let record_index = self.compute_record_index(index)?;
        let ptr = self.buffer.raw_ptr();
        let record_length =
            unsafe { load_i32(ptr, RecordDescriptor::length_offset(record_index), Ordering::Relaxed) };
        if record_length >= 0 {
            let msg_type_id =
                unsafe { load_i32(ptr, RecordDescriptor::type_offset(record_index), Ordering::Relaxed) };
            return Err(AgronaError::InvalidState(format!(
                "cannot abort already {} message at index {index}",
                if msg_type_id == PADDING_MSG_TYPE_ID {
                    "aborted"
                } else {
                    "committed"
                }
            )));
        }
        unsafe {
            store_i32(
                ptr,
                RecordDescriptor::type_offset(record_index),
                PADDING_MSG_TYPE_ID,
                Ordering::Relaxed,
            );
            store_i32(
                ptr,
                RecordDescriptor::length_offset(record_index),
                -record_length,
                Ordering::Release,
            );
        }
        Ok(())
    }

    fn read<H: MessageHandler>(&self, handler: &mut H, message_count_limit: usize) -> usize {
        struct ReadGuard {
            ptr: *mut u8,
            head_pos_idx: usize,
            head: i64,
            bytes_read: usize,
        }
        impl Drop for ReadGuard {
            fn drop(&mut self) {
                if self.bytes_read > 0 {
                    unsafe {
                        store_i64(
                            self.ptr,
                            self.head_pos_idx,
                            self.head + self.bytes_read as i64,
                            Ordering::Release,
                        );
                    }
                }
            }
        }

        let ptr = self.buffer.raw_ptr();
        let head = unsafe { load_i64(ptr, self.head_position_index, Ordering::Relaxed) };
        let head_index = (head as usize) & (self.capacity - 1);
        let max_block_length = self.capacity - head_index;
        let view = self.view();

        let mut guard = ReadGuard {
            ptr,
            head_pos_idx: self.head_position_index,
            head,
            bytes_read: 0,
        };
        let mut messages_read = 0usize;

        while guard.bytes_read < max_block_length && messages_read < message_count_limit {
            let record_index = head_index + guard.bytes_read;
            let record_length =
                unsafe { load_i32(ptr, RecordDescriptor::length_offset(record_index), Ordering::Acquire) };
            if record_length <= 0 {
                break;
            }
            let rec_len = record_length as usize;
            guard.bytes_read += BitUtil::align_usize(rec_len, RecordDescriptor::ALIGNMENT);

            let message_type_id =
                unsafe { load_i32(ptr, RecordDescriptor::type_offset(record_index), Ordering::Relaxed) };
            if message_type_id == PADDING_MSG_TYPE_ID {
                continue;
            }

            handler.on_message(
                message_type_id,
                &view,
                RecordDescriptor::encoded_msg_offset(record_index),
                rec_len - RecordDescriptor::HEADER_LENGTH,
            );
            messages_read += 1;
        }

        messages_read
    }

    fn controlled_read<H: ControlledMessageHandler>(
        &self,
        handler: &mut H,
        message_count_limit: usize,
    ) -> usize {
        struct ControlledGuard {
            ptr: *mut u8,
            head_pos_idx: usize,
            head: i64,
            bytes_read: usize,
        }
        impl Drop for ControlledGuard {
            fn drop(&mut self) {
                if self.bytes_read > 0 {
                    unsafe {
                        store_i64(
                            self.ptr,
                            self.head_pos_idx,
                            self.head + self.bytes_read as i64,
                            Ordering::Release,
                        );
                    }
                }
            }
        }

        let ptr = self.buffer.raw_ptr();
        let head = unsafe { load_i64(ptr, self.head_position_index, Ordering::Relaxed) };
        let mut head_index = (head as usize) & (self.capacity - 1);
        let mut max_block_length = self.capacity - head_index;
        let view = self.view();

        let mut guard = ControlledGuard {
            ptr,
            head_pos_idx: self.head_position_index,
            head,
            bytes_read: 0,
        };
        let mut messages_read = 0usize;

        while guard.bytes_read < max_block_length && messages_read < message_count_limit {
            let record_index = head_index + guard.bytes_read;
            let record_length =
                unsafe { load_i32(ptr, RecordDescriptor::length_offset(record_index), Ordering::Acquire) };
            if record_length <= 0 {
                break;
            }
            let rec_len = record_length as usize;
            let aligned_length = BitUtil::align_usize(rec_len, RecordDescriptor::ALIGNMENT);
            guard.bytes_read += aligned_length;

            let message_type_id =
                unsafe { load_i32(ptr, RecordDescriptor::type_offset(record_index), Ordering::Relaxed) };
            if message_type_id == PADDING_MSG_TYPE_ID {
                continue;
            }

            let action = handler.on_message(
                message_type_id,
                &view,
                RecordDescriptor::encoded_msg_offset(record_index),
                rec_len - RecordDescriptor::HEADER_LENGTH,
            );

            match action {
                Action::Abort => {
                    guard.bytes_read -= aligned_length;
                    return messages_read;
                }
                Action::Break => {
                    messages_read += 1;
                    return messages_read;
                }
                Action::Commit => {
                    messages_read += 1;
                    let committed = guard.bytes_read;
                    let next_head = guard.head + committed as i64;
                    unsafe { store_i64(ptr, self.head_position_index, next_head, Ordering::Release) };
                    head_index += committed;
                    max_block_length -= committed;
                    guard.head = next_head;
                    guard.bytes_read = 0;
                }
                Action::Continue => {
                    messages_read += 1;
                }
            }
        }

        messages_read
    }

    #[inline]
    fn unblock(&self) -> bool {
        false
    }

    #[inline]
    fn next_correlation_id(&self) -> i64 {
        unsafe { fetch_add_i64(self.buffer.raw_ptr(), self.correlation_id_counter_index, 1, Ordering::AcqRel) }
    }

    #[inline]
    fn set_consumer_heartbeat_time(&self, time: i64) {
        unsafe { store_i64(self.buffer.raw_ptr(), self.consumer_heartbeat_index, time, Ordering::Release) };
    }

    #[inline]
    fn consumer_heartbeat_time(&self) -> i64 {
        unsafe { load_i64(self.buffer.raw_ptr(), self.consumer_heartbeat_index, Ordering::Acquire) }
    }

    #[inline]
    fn producer_position(&self) -> i64 {
        unsafe { load_i64(self.buffer.raw_ptr(), self.tail_position_index, Ordering::Acquire) }
    }

    #[inline]
    fn consumer_position(&self) -> i64 {
        unsafe { load_i64(self.buffer.raw_ptr(), self.head_position_index, Ordering::Acquire) }
    }

    #[inline]
    fn size(&self) -> usize {
        let ptr = self.buffer.raw_ptr();
        let mut head_before = unsafe { load_i64(ptr, self.head_position_index, Ordering::Acquire) };
        loop {
            let tail = unsafe { load_i64(ptr, self.tail_position_index, Ordering::Acquire) };
            let head_after = unsafe { load_i64(ptr, self.head_position_index, Ordering::Acquire) };
            if head_before == head_after {
                return ((tail - head_after).max(0) as usize).min(self.capacity);
            }
            head_before = head_after;
        }
    }
}

/// Multi-producer single-consumer off-heap ring buffer, byte-for-byte wire-compatible with
/// `org.agrona.concurrent.ringbuffer.ManyToOneRingBuffer`.
pub struct ManyToOneRingBuffer<B: AtomicBuffer = UnsafeBuffer> {
    capacity: usize,
    max_msg_length: usize,
    tail_position_index: usize,
    head_cache_position_index: usize,
    head_position_index: usize,
    correlation_id_counter_index: usize,
    consumer_heartbeat_index: usize,
    buffer: B,
}

impl<B: AtomicBuffer> ManyToOneRingBuffer<B> {
    pub const MIN_CAPACITY: usize = RecordDescriptor::HEADER_LENGTH; // 8

    pub fn new(buffer: B) -> Result<Self, AgronaError> {
        buffer.verify_alignment()?;
        buffer.assert_writable();
        let capacity = RingBufferDescriptor::check_capacity(buffer.capacity(), Self::MIN_CAPACITY)?;
        let max_msg_length = if capacity == Self::MIN_CAPACITY {
            0
        } else {
            (capacity >> 3).max(RecordDescriptor::HEADER_LENGTH)
        };

        Ok(Self {
            capacity,
            max_msg_length,
            tail_position_index: capacity + RingBufferDescriptor::TAIL_POSITION_OFFSET,
            head_cache_position_index: capacity + RingBufferDescriptor::HEAD_CACHE_POSITION_OFFSET,
            head_position_index: capacity + RingBufferDescriptor::HEAD_POSITION_OFFSET,
            correlation_id_counter_index: capacity
                + RingBufferDescriptor::CORRELATION_COUNTER_OFFSET,
            consumer_heartbeat_index: capacity + RingBufferDescriptor::CONSUMER_HEARTBEAT_OFFSET,
            buffer,
        })
    }

    #[inline]
    pub fn buffer(&self) -> &B {
        &self.buffer
    }

    #[inline]
    pub fn raw_buffer(&self) -> UnsafeBuffer {
        self.view()
    }

    /// Claims space for a zero-copy message and wraps it in an RAII [`RingBufferClaim`] that
    /// auto-aborts on [`Drop`] if not explicitly committed or aborted.
    #[inline]
    pub fn try_claim_guard(
        &self,
        msg_type_id: i32,
        length: usize,
    ) -> Result<Option<RingBufferClaim<'_, Self>>, AgronaError> {
        let idx = self.try_claim(msg_type_id, length)?;
        if idx < 0 {
            Ok(None)
        } else {
            Ok(Some(RingBufferClaim::from_claim(
                self,
                self.view(),
                idx as usize,
                length,
            )))
        }
    }

    #[inline]
    fn check_msg_length(&self, length: usize) -> Result<(), AgronaError> {
        if length > self.max_msg_length {
            return Err(AgronaError::InvalidArgument(format!(
                "encoded message exceeds maxMsgLength={}: length={length}",
                self.max_msg_length
            )));
        }
        Ok(())
    }

    #[inline]
    fn claim_capacity(&self, record_length: usize) -> isize {
        let mask = self.capacity - 1;
        let required_capacity = BitUtil::align_usize(record_length, RecordDescriptor::ALIGNMENT);
        let ptr = self.buffer.raw_ptr();

        let mut head = unsafe { load_i64(ptr, self.head_cache_position_index, Ordering::Acquire) };
        let mut tail = unsafe { load_i64(ptr, self.tail_position_index, Ordering::Acquire) };

        let write_index;
        let mut padding;
        let mut tail_index;

        loop {
            let available_capacity = self.capacity as i64 - (tail - head);
            if (required_capacity as i64) > available_capacity {
                head = unsafe { load_i64(ptr, self.head_position_index, Ordering::Acquire) };
                if (required_capacity as i64) > (self.capacity as i64 - (tail - head)) {
                    return INSUFFICIENT_CAPACITY;
                }
                unsafe { store_i64(ptr, self.head_cache_position_index, head, Ordering::Release) };
            }

            let mut candidate_write_index = (tail as usize) & mask;
            tail_index = candidate_write_index;
            let to_buffer_end_length = self.capacity - tail_index;
            let mut new_tail = tail + required_capacity as i64;
            padding = 0;

            if required_capacity > to_buffer_end_length {
                candidate_write_index = 0;
                let mut head_index = (head as usize) & mask;
                let mut failed = false;
                if required_capacity > head_index {
                    head = unsafe { load_i64(ptr, self.head_position_index, Ordering::Acquire) };
                    head_index = (head as usize) & mask;
                    if required_capacity > head_index {
                        failed = true;
                        new_tail = tail;
                    }
                    unsafe {
                        store_i64(ptr, self.head_cache_position_index, head, Ordering::Release);
                    }
                }
                padding = to_buffer_end_length;
                new_tail += padding as i64;
                let witness =
                    unsafe { cas_i64_acqrel(ptr, self.tail_position_index, tail, new_tail) };
                if witness == tail {
                    write_index = if failed {
                        INSUFFICIENT_CAPACITY
                    } else {
                        candidate_write_index as isize
                    };
                    break;
                }
                tail = witness;
                continue;
            }

            let witness = unsafe { cas_i64_acqrel(ptr, self.tail_position_index, tail, new_tail) };
            if witness == tail {
                write_index = candidate_write_index as isize;
                break;
            }
            tail = witness;
        }

        if padding != 0 {
            unsafe {
                store_i32(
                    ptr,
                    RecordDescriptor::length_offset(tail_index),
                    -(padding as i32),
                    Ordering::Release,
                );
                fence(Ordering::Release);
                store_i32(
                    ptr,
                    RecordDescriptor::type_offset(tail_index),
                    PADDING_MSG_TYPE_ID,
                    Ordering::Relaxed,
                );
                store_i32(
                    ptr,
                    RecordDescriptor::length_offset(tail_index),
                    padding as i32,
                    Ordering::Release,
                );
            }
        }

        write_index
    }

    fn compute_record_index(&self, index: usize) -> Result<usize, AgronaError> {
        let record_index = index.wrapping_sub(RecordDescriptor::HEADER_LENGTH);
        if index < RecordDescriptor::HEADER_LENGTH
            || record_index > self.capacity - RecordDescriptor::HEADER_LENGTH
            || (record_index & (RecordDescriptor::ALIGNMENT - 1)) != 0
        {
            return Err(AgronaError::InvalidArgument(format!(
                "invalid message index {index}: capacity={}",
                self.capacity
            )));
        }
        Ok(record_index)
    }

    #[inline]
    fn view(&self) -> UnsafeBuffer {
        unsafe { UnsafeBuffer::from_raw_parts(self.buffer.raw_ptr(), self.capacity) }
    }

    fn scan_back_to_confirm_still_zeroed(&self, from_index: usize, limit_index: usize) -> bool {
        let ptr = self.buffer.raw_ptr();
        let mut i = from_index;
        loop {
            i -= RecordDescriptor::ALIGNMENT;
            if unsafe { load_i32(ptr, RecordDescriptor::length_offset(i), Ordering::Acquire) } != 0 {
                return false;
            }
            if i <= limit_index {
                break;
            }
        }
        true
    }
}

impl<B: AtomicBuffer> RingBuffer for ManyToOneRingBuffer<B> {
    #[inline]
    fn capacity(&self) -> usize {
        self.capacity
    }

    #[inline]
    fn max_msg_length(&self) -> usize {
        self.max_msg_length
    }

    fn write(&self, msg_type_id: i32, src: &[u8]) -> Result<bool, AgronaError> {
        RecordDescriptor::check_type_id(msg_type_id)?;
        let length = src.len();
        self.check_msg_length(length)?;

        let record_length = RecordDescriptor::HEADER_LENGTH + length;
        let record_index = self.claim_capacity(record_length);
        if record_index == INSUFFICIENT_CAPACITY {
            return Ok(false);
        }
        let rec_idx = record_index as usize;
        let ptr = self.buffer.raw_ptr();
        unsafe {
            store_i32(
                ptr,
                RecordDescriptor::length_offset(rec_idx),
                -(record_length as i32),
                Ordering::Release,
            );
            fence(Ordering::Release);
            if length > 0 {
                core::ptr::copy_nonoverlapping(
                    src.as_ptr(),
                    ptr.add(RecordDescriptor::encoded_msg_offset(rec_idx)),
                    length,
                );
            }
            store_i32(
                ptr,
                RecordDescriptor::type_offset(rec_idx),
                msg_type_id,
                Ordering::Relaxed,
            );
            store_i32(
                ptr,
                RecordDescriptor::length_offset(rec_idx),
                record_length as i32,
                Ordering::Release,
            );
        }
        Ok(true)
    }

    fn try_claim(&self, msg_type_id: i32, length: usize) -> Result<isize, AgronaError> {
        RecordDescriptor::check_type_id(msg_type_id)?;
        self.check_msg_length(length)?;

        let record_length = RecordDescriptor::HEADER_LENGTH + length;
        let record_index = self.claim_capacity(record_length);
        if record_index == INSUFFICIENT_CAPACITY {
            return Ok(INSUFFICIENT_CAPACITY);
        }
        let rec_idx = record_index as usize;
        let ptr = self.buffer.raw_ptr();
        unsafe {
            store_i32(
                ptr,
                RecordDescriptor::length_offset(rec_idx),
                -(record_length as i32),
                Ordering::Release,
            );
            fence(Ordering::Release);
            store_i32(
                ptr,
                RecordDescriptor::type_offset(rec_idx),
                msg_type_id,
                Ordering::Relaxed,
            );
        }
        Ok(RecordDescriptor::encoded_msg_offset(rec_idx) as isize)
    }

    fn commit(&self, index: usize) -> Result<(), AgronaError> {
        let record_index = self.compute_record_index(index)?;
        let ptr = self.buffer.raw_ptr();
        let record_length =
            unsafe { load_i32(ptr, RecordDescriptor::length_offset(record_index), Ordering::Relaxed) };
        if record_length >= 0 {
            let msg_type_id =
                unsafe { load_i32(ptr, RecordDescriptor::type_offset(record_index), Ordering::Relaxed) };
            return Err(AgronaError::InvalidState(format!(
                "cannot commit already {} message at index {index}",
                if msg_type_id == PADDING_MSG_TYPE_ID {
                    "aborted"
                } else {
                    "committed"
                }
            )));
        }
        unsafe {
            store_i32(
                ptr,
                RecordDescriptor::length_offset(record_index),
                -record_length,
                Ordering::Release,
            );
        }
        Ok(())
    }

    fn abort(&self, index: usize) -> Result<(), AgronaError> {
        let record_index = self.compute_record_index(index)?;
        let ptr = self.buffer.raw_ptr();
        let record_length =
            unsafe { load_i32(ptr, RecordDescriptor::length_offset(record_index), Ordering::Relaxed) };
        if record_length >= 0 {
            let msg_type_id =
                unsafe { load_i32(ptr, RecordDescriptor::type_offset(record_index), Ordering::Relaxed) };
            return Err(AgronaError::InvalidState(format!(
                "cannot abort already {} message at index {index}",
                if msg_type_id == PADDING_MSG_TYPE_ID {
                    "aborted"
                } else {
                    "committed"
                }
            )));
        }
        unsafe {
            store_i32(
                ptr,
                RecordDescriptor::type_offset(record_index),
                PADDING_MSG_TYPE_ID,
                Ordering::Relaxed,
            );
            store_i32(
                ptr,
                RecordDescriptor::length_offset(record_index),
                -record_length,
                Ordering::Release,
            );
        }
        Ok(())
    }

    fn read<H: MessageHandler>(&self, handler: &mut H, message_count_limit: usize) -> usize {
        struct ReadGuard {
            ptr: *mut u8,
            head_pos_idx: usize,
            head: i64,
            head_index: usize,
            bytes_read: usize,
        }
        impl Drop for ReadGuard {
            fn drop(&mut self) {
                if self.bytes_read > 0 {
                    // ManyToOneRingBuffer MUST zero consumed region before advancing head.
                    unsafe {
                        core::ptr::write_bytes(self.ptr.add(self.head_index), 0, self.bytes_read);
                        store_i64(
                            self.ptr,
                            self.head_pos_idx,
                            self.head + self.bytes_read as i64,
                            Ordering::Release,
                        );
                    }
                }
            }
        }

        let ptr = self.buffer.raw_ptr();
        let head = unsafe { load_i64(ptr, self.head_position_index, Ordering::Relaxed) };
        let head_index = (head as usize) & (self.capacity - 1);
        let max_block_length = self.capacity - head_index;
        let view = self.view();

        let mut guard = ReadGuard {
            ptr,
            head_pos_idx: self.head_position_index,
            head,
            head_index,
            bytes_read: 0,
        };
        let mut messages_read = 0usize;

        while guard.bytes_read < max_block_length && messages_read < message_count_limit {
            let record_index = head_index + guard.bytes_read;
            let record_length =
                unsafe { load_i32(ptr, RecordDescriptor::length_offset(record_index), Ordering::Acquire) };
            if record_length <= 0 {
                break;
            }
            let rec_len = record_length as usize;
            guard.bytes_read += BitUtil::align_usize(rec_len, RecordDescriptor::ALIGNMENT);

            let message_type_id =
                unsafe { load_i32(ptr, RecordDescriptor::type_offset(record_index), Ordering::Relaxed) };
            if message_type_id == PADDING_MSG_TYPE_ID {
                continue;
            }

            handler.on_message(
                message_type_id,
                &view,
                RecordDescriptor::encoded_msg_offset(record_index),
                rec_len - RecordDescriptor::HEADER_LENGTH,
            );
            messages_read += 1;
        }

        messages_read
    }

    fn controlled_read<H: ControlledMessageHandler>(
        &self,
        handler: &mut H,
        message_count_limit: usize,
    ) -> usize {
        struct ControlledGuard {
            ptr: *mut u8,
            head_pos_idx: usize,
            head: i64,
            head_index: usize,
            bytes_read: usize,
        }
        impl Drop for ControlledGuard {
            fn drop(&mut self) {
                if self.bytes_read > 0 {
                    unsafe {
                        core::ptr::write_bytes(self.ptr.add(self.head_index), 0, self.bytes_read);
                        store_i64(
                            self.ptr,
                            self.head_pos_idx,
                            self.head + self.bytes_read as i64,
                            Ordering::Release,
                        );
                    }
                }
            }
        }

        let ptr = self.buffer.raw_ptr();
        let head = unsafe { load_i64(ptr, self.head_position_index, Ordering::Relaxed) };
        let head_index = (head as usize) & (self.capacity - 1);
        let mut max_block_length = self.capacity - head_index;
        let view = self.view();

        let mut guard = ControlledGuard {
            ptr,
            head_pos_idx: self.head_position_index,
            head,
            head_index,
            bytes_read: 0,
        };
        let mut messages_read = 0usize;

        while guard.bytes_read < max_block_length && messages_read < message_count_limit {
            let record_index = guard.head_index + guard.bytes_read;
            let record_length =
                unsafe { load_i32(ptr, RecordDescriptor::length_offset(record_index), Ordering::Acquire) };
            if record_length <= 0 {
                break;
            }
            let rec_len = record_length as usize;
            let aligned_length = BitUtil::align_usize(rec_len, RecordDescriptor::ALIGNMENT);
            guard.bytes_read += aligned_length;

            let message_type_id =
                unsafe { load_i32(ptr, RecordDescriptor::type_offset(record_index), Ordering::Relaxed) };
            if message_type_id == PADDING_MSG_TYPE_ID {
                continue;
            }

            let action = handler.on_message(
                message_type_id,
                &view,
                RecordDescriptor::encoded_msg_offset(record_index),
                rec_len - RecordDescriptor::HEADER_LENGTH,
            );

            match action {
                Action::Abort => {
                    guard.bytes_read -= aligned_length;
                    return messages_read;
                }
                Action::Break => {
                    messages_read += 1;
                    return messages_read;
                }
                Action::Commit => {
                    messages_read += 1;
                    let committed = guard.bytes_read;
                    let next_head = guard.head + committed as i64;
                    unsafe {
                        core::ptr::write_bytes(ptr.add(guard.head_index), 0, committed);
                        store_i64(ptr, self.head_position_index, next_head, Ordering::Release);
                    }
                    guard.head_index += committed;
                    max_block_length -= committed;
                    guard.head = next_head;
                    guard.bytes_read = 0;
                }
                Action::Continue => {
                    messages_read += 1;
                }
            }
        }

        messages_read
    }

    fn unblock(&self) -> bool {
        let ptr = self.buffer.raw_ptr();
        let head = unsafe { load_i64(ptr, self.head_position_index, Ordering::Acquire) };
        let tail = unsafe { load_i64(ptr, self.tail_position_index, Ordering::Acquire) };
        if head == tail {
            return false;
        }

        let mask = self.capacity - 1;
        let consumer_index = (head as usize) & mask;
        let producer_index = (tail as usize) & mask;

        let length =
            unsafe { load_i32(ptr, RecordDescriptor::length_offset(consumer_index), Ordering::Acquire) };
        if length < 0 {
            unsafe {
                store_i32(
                    ptr,
                    RecordDescriptor::type_offset(consumer_index),
                    PADDING_MSG_TYPE_ID,
                    Ordering::Relaxed,
                );
                store_i32(
                    ptr,
                    RecordDescriptor::length_offset(consumer_index),
                    -length,
                    Ordering::Release,
                );
            }
            return true;
        }

        if length == 0 {
            let limit = if producer_index > consumer_index {
                producer_index
            } else {
                self.capacity
            };
            let mut i = consumer_index + RecordDescriptor::ALIGNMENT;
            while i < limit {
                if unsafe { load_i32(ptr, RecordDescriptor::length_offset(i), Ordering::Acquire) }
                    != 0
                {
                    if self.scan_back_to_confirm_still_zeroed(i, consumer_index) {
                        let padding = (i - consumer_index) as i32;
                        unsafe {
                            store_i32(
                                ptr,
                                RecordDescriptor::type_offset(consumer_index),
                                PADDING_MSG_TYPE_ID,
                                Ordering::Relaxed,
                            );
                            store_i32(
                                ptr,
                                RecordDescriptor::length_offset(consumer_index),
                                padding,
                                Ordering::Release,
                            );
                        }
                        return true;
                    }
                    break;
                }
                i += RecordDescriptor::ALIGNMENT;
            }
        }

        false
    }

    #[inline]
    fn next_correlation_id(&self) -> i64 {
        unsafe { fetch_add_i64(self.buffer.raw_ptr(), self.correlation_id_counter_index, 1, Ordering::AcqRel) }
    }

    #[inline]
    fn set_consumer_heartbeat_time(&self, time: i64) {
        unsafe { store_i64(self.buffer.raw_ptr(), self.consumer_heartbeat_index, time, Ordering::Release) };
    }

    #[inline]
    fn consumer_heartbeat_time(&self) -> i64 {
        unsafe { load_i64(self.buffer.raw_ptr(), self.consumer_heartbeat_index, Ordering::Acquire) }
    }

    #[inline]
    fn producer_position(&self) -> i64 {
        unsafe { load_i64(self.buffer.raw_ptr(), self.tail_position_index, Ordering::Acquire) }
    }

    #[inline]
    fn consumer_position(&self) -> i64 {
        unsafe { load_i64(self.buffer.raw_ptr(), self.head_position_index, Ordering::Acquire) }
    }

    #[inline]
    fn size(&self) -> usize {
        let ptr = self.buffer.raw_ptr();
        let mut head_before = unsafe { load_i64(ptr, self.head_position_index, Ordering::Acquire) };
        loop {
            let tail = unsafe { load_i64(ptr, self.tail_position_index, Ordering::Acquire) };
            let head_after = unsafe { load_i64(ptr, self.head_position_index, Ordering::Acquire) };
            if head_before == head_after {
                return ((tail - head_after).max(0) as usize).min(self.capacity);
            }
            head_before = head_after;
        }
    }
}
