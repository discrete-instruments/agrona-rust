use alloc::{format, string::ToString};
use core::sync::atomic::{fence, AtomicI64, Ordering};

use crate::bit_util::{BitUtil, CACHE_LINE_LENGTH, SIZE_OF_INT, SIZE_OF_LONG};
use crate::buffer::{
    get_bytes_atomic_i32, put_bytes_atomic_i32_padded, AlignedBuffer, AtomicBuffer,
    MutableDirectBuffer, UnsafeBuffer, UnsafeBufferRef,
};
use crate::concurrent::MessageHandler;
use crate::error::AgronaError;

/// Contiguous trailer layout for broadcast buffers matching
/// `org.agrona.concurrent.broadcast.BroadcastBufferDescriptor`.
pub struct BroadcastBufferDescriptor;

impl BroadcastBufferDescriptor {
    pub const TAIL_INTENT_COUNTER_OFFSET: usize = 0;
    pub const TAIL_COUNTER_OFFSET: usize = Self::TAIL_INTENT_COUNTER_OFFSET + SIZE_OF_LONG; // 8
    pub const LATEST_COUNTER_OFFSET: usize = Self::TAIL_COUNTER_OFFSET + SIZE_OF_LONG; // 16
    pub const TRAILER_LENGTH: usize = CACHE_LINE_LENGTH * 2; // 128

    pub const MAX_CAPACITY: usize = 1 << 30;
    pub const MIN_CAPACITY: usize = 16;

    pub fn check_capacity(data_capacity: usize) -> Result<(), AgronaError> {
        if !BitUtil::is_power_of_two_usize(data_capacity)
            || !(Self::MIN_CAPACITY..=Self::MAX_CAPACITY).contains(&data_capacity)
        {
            return Err(AgronaError::InvalidState(format!(
                "capacity must be a power of 2 in {}..={}: data_capacity={data_capacity}",
                Self::MIN_CAPACITY,
                Self::MAX_CAPACITY
            )));
        }
        Ok(())
    }
}

/// Record layout descriptor matching `org.agrona.concurrent.broadcast.RecordDescriptor`.
pub struct RecordDescriptor;

impl RecordDescriptor {
    pub const PADDING_MSG_TYPE_ID: i32 = -1;
    pub const LENGTH_OFFSET: usize = 0;
    pub const TYPE_OFFSET: usize = Self::LENGTH_OFFSET + SIZE_OF_INT; // 4
    pub const HEADER_LENGTH: usize = Self::TYPE_OFFSET + SIZE_OF_INT; // 8
    pub const RECORD_ALIGNMENT: usize = Self::HEADER_LENGTH; // 8

    #[inline(always)]
    pub const fn length_offset(record_offset: usize) -> usize {
        record_offset + Self::LENGTH_OFFSET
    }

    #[inline(always)]
    pub const fn type_offset(record_offset: usize) -> usize {
        record_offset + Self::TYPE_OFFSET
    }

    #[inline(always)]
    pub const fn msg_offset(record_offset: usize) -> usize {
        record_offset + Self::HEADER_LENGTH
    }

    #[inline]
    pub const fn calculate_max_message_length(capacity: usize) -> usize {
        capacity / 8
    }

    #[inline]
    pub fn check_type_id(msg_type_id: i32) -> Result<(), AgronaError> {
        if msg_type_id < 1 {
            return Err(AgronaError::InvalidArgument(format!(
                "type id must be greater than zero: msg_type_id={msg_type_id}"
            )));
        }
        Ok(())
    }
}

/// Single-producer broadcast transmitter over an off-heap ring buffer, byte-for-byte compatible
/// with `org.agrona.concurrent.broadcast.BroadcastTransmitter`.
///
/// # Example
/// ```
/// use std::sync::Arc;
/// use agrona::buffer::{AtomicAlignedBuffer, DirectBuffer};
/// use agrona::concurrent::broadcast::{
///     BroadcastBufferDescriptor, BroadcastReceiver, BroadcastTransmitter, CopyBroadcastReceiver,
/// };
///
/// let buf = Arc::new(AtomicAlignedBuffer::new(1024 + BroadcastBufferDescriptor::TRAILER_LENGTH));
/// let mut tx = BroadcastTransmitter::new(Arc::clone(&buf)).unwrap();
/// let mut rx = CopyBroadcastReceiver::new(BroadcastReceiver::new(buf).unwrap());
///
/// tx.transmit(3, b"event").unwrap();
/// assert_eq!(rx.receive_fn(|ty, b, o, l| {
///     assert_eq!(ty, 3);
///     assert_eq!(&b.as_slice()[o..o + l], b"event");
/// }).unwrap(), 1);
/// ```
pub struct BroadcastTransmitter<B: AtomicBuffer = UnsafeBuffer> {
    buffer: B,
    capacity: usize,
    max_msg_length: usize,
    tail_intent_counter_index: usize,
    tail_counter_index: usize,
    latest_counter_index: usize,
}

impl<B: AtomicBuffer> BroadcastTransmitter<B> {
    pub fn new(buffer: B) -> Result<Self, AgronaError> {
        buffer.verify_alignment()?;
        if !buffer.is_writable() {
            return Err(AgronaError::InvalidArgument(
                "broadcast transmitter buffer must be writable".to_string(),
            ));
        }
        if buffer.capacity()
            < BroadcastBufferDescriptor::TRAILER_LENGTH + BroadcastBufferDescriptor::MIN_CAPACITY
        {
            return Err(AgronaError::InvalidState(format!(
                "buffer capacity={} too small for broadcast trailer",
                buffer.capacity()
            )));
        }
        let capacity = buffer.capacity() - BroadcastBufferDescriptor::TRAILER_LENGTH;
        BroadcastBufferDescriptor::check_capacity(capacity)?;

        Ok(Self {
            buffer,
            capacity,
            max_msg_length: RecordDescriptor::calculate_max_message_length(capacity),
            tail_intent_counter_index: capacity
                + BroadcastBufferDescriptor::TAIL_INTENT_COUNTER_OFFSET,
            tail_counter_index: capacity + BroadcastBufferDescriptor::TAIL_COUNTER_OFFSET,
            latest_counter_index: capacity + BroadcastBufferDescriptor::LATEST_COUNTER_OFFSET,
        })
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    #[inline]
    pub fn max_msg_length(&self) -> usize {
        self.max_msg_length
    }

    #[inline]
    pub fn buffer(&self) -> &B {
        &self.buffer
    }

    pub fn transmit(&mut self, msg_type_id: i32, src: &[u8]) -> Result<(), AgronaError> {
        self.transmit_impl(msg_type_id, src.len(), |buf, dst_offset| {
            if !src.is_empty() {
                // SAFETY: `dst_offset` is 8-byte aligned and padded 4-byte writes stay within record bounds.
                unsafe { put_bytes_atomic_i32_padded(buf.raw_ptr().add(dst_offset), src) };
            }
        })
    }

    pub fn transmit_buffer(
        &mut self,
        msg_type_id: i32,
        src: &dyn crate::buffer::DirectBuffer,
        src_index: usize,
        length: usize,
    ) -> Result<(), AgronaError> {
        src.try_bounds_check(src_index, length)?;
        let bytes = &src.as_slice()[src_index..src_index + length];
        self.transmit(msg_type_id, bytes)
    }

    /// Transmits a message of `length` bytes constructed directly in the broadcast slot via
    /// `writer(&buffer, payload_offset)`, avoiding any intermediate copy.
    ///
    /// # Example
    /// ```
    /// use std::sync::Arc;
    /// use agrona::buffer::{AtomicAlignedBuffer, AtomicBuffer, DirectBuffer};
    /// use agrona::concurrent::broadcast::{
    ///     BroadcastBufferDescriptor, BroadcastReceiver, BroadcastTransmitter, CopyBroadcastReceiver,
    /// };
    ///
    /// let buf = Arc::new(AtomicAlignedBuffer::new(1024 + BroadcastBufferDescriptor::TRAILER_LENGTH));
    /// let mut tx = BroadcastTransmitter::new(Arc::clone(&buf)).unwrap();
    /// let mut rx = CopyBroadcastReceiver::new(BroadcastReceiver::new(buf).unwrap());
    ///
    /// tx.transmit_with(4, 5, |b, off| b.put_bytes_relaxed(off, b"hello")).unwrap();
    /// assert_eq!(rx.receive_fn(|ty, b, o, l| {
    ///     assert_eq!(ty, 4);
    ///     assert_eq!(&b.as_slice()[o..o + l], b"hello");
    /// }).unwrap(), 1);
    /// ```
    pub fn transmit_with<F>(
        &mut self,
        msg_type_id: i32,
        length: usize,
        writer: F,
    ) -> Result<(), AgronaError>
    where
        F: FnOnce(&B, usize),
    {
        self.transmit_impl(msg_type_id, length, |buf, dst_offset| {
            writer(buf, dst_offset);
        })
    }

    #[inline]
    fn transmit_impl<F>(
        &mut self,
        msg_type_id: i32,
        length: usize,
        write_payload: F,
    ) -> Result<(), AgronaError>
    where
        F: FnOnce(&mut B, usize),
    {
        RecordDescriptor::check_type_id(msg_type_id)?;
        if length > self.max_msg_length {
            return Err(AgronaError::InvalidArgument(format!(
                "encoded message exceeds maxMsgLength={}: length={length}",
                self.max_msg_length
            )));
        }

        let mut current_tail = self.buffer.get_i64_opaque(self.tail_counter_index);
        let mut record_offset = (current_tail as usize) & (self.capacity - 1);
        let record_length = RecordDescriptor::HEADER_LENGTH + length;
        let record_length_aligned =
            BitUtil::align_usize(record_length, RecordDescriptor::RECORD_ALIGNMENT);
        let new_tail = current_tail.wrapping_add(record_length_aligned as i64);
        let to_end_of_buffer = self.capacity - record_offset;

        if to_end_of_buffer < record_length_aligned {
            self.signal_tail_intent(new_tail.wrapping_add(to_end_of_buffer as i64));
            self.insert_padding_record(record_offset, to_end_of_buffer);
            current_tail = current_tail.wrapping_add(to_end_of_buffer as i64);
            record_offset = 0;
        } else {
            self.signal_tail_intent(new_tail);
        }

        self.buffer.put_i32_opaque(
            RecordDescriptor::length_offset(record_offset),
            record_length as i32,
        );
        self.buffer
            .put_i32_opaque(RecordDescriptor::type_offset(record_offset), msg_type_id);
        write_payload(
            &mut self.buffer,
            RecordDescriptor::msg_offset(record_offset),
        );

        self.buffer
            .put_i64_release(self.latest_counter_index, current_tail);
        self.buffer.put_i64_release(
            self.tail_counter_index,
            current_tail.wrapping_add(record_length_aligned as i64),
        );

        Ok(())
    }

    #[inline]
    fn signal_tail_intent(&self, new_tail: i64) {
        let prev = self.buffer.get_i64_opaque(self.tail_intent_counter_index);
        let intent = if new_tail.wrapping_sub(prev) > 0 {
            new_tail
        } else {
            prev
        };
        self.buffer
            .put_i64_release(self.tail_intent_counter_index, intent);
        // Ordered fence ensures subsequent relaxed record writes cannot reorder before `tail_intent`.
        fence(Ordering::Release);
    }

    #[inline]
    fn insert_padding_record(&self, record_offset: usize, length: usize) {
        self.buffer.put_i32_opaque(
            record_offset + RecordDescriptor::LENGTH_OFFSET,
            length as i32,
        );
        self.buffer.put_i32_opaque(
            record_offset + RecordDescriptor::TYPE_OFFSET,
            RecordDescriptor::PADDING_MSG_TYPE_ID,
        );
    }
}

/// Optimistic lock-free broadcast receiver matching
/// `org.agrona.concurrent.broadcast.BroadcastReceiver`.
pub struct BroadcastReceiver<B: AtomicBuffer = UnsafeBuffer> {
    buffer: B,
    capacity: usize,
    mask: usize,
    tail_intent_counter_index: usize,
    tail_counter_index: usize,
    latest_counter_index: usize,
    record_offset: usize,
    cursor: i64,
    next_record: i64,
    lapped_count: AtomicI64,
}

impl<B: AtomicBuffer> BroadcastReceiver<B> {
    pub fn new(buffer: B) -> Result<Self, AgronaError> {
        buffer.verify_alignment()?;
        if buffer.capacity()
            < BroadcastBufferDescriptor::TRAILER_LENGTH + BroadcastBufferDescriptor::MIN_CAPACITY
        {
            return Err(AgronaError::InvalidState(format!(
                "buffer capacity={} too small for broadcast trailer",
                buffer.capacity()
            )));
        }
        let capacity = buffer.capacity() - BroadcastBufferDescriptor::TRAILER_LENGTH;
        BroadcastBufferDescriptor::check_capacity(capacity)?;

        let mask = capacity - 1;
        let tail_intent_counter_index =
            capacity + BroadcastBufferDescriptor::TAIL_INTENT_COUNTER_OFFSET;
        let tail_counter_index = capacity + BroadcastBufferDescriptor::TAIL_COUNTER_OFFSET;
        let latest_counter_index = capacity + BroadcastBufferDescriptor::LATEST_COUNTER_OFFSET;

        let cursor = buffer.get_i64_volatile(latest_counter_index);
        let record_offset = (cursor as usize) & mask;

        Ok(Self {
            buffer,
            capacity,
            mask,
            tail_intent_counter_index,
            tail_counter_index,
            latest_counter_index,
            record_offset,
            cursor,
            next_record: cursor,
            lapped_count: AtomicI64::new(0),
        })
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Returns a reference to the backing atomic buffer.
    ///
    /// Callers reading from this buffer concurrently with an active [`BroadcastTransmitter`] must
    /// only use atomic load methods.
    #[inline]
    pub fn buffer(&self) -> &B {
        &self.buffer
    }

    #[inline]
    pub fn lapped_count(&self) -> i64 {
        self.lapped_count.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn type_id(&self) -> i32 {
        self.buffer
            .get_i32_opaque(self.record_offset + RecordDescriptor::TYPE_OFFSET)
    }

    #[inline]
    pub fn offset(&self) -> usize {
        self.record_offset + RecordDescriptor::HEADER_LENGTH
    }

    #[inline]
    pub fn length(&self) -> i32 {
        self.buffer
            .get_i32_opaque(self.record_offset + RecordDescriptor::LENGTH_OFFSET)
            .wrapping_sub(RecordDescriptor::HEADER_LENGTH as i32)
    }

    #[inline]
    fn validate_cursor(&self, cursor: i64) -> bool {
        let tail_intent = self.buffer.get_i64_opaque(self.tail_intent_counter_index);
        cursor
            .wrapping_add(self.capacity as i64)
            .wrapping_sub(tail_intent)
            > 0
    }

    #[inline]
    pub fn validate(&self) -> bool {
        fence(Ordering::Acquire);
        self.validate_cursor(self.cursor)
    }

    pub fn receive_next(&mut self) -> bool {
        let mut is_available = false;
        let tail = self.buffer.get_i64_volatile(self.tail_counter_index);
        let mut cursor = self.next_record;

        if tail.wrapping_sub(cursor) > 0 {
            let mut record_offset = (cursor as usize) & self.mask;
            if !self.validate_cursor(cursor) {
                let prev = self.lapped_count.load(Ordering::Relaxed);
                self.lapped_count
                    .store(prev.wrapping_add(1), Ordering::Relaxed);
                cursor = self.buffer.get_i64_volatile(self.latest_counter_index);
                record_offset = (cursor as usize) & self.mask;
            }

            self.cursor = cursor;
            self.record_offset = record_offset;
            self.next_record = cursor;

            if (record_offset & (RecordDescriptor::RECORD_ALIGNMENT - 1)) != 0
                || record_offset + RecordDescriptor::HEADER_LENGTH > self.capacity
            {
                return true;
            }

            let raw_len = self
                .buffer
                .get_i32_opaque(RecordDescriptor::length_offset(record_offset));
            let type_id = self
                .buffer
                .get_i32_opaque(RecordDescriptor::type_offset(record_offset));
            let max_rec_len = RecordDescriptor::HEADER_LENGTH
                + RecordDescriptor::calculate_max_message_length(self.capacity);

            if type_id == RecordDescriptor::PADDING_MSG_TYPE_ID {
                if raw_len <= 0 || (raw_len as usize) != self.capacity - record_offset {
                    return true;
                }
                let zero_len = self.buffer.get_i32_opaque(RecordDescriptor::LENGTH_OFFSET);
                if zero_len < RecordDescriptor::HEADER_LENGTH as i32
                    || (zero_len as usize) > max_rec_len
                {
                    return true;
                }
                let padding_end = cursor.wrapping_add((self.capacity - record_offset) as i64);
                let aligned_zero =
                    BitUtil::align_usize(zero_len as usize, RecordDescriptor::RECORD_ALIGNMENT);
                self.cursor = padding_end;
                self.record_offset = 0;
                self.next_record = padding_end.wrapping_add(aligned_zero as i64);
            } else {
                if raw_len < RecordDescriptor::HEADER_LENGTH as i32
                    || (raw_len as usize) > max_rec_len
                {
                    return true;
                }
                let aligned =
                    BitUtil::align_usize(raw_len as usize, RecordDescriptor::RECORD_ALIGNMENT);
                if record_offset + aligned > self.capacity {
                    return true;
                }
                self.next_record = cursor.wrapping_add(aligned as i64);
            }

            is_available = true;
        }

        is_available
    }
}

/// Safe copying wrapper over [`BroadcastReceiver`] matching
/// `org.agrona.concurrent.broadcast.CopyBroadcastReceiver`.
pub struct CopyBroadcastReceiver<
    B: AtomicBuffer = UnsafeBuffer,
    S: MutableDirectBuffer = AlignedBuffer,
> {
    receiver: BroadcastReceiver<B>,
    scratch_buffer: S,
}

impl<B: AtomicBuffer> CopyBroadcastReceiver<B, AlignedBuffer> {
    pub const SCRATCH_BUFFER_LENGTH: usize = 4096;

    pub fn new(receiver: BroadcastReceiver<B>) -> Self {
        Self {
            receiver,
            scratch_buffer: AlignedBuffer::new(Self::SCRATCH_BUFFER_LENGTH),
        }
    }

    pub fn with_scratch_length(
        receiver: BroadcastReceiver<B>,
        scratch_length: usize,
    ) -> Result<Self, AgronaError> {
        Ok(Self {
            receiver,
            scratch_buffer: AlignedBuffer::new(scratch_length),
        })
    }
}

impl<B: AtomicBuffer, S: MutableDirectBuffer> CopyBroadcastReceiver<B, S> {
    pub fn with_scratch(receiver: BroadcastReceiver<B>, scratch_buffer: S) -> Self {
        Self {
            receiver,
            scratch_buffer,
        }
    }

    #[inline]
    pub fn receiver(&self) -> &BroadcastReceiver<B> {
        &self.receiver
    }

    #[inline]
    pub fn receiver_mut(&mut self) -> &mut BroadcastReceiver<B> {
        &mut self.receiver
    }

    #[inline]
    pub fn receive_fn<F>(&mut self, mut f: F) -> Result<usize, AgronaError>
    where
        F: FnMut(i32, UnsafeBufferRef<'_>, usize, usize),
    {
        self.receive(&mut f)
    }

    /// Receives at most one message into `scratch_buffer`, re-validating before invoking `handler`.
    pub fn receive<H: MessageHandler>(&mut self, handler: &mut H) -> Result<usize, AgronaError> {
        let last_seen_lapped = self.receiver.lapped_count();
        if !self.receiver.receive_next() {
            return Ok(0);
        }

        if last_seen_lapped != self.receiver.lapped_count() {
            return Err(AgronaError::InvalidState(
                "unable to keep up with broadcast".to_string(),
            ));
        }

        let raw_len = self.receiver.length();
        let cap = self.receiver.capacity();
        let max_msg_len = RecordDescriptor::calculate_max_message_length(cap);
        if raw_len < 0 || (raw_len as usize) > max_msg_len {
            if !self.receiver.validate() {
                return Err(AgronaError::InvalidState(
                    "unable to keep up with broadcast".to_string(),
                ));
            }
            return Err(AgronaError::InvalidState(format!(
                "corrupt broadcast record length: {raw_len}"
            )));
        }
        let length = raw_len as usize;
        let rec_offset = self.receiver.offset();
        if rec_offset.checked_add(length).map_or(true, |end| end > cap) {
            if !self.receiver.validate() {
                return Err(AgronaError::InvalidState(
                    "unable to keep up with broadcast".to_string(),
                ));
            }
            return Err(AgronaError::InvalidState(format!(
                "corrupt broadcast record range: offset={rec_offset}, length={length}, capacity={cap}"
            )));
        }

        if length > self.scratch_buffer.capacity() {
            if !self.receiver.validate() {
                return Err(AgronaError::InvalidState(
                    "unable to keep up with broadcast".to_string(),
                ));
            }
            if !self.scratch_buffer.is_expandable() {
                return Err(AgronaError::InvalidState(format!(
                    "buffer required size of {length} but only has {}",
                    self.scratch_buffer.capacity()
                )));
            }
            self.scratch_buffer.ensure_capacity(0, length);
        }

        let msg_type_id = self.receiver.type_id();
        if length > 0 {
            let dst = &mut self.scratch_buffer.as_mut_slice()[..length];
            // SAFETY: `rec_offset` is 8-byte aligned and 4-byte padded read stays within `0..cap`.
            unsafe {
                get_bytes_atomic_i32(self.receiver.buffer().raw_ptr().add(rec_offset), dst);
            }
        }

        if !self.receiver.validate() {
            return Err(AgronaError::InvalidState(
                "unable to keep up with broadcast".to_string(),
            ));
        }

        let scratch_view = UnsafeBufferRef::new(&self.scratch_buffer.as_slice()[..length]);
        handler.on_message(msg_type_id, scratch_view, 0, length);
        Ok(1)
    }
}
