use alloc::{format, string::ToString, vec::Vec};
use core::mem::MaybeUninit;
use core::sync::atomic::{fence, AtomicBool, AtomicI32, AtomicI64, Ordering};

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
use crate::buffer::{
    get_bytes_atomic_i64_raw, put_bytes_atomic_i64_padded, zero_atomic_i32, AtomicBuffer,
    DirectBuffer, UnsafeBuffer, UnsafeBufferRef,
};
use crate::concurrent::{Action, CachePadded, ControlledMessageHandler, MessageHandler};
use crate::error::AgronaError;

/// Off-heap trailer layout descriptors matching `org.agrona.concurrent.ringbuffer.RingBufferDescriptor`.
pub struct RingBufferDescriptor;

impl RingBufferDescriptor {
    pub const TAIL_POSITION_OFFSET: usize = CACHE_LINE_LENGTH * 2; // 128
    pub const HEAD_CACHE_POSITION_OFFSET: usize =
        Self::TAIL_POSITION_OFFSET + CACHE_LINE_LENGTH * 2; // 256
    pub const HEAD_POSITION_OFFSET: usize =
        Self::HEAD_CACHE_POSITION_OFFSET + CACHE_LINE_LENGTH * 2; // 384
    pub const CORRELATION_COUNTER_OFFSET: usize =
        Self::HEAD_POSITION_OFFSET + CACHE_LINE_LENGTH * 2; // 512
    pub const CONSUMER_HEARTBEAT_OFFSET: usize =
        Self::CORRELATION_COUNTER_OFFSET + CACHE_LINE_LENGTH * 2; // 640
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
        src.try_bounds_check(src_index, length)?;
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
        F: FnMut(i32, UnsafeBufferRef<'_>, usize, usize),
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
        F: FnMut(i32, UnsafeBufferRef<'_>, usize, usize) -> Action,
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
/// Forgetting this guard via `core::mem::forget` leaves the claimed slot uncommitted, stalling
/// the consumer until [`RingBuffer::unblock`] (if supported) times out and reclaims it; calling
/// `RingBuffer::commit` or `RingBuffer::abort` manually after a timeout introduces an ABA hazard
/// if the slot has already been reused.
///
/// # Example
/// ```
/// use agrona::buffer::{AtomicAlignedBuffer, DirectBuffer};
/// use agrona::concurrent::ringbuffer::{OneToOneRingBuffer, RingBuffer, RingBufferDescriptor};
///
/// let rb = OneToOneRingBuffer::new(AtomicAlignedBuffer::new(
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

    /// Returns a slice view over `[self.offset .. self.offset + self.length]` of the underlying
    /// buffer.
    ///
    /// # Safety
    /// The returned `UnsafeBuffer` aliases shared atomic memory. Callers must only access it via
    /// atomic methods before committing/aborting, and must not allow it to outlive this claim or
    /// the backing buffer.
    #[inline]
    pub unsafe fn raw_buffer(&self) -> UnsafeBuffer {
        self.buffer.slice(self.offset, self.length)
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
        if rel_offset == 0 && src.len() == self.length {
            // SAFETY: `self.offset` is 8-byte aligned and the claim holds `align(HEADER + len, 8)` bytes.
            unsafe { put_bytes_atomic_i64_padded(self.buffer.raw_ptr().add(self.offset), src) };
        } else {
            self.buffer.put_bytes_relaxed(self.offset + rel_offset, src);
        }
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

#[cold]
#[inline(never)]
fn panic_concurrent_access(role: &str) -> ! {
    panic!("concurrent {role} access on single-{role} ring buffer is forbidden");
}

struct ActiveGuard<'a>(&'a AtomicBool);

impl<'a> ActiveGuard<'a> {
    #[inline]
    fn acquire(flag: &'a AtomicBool, role: &str) -> Self {
        if flag.swap(true, Ordering::Acquire) {
            panic_concurrent_access(role);
        }
        Self(flag)
    }
}

impl Drop for ActiveGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

struct ReadGuard<const ZERO_ON_READ: bool> {
    ptr: *mut u8,
    head_pos_idx: usize,
    head: i64,
    head_index: usize,
    bytes_read: usize,
}

impl<const ZERO_ON_READ: bool> Drop for ReadGuard<ZERO_ON_READ> {
    fn drop(&mut self) {
        if self.bytes_read > 0 {
            unsafe {
                if ZERO_ON_READ {
                    zero_atomic_i32(self.ptr.add(self.head_index), self.bytes_read);
                }
                store_i64(
                    self.ptr,
                    self.head_pos_idx,
                    self.head.wrapping_add(self.bytes_read as i64),
                    Ordering::Release,
                );
            }
        }
    }
}

struct RingBufferCore<B: AtomicBuffer, const ZERO_ON_READ: bool> {
    capacity: usize,
    max_msg_length: usize,
    tail_position_index: usize,
    head_cache_position_index: usize,
    head_position_index: usize,
    correlation_id_counter_index: usize,
    consumer_heartbeat_index: usize,
    buffer: B,
    consumer_active: CachePadded<AtomicBool>,
}

impl<B: AtomicBuffer, const ZERO_ON_READ: bool> RingBufferCore<B, ZERO_ON_READ> {
    fn new(buffer: B, min_capacity: usize) -> Result<Self, AgronaError> {
        buffer.verify_alignment()?;
        if !buffer.is_writable() {
            return Err(AgronaError::InvalidArgument(
                "ring buffer backing must be writable".to_string(),
            ));
        }
        let capacity = RingBufferDescriptor::check_capacity(buffer.capacity(), min_capacity)?;
        let max_msg_length = if capacity == min_capacity {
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
            consumer_active: CachePadded::new(AtomicBool::new(false)),
        })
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
    unsafe fn view(&self) -> UnsafeBuffer {
        UnsafeBuffer::from_raw_parts(self.buffer.raw_ptr(), self.capacity)
    }

    #[inline]
    fn write_claimed_payload(&self, rec_idx: usize, msg_type_id: i32, src: &[u8]) {
        let length = src.len();
        let record_length = RecordDescriptor::HEADER_LENGTH + length;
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
                put_bytes_atomic_i64_padded(
                    ptr.add(RecordDescriptor::encoded_msg_offset(rec_idx)),
                    src,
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
    }

    #[inline]
    fn claim_header(&self, rec_idx: usize, msg_type_id: i32, length: usize) -> isize {
        let record_length = RecordDescriptor::HEADER_LENGTH + length;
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
        RecordDescriptor::encoded_msg_offset(rec_idx) as isize
    }

    fn finalize_record(&self, index: usize, abort: bool) -> Result<(), AgronaError> {
        let record_index = self.compute_record_index(index)?;
        let ptr = self.buffer.raw_ptr();
        let record_length = unsafe {
            load_i32(
                ptr,
                RecordDescriptor::length_offset(record_index),
                Ordering::Relaxed,
            )
        };
        if record_length >= 0 {
            let msg_type_id = unsafe {
                load_i32(
                    ptr,
                    RecordDescriptor::type_offset(record_index),
                    Ordering::Relaxed,
                )
            };
            let op = if abort { "abort" } else { "commit" };
            let state = if msg_type_id == PADDING_MSG_TYPE_ID {
                "aborted"
            } else {
                "committed"
            };
            return Err(AgronaError::InvalidState(format!(
                "cannot {op} already {state} message at index {index}"
            )));
        }
        let Some(pos_len) = record_length.checked_neg() else {
            return Err(AgronaError::InvalidState(format!(
                "corrupt record length {record_length} at index {index}"
            )));
        };
        let pos_len_usize = pos_len as usize;
        if pos_len_usize < RecordDescriptor::HEADER_LENGTH
            || pos_len_usize > self.capacity - record_index
        {
            return Err(AgronaError::InvalidState(format!(
                "corrupt record length {record_length} at index {index}"
            )));
        }
        unsafe {
            if abort {
                store_i32(
                    ptr,
                    RecordDescriptor::type_offset(record_index),
                    PADDING_MSG_TYPE_ID,
                    Ordering::Relaxed,
                );
            }
            store_i32(
                ptr,
                RecordDescriptor::length_offset(record_index),
                pos_len,
                Ordering::Release,
            );
        }
        Ok(())
    }

    #[inline]
    fn deliver_payload<F>(
        ptr: *const u8,
        record_index: usize,
        rec_len: usize,
        stack_buf: &mut MaybeUninit<[u8; 512]>,
        heap_buf: &mut Vec<u8>,
        call: F,
    ) where
        F: FnOnce(UnsafeBufferRef<'_>, usize),
    {
        let msg_len = rec_len - RecordDescriptor::HEADER_LENGTH;
        if msg_len == 0 {
            call(UnsafeBufferRef::empty(), 0);
            return;
        }
        let msg_offset = RecordDescriptor::encoded_msg_offset(record_index);
        if msg_len <= 512 {
            let dst_ptr = stack_buf.as_mut_ptr() as *mut u8;
            // SAFETY: `msg_offset` is 8-byte aligned, record bounds were checked (`RB-1`), and
            // `get_bytes_atomic_i64_raw` initializes `dst_ptr[..msg_len]`.
            unsafe {
                get_bytes_atomic_i64_raw(ptr.add(msg_offset), dst_ptr, msg_len);
                let view = core::slice::from_raw_parts(dst_ptr, msg_len);
                call(UnsafeBufferRef::new(view), msg_len);
            }
        } else {
            heap_buf.clear();
            heap_buf.reserve(msg_len);
            let dst_ptr = heap_buf.as_mut_ptr();
            // SAFETY: `msg_offset` is 8-byte aligned, `heap_buf` has capacity `>= msg_len`, and
            // `get_bytes_atomic_i64_raw` initializes `dst_ptr[..msg_len]` before `set_len`.
            unsafe {
                get_bytes_atomic_i64_raw(ptr.add(msg_offset), dst_ptr, msg_len);
                heap_buf.set_len(msg_len);
            }
            call(UnsafeBufferRef::new(heap_buf), msg_len);
        }
    }

    fn read<H: MessageHandler>(&self, handler: &mut H, message_count_limit: usize) -> usize {
        let _consumer = ActiveGuard::acquire(&self.consumer_active.0, "consumer");
        let ptr = self.buffer.raw_ptr();
        let head = unsafe { load_i64(ptr, self.head_position_index, Ordering::Relaxed) };
        let head_index = (head as usize) & (self.capacity - 1);
        if (head_index & (RecordDescriptor::ALIGNMENT - 1)) != 0 {
            return 0;
        }
        let max_block_length = self.capacity - head_index;

        let mut guard = ReadGuard::<ZERO_ON_READ> {
            ptr,
            head_pos_idx: self.head_position_index,
            head,
            head_index,
            bytes_read: 0,
        };
        let mut messages_read = 0usize;
        let mut stack_buf = MaybeUninit::<[u8; 512]>::uninit();
        let mut heap_buf = Vec::new();

        while guard.bytes_read < max_block_length && messages_read < message_count_limit {
            let record_index = guard.head_index + guard.bytes_read;
            let record_length = unsafe {
                load_i32(
                    ptr,
                    RecordDescriptor::length_offset(record_index),
                    Ordering::Acquire,
                )
            };
            if record_length <= 0 {
                break;
            }
            let rec_len = record_length as usize;
            let aligned_length = BitUtil::align_usize(rec_len, RecordDescriptor::ALIGNMENT);
            if rec_len < RecordDescriptor::HEADER_LENGTH
                || aligned_length > max_block_length - guard.bytes_read
            {
                break;
            }
            guard.bytes_read += aligned_length;

            let message_type_id = unsafe {
                load_i32(
                    ptr,
                    RecordDescriptor::type_offset(record_index),
                    Ordering::Relaxed,
                )
            };
            if message_type_id == PADDING_MSG_TYPE_ID {
                continue;
            }

            Self::deliver_payload(
                ptr,
                record_index,
                rec_len,
                &mut stack_buf,
                &mut heap_buf,
                |buf_ref, msg_len| handler.on_message(message_type_id, buf_ref, 0, msg_len),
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
        let _consumer = ActiveGuard::acquire(&self.consumer_active.0, "consumer");
        let ptr = self.buffer.raw_ptr();
        let head = unsafe { load_i64(ptr, self.head_position_index, Ordering::Relaxed) };
        let head_index = (head as usize) & (self.capacity - 1);
        if (head_index & (RecordDescriptor::ALIGNMENT - 1)) != 0 {
            return 0;
        }
        let mut max_block_length = self.capacity - head_index;

        let mut guard = ReadGuard::<ZERO_ON_READ> {
            ptr,
            head_pos_idx: self.head_position_index,
            head,
            head_index,
            bytes_read: 0,
        };
        let mut messages_read = 0usize;
        let mut stack_buf = MaybeUninit::<[u8; 512]>::uninit();
        let mut heap_buf = Vec::new();

        while guard.bytes_read < max_block_length && messages_read < message_count_limit {
            let record_index = guard.head_index + guard.bytes_read;
            let record_length = unsafe {
                load_i32(
                    ptr,
                    RecordDescriptor::length_offset(record_index),
                    Ordering::Acquire,
                )
            };
            if record_length <= 0 {
                break;
            }
            let rec_len = record_length as usize;
            let aligned_length = BitUtil::align_usize(rec_len, RecordDescriptor::ALIGNMENT);
            if rec_len < RecordDescriptor::HEADER_LENGTH
                || aligned_length > max_block_length - guard.bytes_read
            {
                break;
            }
            guard.bytes_read += aligned_length;

            let message_type_id = unsafe {
                load_i32(
                    ptr,
                    RecordDescriptor::type_offset(record_index),
                    Ordering::Relaxed,
                )
            };
            if message_type_id == PADDING_MSG_TYPE_ID {
                continue;
            }

            let mut action = Action::Continue;
            Self::deliver_payload(
                ptr,
                record_index,
                rec_len,
                &mut stack_buf,
                &mut heap_buf,
                |buf_ref, msg_len| {
                    action = handler.on_message(message_type_id, buf_ref, 0, msg_len);
                },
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
                    let next_head = guard.head.wrapping_add(committed as i64);
                    unsafe {
                        if ZERO_ON_READ {
                            zero_atomic_i32(ptr.add(guard.head_index), committed);
                        }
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

    #[inline]
    fn next_correlation_id(&self) -> i64 {
        unsafe {
            fetch_add_i64(
                self.buffer.raw_ptr(),
                self.correlation_id_counter_index,
                1,
                Ordering::SeqCst,
            )
        }
    }

    #[inline]
    fn set_consumer_heartbeat_time(&self, time: i64) {
        unsafe {
            store_i64(
                self.buffer.raw_ptr(),
                self.consumer_heartbeat_index,
                time,
                Ordering::Release,
            )
        };
    }

    #[inline]
    fn consumer_heartbeat_time(&self) -> i64 {
        unsafe {
            load_i64(
                self.buffer.raw_ptr(),
                self.consumer_heartbeat_index,
                Ordering::Acquire,
            )
        }
    }

    #[inline]
    fn producer_position(&self) -> i64 {
        unsafe {
            load_i64(
                self.buffer.raw_ptr(),
                self.tail_position_index,
                Ordering::Acquire,
            )
        }
    }

    #[inline]
    fn consumer_position(&self) -> i64 {
        unsafe {
            load_i64(
                self.buffer.raw_ptr(),
                self.head_position_index,
                Ordering::Acquire,
            )
        }
    }

    #[inline]
    fn size(&self) -> usize {
        let ptr = self.buffer.raw_ptr();
        let mut head_before = unsafe { load_i64(ptr, self.head_position_index, Ordering::Acquire) };
        loop {
            let tail = unsafe { load_i64(ptr, self.tail_position_index, Ordering::Acquire) };
            let head_after = unsafe { load_i64(ptr, self.head_position_index, Ordering::Acquire) };
            if head_before == head_after {
                return (tail.wrapping_sub(head_after).max(0) as usize).min(self.capacity);
            }
            head_before = head_after;
        }
    }
}

/// Single-producer single-consumer off-heap ring buffer, byte-for-byte wire-compatible with
/// `org.agrona.concurrent.ringbuffer.OneToOneRingBuffer`.
///
/// # Example
/// ```
/// use agrona::buffer::{AtomicAlignedBuffer, DirectBuffer};
/// use agrona::concurrent::ringbuffer::{OneToOneRingBuffer, RingBuffer, RingBufferDescriptor};
///
/// let rb = OneToOneRingBuffer::new(AtomicAlignedBuffer::new(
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
    core: RingBufferCore<B, false>,
    producer_active: CachePadded<AtomicBool>,
}

impl<B: AtomicBuffer> OneToOneRingBuffer<B> {
    pub const MIN_CAPACITY: usize = RecordDescriptor::HEADER_LENGTH * 2; // 16

    pub fn new(buffer: B) -> Result<Self, AgronaError> {
        Ok(Self {
            core: RingBufferCore::new(buffer, Self::MIN_CAPACITY)?,
            producer_active: CachePadded::new(AtomicBool::new(false)),
        })
    }

    #[inline]
    pub fn buffer(&self) -> &B {
        &self.core.buffer
    }

    /// Returns a raw [`UnsafeBuffer`] view over the data region `[0..capacity)`.
    ///
    /// # Safety
    /// Callers must only perform atomic operations on the view and ensure it does not outlive
    /// `self` or its backing allocation.
    #[inline]
    pub unsafe fn raw_buffer(&self) -> UnsafeBuffer {
        self.core.view()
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
                unsafe { self.core.view() },
                idx as usize,
                length,
            )))
        }
    }

    #[inline]
    fn claim_capacity(&self, record_length: usize) -> isize {
        let mask = self.core.capacity - 1;
        let aligned_record_length =
            BitUtil::align_usize(record_length, RecordDescriptor::ALIGNMENT);
        let required_capacity = aligned_record_length + RecordDescriptor::HEADER_LENGTH;
        // SAFETY: `OneToOneRingBuffer::new` verified 8-byte alignment and capacity >= MIN_CAPACITY + TRAILER_LENGTH.
        let ptr = self.core.buffer.raw_ptr();

        let mut head =
            unsafe { load_i64(ptr, self.core.head_cache_position_index, Ordering::Relaxed) };
        let tail = unsafe { load_i64(ptr, self.core.tail_position_index, Ordering::Relaxed) };
        let available_capacity = (self.core.capacity as i64).wrapping_sub(tail.wrapping_sub(head));

        if (required_capacity as i64) > available_capacity {
            head = unsafe { load_i64(ptr, self.core.head_position_index, Ordering::Acquire) };
            if (required_capacity as i64)
                > (self.core.capacity as i64).wrapping_sub(tail.wrapping_sub(head))
            {
                return INSUFFICIENT_CAPACITY;
            }
            unsafe {
                store_i64(
                    ptr,
                    self.core.head_cache_position_index,
                    head,
                    Ordering::Relaxed,
                )
            };
        }

        let record_index = (tail as usize) & mask;
        if (record_index & (RecordDescriptor::ALIGNMENT - 1)) != 0 {
            return INSUFFICIENT_CAPACITY;
        }
        let to_buffer_end_length = self.core.capacity - record_index;
        let mut write_index = record_index as isize;
        let mut next_tail = tail.wrapping_add(aligned_record_length as i64);
        let mut padding = 0usize;

        if aligned_record_length == to_buffer_end_length {
            unsafe {
                store_i64(
                    ptr,
                    self.core.tail_position_index,
                    next_tail,
                    Ordering::Release,
                );
                // Pre-zero offset 0 so wrapped consumer sees 0 before any next claim.
                store_i64(ptr, 0, 0, Ordering::Relaxed);
            }
            return record_index as isize;
        } else if required_capacity > to_buffer_end_length {
            write_index = 0;
            let mut head_index = (head as usize) & mask;
            if required_capacity > head_index {
                head = unsafe { load_i64(ptr, self.core.head_position_index, Ordering::Acquire) };
                head_index = (head as usize) & mask;
                if required_capacity > head_index {
                    write_index = INSUFFICIENT_CAPACITY;
                    next_tail = tail;
                }
                unsafe {
                    store_i64(
                        ptr,
                        self.core.head_cache_position_index,
                        head,
                        Ordering::Relaxed,
                    )
                };
            }
            padding = to_buffer_end_length;
            next_tail = next_tail.wrapping_add(padding as i64);
        }

        unsafe {
            store_i64(
                ptr,
                self.core.tail_position_index,
                next_tail,
                Ordering::Release,
            )
        };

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
}

impl<B: AtomicBuffer> RingBuffer for OneToOneRingBuffer<B> {
    #[inline]
    fn capacity(&self) -> usize {
        self.core.capacity
    }

    #[inline]
    fn max_msg_length(&self) -> usize {
        self.core.max_msg_length
    }

    fn write(&self, msg_type_id: i32, src: &[u8]) -> Result<bool, AgronaError> {
        let _producer = ActiveGuard::acquire(&self.producer_active.0, "producer");
        RecordDescriptor::check_type_id(msg_type_id)?;
        let length = src.len();
        self.core.check_msg_length(length)?;

        let record_length = RecordDescriptor::HEADER_LENGTH + length;
        let record_index = self.claim_capacity(record_length);
        if record_index == INSUFFICIENT_CAPACITY {
            return Ok(false);
        }
        self.core
            .write_claimed_payload(record_index as usize, msg_type_id, src);
        Ok(true)
    }

    fn try_claim(&self, msg_type_id: i32, length: usize) -> Result<isize, AgronaError> {
        let _producer = ActiveGuard::acquire(&self.producer_active.0, "producer");
        RecordDescriptor::check_type_id(msg_type_id)?;
        self.core.check_msg_length(length)?;

        let record_length = RecordDescriptor::HEADER_LENGTH + length;
        let record_index = self.claim_capacity(record_length);
        if record_index == INSUFFICIENT_CAPACITY {
            return Ok(INSUFFICIENT_CAPACITY);
        }
        Ok(self
            .core
            .claim_header(record_index as usize, msg_type_id, length))
    }

    fn commit(&self, index: usize) -> Result<(), AgronaError> {
        let _producer = ActiveGuard::acquire(&self.producer_active.0, "producer");
        self.core.finalize_record(index, false)
    }

    fn abort(&self, index: usize) -> Result<(), AgronaError> {
        let _producer = ActiveGuard::acquire(&self.producer_active.0, "producer");
        self.core.finalize_record(index, true)
    }

    fn read<H: MessageHandler>(&self, handler: &mut H, message_count_limit: usize) -> usize {
        self.core.read(handler, message_count_limit)
    }

    fn controlled_read<H: ControlledMessageHandler>(
        &self,
        handler: &mut H,
        message_count_limit: usize,
    ) -> usize {
        self.core.controlled_read(handler, message_count_limit)
    }

    #[inline]
    fn unblock(&self) -> bool {
        false
    }

    #[inline]
    fn next_correlation_id(&self) -> i64 {
        self.core.next_correlation_id()
    }

    #[inline]
    fn set_consumer_heartbeat_time(&self, time: i64) {
        self.core.set_consumer_heartbeat_time(time)
    }

    #[inline]
    fn consumer_heartbeat_time(&self) -> i64 {
        self.core.consumer_heartbeat_time()
    }

    #[inline]
    fn producer_position(&self) -> i64 {
        self.core.producer_position()
    }

    #[inline]
    fn consumer_position(&self) -> i64 {
        self.core.consumer_position()
    }

    #[inline]
    fn size(&self) -> usize {
        self.core.size()
    }
}

/// Multi-producer single-consumer off-heap ring buffer, byte-for-byte wire-compatible with
/// `org.agrona.concurrent.ringbuffer.ManyToOneRingBuffer`.
pub struct ManyToOneRingBuffer<B: AtomicBuffer = UnsafeBuffer> {
    core: RingBufferCore<B, true>,
}

impl<B: AtomicBuffer> ManyToOneRingBuffer<B> {
    pub const MIN_CAPACITY: usize = RecordDescriptor::HEADER_LENGTH; // 8

    pub fn new(buffer: B) -> Result<Self, AgronaError> {
        Ok(Self {
            core: RingBufferCore::new(buffer, Self::MIN_CAPACITY)?,
        })
    }

    #[inline]
    pub fn buffer(&self) -> &B {
        &self.core.buffer
    }

    /// Returns a raw [`UnsafeBuffer`] view over the data region `[0..capacity)`.
    ///
    /// # Safety
    /// Callers must only perform atomic operations on the view and ensure it does not outlive
    /// `self` or its backing allocation.
    #[inline]
    pub unsafe fn raw_buffer(&self) -> UnsafeBuffer {
        self.core.view()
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
                unsafe { self.core.view() },
                idx as usize,
                length,
            )))
        }
    }

    #[inline]
    fn claim_capacity(&self, record_length: usize) -> isize {
        let mask = self.core.capacity - 1;
        let required_capacity = BitUtil::align_usize(record_length, RecordDescriptor::ALIGNMENT);
        let ptr = self.core.buffer.raw_ptr();

        let mut head =
            unsafe { load_i64(ptr, self.core.head_cache_position_index, Ordering::Acquire) };
        let mut tail = unsafe { load_i64(ptr, self.core.tail_position_index, Ordering::Acquire) };

        let mut padding;
        let mut tail_index;

        let write_index = loop {
            let available_capacity =
                (self.core.capacity as i64).wrapping_sub(tail.wrapping_sub(head));
            if (required_capacity as i64) > available_capacity {
                head = unsafe { load_i64(ptr, self.core.head_position_index, Ordering::Acquire) };
                if (required_capacity as i64)
                    > (self.core.capacity as i64).wrapping_sub(tail.wrapping_sub(head))
                {
                    return INSUFFICIENT_CAPACITY;
                }
                unsafe {
                    store_i64(
                        ptr,
                        self.core.head_cache_position_index,
                        head,
                        Ordering::Release,
                    )
                };
            }

            let candidate_write_index = (tail as usize) & mask;
            if (candidate_write_index & (RecordDescriptor::ALIGNMENT - 1)) != 0 {
                return INSUFFICIENT_CAPACITY;
            }
            tail_index = candidate_write_index;
            let to_buffer_end_length = self.core.capacity - tail_index;
            let mut new_tail = tail.wrapping_add(required_capacity as i64);
            padding = 0;

            let planned_write_index = if required_capacity > to_buffer_end_length {
                let mut head_index = (head as usize) & mask;
                let mut out_index = 0isize;
                if required_capacity > head_index {
                    head =
                        unsafe { load_i64(ptr, self.core.head_position_index, Ordering::Acquire) };
                    head_index = (head as usize) & mask;
                    if required_capacity > head_index {
                        out_index = INSUFFICIENT_CAPACITY;
                        new_tail = tail;
                    }
                    unsafe {
                        store_i64(
                            ptr,
                            self.core.head_cache_position_index,
                            head,
                            Ordering::Release,
                        );
                    }
                }
                padding = to_buffer_end_length;
                new_tail = new_tail.wrapping_add(padding as i64);
                out_index
            } else {
                candidate_write_index as isize
            };

            let witness =
                unsafe { cas_i64_acqrel(ptr, self.core.tail_position_index, tail, new_tail) };
            if witness == tail {
                break planned_write_index;
            }
            tail = witness;
        };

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

    fn scan_back_to_confirm_still_zeroed(&self, from_index: usize, limit_index: usize) -> bool {
        let ptr = self.core.buffer.raw_ptr();
        let mut i = from_index;
        loop {
            i -= RecordDescriptor::ALIGNMENT;
            if unsafe { load_i32(ptr, RecordDescriptor::length_offset(i), Ordering::Acquire) } != 0
            {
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
        self.core.capacity
    }

    #[inline]
    fn max_msg_length(&self) -> usize {
        self.core.max_msg_length
    }

    fn write(&self, msg_type_id: i32, src: &[u8]) -> Result<bool, AgronaError> {
        RecordDescriptor::check_type_id(msg_type_id)?;
        let length = src.len();
        self.core.check_msg_length(length)?;

        let record_length = RecordDescriptor::HEADER_LENGTH + length;
        let record_index = self.claim_capacity(record_length);
        if record_index == INSUFFICIENT_CAPACITY {
            return Ok(false);
        }
        self.core
            .write_claimed_payload(record_index as usize, msg_type_id, src);
        Ok(true)
    }

    fn try_claim(&self, msg_type_id: i32, length: usize) -> Result<isize, AgronaError> {
        RecordDescriptor::check_type_id(msg_type_id)?;
        self.core.check_msg_length(length)?;

        let record_length = RecordDescriptor::HEADER_LENGTH + length;
        let record_index = self.claim_capacity(record_length);
        if record_index == INSUFFICIENT_CAPACITY {
            return Ok(INSUFFICIENT_CAPACITY);
        }
        Ok(self
            .core
            .claim_header(record_index as usize, msg_type_id, length))
    }

    fn commit(&self, index: usize) -> Result<(), AgronaError> {
        self.core.finalize_record(index, false)
    }

    fn abort(&self, index: usize) -> Result<(), AgronaError> {
        self.core.finalize_record(index, true)
    }

    fn read<H: MessageHandler>(&self, handler: &mut H, message_count_limit: usize) -> usize {
        self.core.read(handler, message_count_limit)
    }

    fn controlled_read<H: ControlledMessageHandler>(
        &self,
        handler: &mut H,
        message_count_limit: usize,
    ) -> usize {
        self.core.controlled_read(handler, message_count_limit)
    }

    fn unblock(&self) -> bool {
        let ptr = self.core.buffer.raw_ptr();
        let head = unsafe { load_i64(ptr, self.core.head_position_index, Ordering::Acquire) };
        let tail = unsafe { load_i64(ptr, self.core.tail_position_index, Ordering::Acquire) };
        if head == tail {
            return false;
        }

        let mask = self.core.capacity - 1;
        let consumer_index = (head as usize) & mask;
        let producer_index = (tail as usize) & mask;
        if (consumer_index & (RecordDescriptor::ALIGNMENT - 1)) != 0
            || (producer_index & (RecordDescriptor::ALIGNMENT - 1)) != 0
        {
            return false;
        }

        let length = unsafe {
            load_i32(
                ptr,
                RecordDescriptor::length_offset(consumer_index),
                Ordering::Acquire,
            )
        };
        if length < 0 {
            let Some(pos_len) = length.checked_neg() else {
                return false;
            };
            let pos_len_usize = pos_len as usize;
            if pos_len_usize < RecordDescriptor::HEADER_LENGTH
                || pos_len_usize > self.core.capacity - consumer_index
            {
                return false;
            }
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
                    pos_len,
                    Ordering::Release,
                );
            }
            return true;
        }

        if length == 0 {
            let limit = if producer_index > consumer_index {
                producer_index
            } else {
                self.core.capacity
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
        self.core.next_correlation_id()
    }

    #[inline]
    fn set_consumer_heartbeat_time(&self, time: i64) {
        self.core.set_consumer_heartbeat_time(time)
    }

    #[inline]
    fn consumer_heartbeat_time(&self) -> i64 {
        self.core.consumer_heartbeat_time()
    }

    #[inline]
    fn producer_position(&self) -> i64 {
        self.core.producer_position()
    }

    #[inline]
    fn consumer_position(&self) -> i64 {
        self.core.consumer_position()
    }

    #[inline]
    fn size(&self) -> usize {
        self.core.size()
    }
}
