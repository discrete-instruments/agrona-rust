use alloc::format;

use crate::bit_util::{BitUtil, SIZE_OF_INT, SIZE_OF_LONG};
use crate::buffer::{AlignedBuffer, DirectBuffer, MutableDirectBuffer, UnsafeBuffer};
use crate::error::AgronaError;

const MESSAGE_LENGTH_OFFSET: usize = 0;
const MESSAGE_TYPE_OFFSET: usize = SIZE_OF_INT;
const MESSAGE_TYPE_PADDING: i32 = 0;
const MESSAGE_TYPE_DATA: i32 = 1;

/// Ring buffer that expands up to `max_capacity` as required, matching
/// `org.agrona.ExpandableRingBuffer` (including commit #422 empty-wrap semantics).
#[derive(Debug)]
pub struct ExpandableRingBuffer {
    max_capacity: usize,
    capacity: usize,
    mask: usize,
    head: u64,
    tail: u64,
    buffer: AlignedBuffer,
}

impl ExpandableRingBuffer {
    pub const MAX_CAPACITY: usize = 1 << 30;
    pub const HEADER_ALIGNMENT: usize = SIZE_OF_LONG;
    pub const HEADER_LENGTH: usize = SIZE_OF_INT + SIZE_OF_INT;

    pub fn new() -> Self {
        Self::with_capacity(0, Self::MAX_CAPACITY).expect("valid default capacities")
    }

    pub fn with_capacity(
        initial_capacity: usize,
        max_capacity: usize,
    ) -> Result<Self, AgronaError> {
        if max_capacity == 0
            || max_capacity > Self::MAX_CAPACITY
            || !BitUtil::is_power_of_two_usize(max_capacity)
        {
            return Err(AgronaError::InvalidArgument(format!(
                "invalid max_capacity={max_capacity}"
            )));
        }

        let capacity = if initial_capacity == 0 {
            0
        } else {
            let cap = BitUtil::find_next_positive_power_of_two_usize(initial_capacity).ok_or_else(
                || {
                    AgronaError::InvalidArgument(format!(
                        "initial_capacity={initial_capacity} overflows power of two"
                    ))
                },
            )?;
            if cap > max_capacity {
                return Err(AgronaError::InvalidArgument(format!(
                    "initial_capacity={initial_capacity} exceeds max_capacity={max_capacity}"
                )));
            }
            cap
        };

        let mask = capacity.saturating_sub(1);
        let buffer = AlignedBuffer::new(capacity);

        Ok(Self {
            max_capacity,
            capacity,
            mask,
            head: 0,
            tail: 0,
            buffer,
        })
    }

    #[inline]
    pub fn max_capacity(&self) -> usize {
        self.max_capacity
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    #[inline]
    pub fn size(&self) -> usize {
        (self.tail - self.head) as usize
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.head == self.tail
    }

    #[inline]
    pub fn buffer(&self) -> &AlignedBuffer {
        &self.buffer
    }

    /// Resets the ring buffer to empty, resizing if `required_capacity` selects a different
    /// power-of-two capacity.
    pub fn reset(&mut self, required_capacity: usize) -> Result<(), AgronaError> {
        let new_capacity =
            BitUtil::find_next_positive_power_of_two_usize(required_capacity).ok_or_else(|| {
                AgronaError::InvalidArgument(format!(
                    "required_capacity={required_capacity} overflows"
                ))
            })?;
        if new_capacity > self.max_capacity {
            return Err(AgronaError::InvalidArgument(format!(
                "invalid required_capacity={required_capacity} > max_capacity={}",
                self.max_capacity
            )));
        }

        if new_capacity != self.capacity {
            self.capacity = new_capacity;
            self.mask = new_capacity - 1;
            self.buffer = AlignedBuffer::new(new_capacity);
        }

        self.head = 0;
        self.tail = 0;
        Ok(())
    }

    /// Appends a slice `src` to the ring buffer, growing if needed up to `max_capacity`.
    pub fn append_slice(&mut self, src: &[u8]) -> bool {
        let src_length = src.len();
        let record_length = Self::HEADER_LENGTH.checked_add(src_length);
        let Some(record_len) = record_length else {
            return false;
        };
        let aligned_length = BitUtil::align_usize(record_len, Self::HEADER_ALIGNMENT);
        let total_remaining = self.capacity - self.size();

        let head_offset = (self.head as usize) & self.mask;
        let tail_offset = (self.tail as usize) & self.mask;

        if aligned_length > total_remaining {
            if !self.resize(aligned_length) {
                return false;
            }
        } else if tail_offset >= head_offset {
            let to_end_remaining = self.capacity - tail_offset;
            if aligned_length > to_end_remaining {
                if self.head == self.tail {
                    // Commit #422: start at offset 0 of an empty buffer rather than expanding.
                    self.head += to_end_remaining as u64;
                    self.tail = self.head;
                } else if aligned_length <= (total_remaining - to_end_remaining) {
                    self.buffer.put_i32(
                        tail_offset + MESSAGE_LENGTH_OFFSET,
                        to_end_remaining as i32,
                    );
                    self.buffer
                        .put_i32(tail_offset + MESSAGE_TYPE_OFFSET, MESSAGE_TYPE_PADDING);
                    self.tail += to_end_remaining as u64;
                } else if !self.resize(aligned_length) {
                    return false;
                }
            }
        }

        let new_remaining = self.capacity - self.size();
        if aligned_length > new_remaining {
            return false;
        }

        let offset = (self.tail as usize) & self.mask;
        self.buffer
            .put_i32(offset + MESSAGE_LENGTH_OFFSET, record_len as i32);
        self.buffer
            .put_i32(offset + MESSAGE_TYPE_OFFSET, MESSAGE_TYPE_DATA);
        self.buffer.put_bytes(offset + Self::HEADER_LENGTH, src);
        self.tail += aligned_length as u64;

        true
    }

    /// Appends `src_length` bytes from `src_buffer[src_offset..]` to the ring buffer.
    pub fn append(
        &mut self,
        src_buffer: &dyn DirectBuffer,
        src_offset: usize,
        src_length: usize,
    ) -> bool {
        src_buffer.bounds_check(src_offset, src_length);
        let slice = if src_length == 0 {
            &[]
        } else {
            &src_buffer.as_slice()[src_offset..src_offset + src_length]
        };
        self.append_slice(slice)
    }

    /// Iterates messages starting at `head_offset` without advancing `head`.
    ///
    /// Handler receives `(msg_slice_buffer, offset, length, next_head_offset)` and returns `true`
    /// to continue or `false` to stop.
    pub fn for_each<F>(
        &self,
        head_offset: usize,
        limit: usize,
        mut consumer: F,
    ) -> Result<usize, AgronaError>
    where
        F: FnMut(&UnsafeBuffer, usize, usize, usize) -> bool,
    {
        if head_offset > self.size() {
            return Err(AgronaError::InvalidArgument(format!(
                "head_offset={head_offset} > size={}",
                self.size()
            )));
        }
        if !BitUtil::is_aligned(head_offset, Self::HEADER_ALIGNMENT)? {
            return Err(AgronaError::InvalidArgument(format!(
                "head_offset={head_offset} must be aligned to {}",
                Self::HEADER_ALIGNMENT
            )));
        }

        let mut position = self.head + head_offset as u64;
        let mut count = 0usize;
        // SAFETY: `view` does not outlive `&self`, and reads are shared.
        let view = unsafe { self.buffer.as_unsafe_buffer() };

        while count < limit && position < self.tail {
            let offset = (position as usize) & self.mask;
            let length = self.buffer.get_i32(offset + MESSAGE_LENGTH_OFFSET) as usize;
            let message_type_id = self.buffer.get_i32(offset + MESSAGE_TYPE_OFFSET);

            let aligned_length = BitUtil::align_usize(length, Self::HEADER_ALIGNMENT);
            position += aligned_length as u64;

            if message_type_id == MESSAGE_TYPE_PADDING {
                continue;
            }

            count += 1;
            let new_head_offset = (position - self.head) as usize;
            if !consumer(
                &view,
                offset + Self::HEADER_LENGTH,
                length - Self::HEADER_LENGTH,
                new_head_offset,
            ) {
                break;
            }
        }

        Ok((position - (self.head + head_offset as u64)) as usize)
    }

    /// Consumes up to `limit` messages, advancing `head`.
    ///
    /// When `consumer` returns `false`, the rejected message remains buffered (while any prior
    /// padding frames remain consumed). If `consumer` panics, the throwing message is consumed.
    pub fn consume<F>(&mut self, limit: usize, mut consumer: F) -> usize
    where
        F: FnMut(&UnsafeBuffer, usize, usize, usize) -> bool,
    {
        struct HeadGuard<'a> {
            ring_head: &'a mut u64,
            position: u64,
        }

        impl Drop for HeadGuard<'_> {
            fn drop(&mut self) {
                *self.ring_head = self.position;
            }
        }

        let initial_head = self.head;
        let tail = self.tail;
        let mask = self.mask;
        // SAFETY: `view` does not outlive `&mut self`, and `guard` updates `self.head` on drop.
        let view = unsafe { self.buffer.as_unsafe_buffer() };

        let mut guard = HeadGuard {
            ring_head: &mut self.head,
            position: initial_head,
        };

        let mut count = 0usize;
        while count < limit && guard.position < tail {
            let offset = (guard.position as usize) & mask;
            let length = view.get_i32(offset + MESSAGE_LENGTH_OFFSET) as usize;
            let message_type_id = view.get_i32(offset + MESSAGE_TYPE_OFFSET);

            let aligned_length = BitUtil::align_usize(length, Self::HEADER_ALIGNMENT);
            guard.position += aligned_length as u64;

            if message_type_id == MESSAGE_TYPE_PADDING {
                continue;
            }

            count += 1;
            if !consumer(
                &view,
                offset + Self::HEADER_LENGTH,
                length - Self::HEADER_LENGTH,
                (guard.position - initial_head) as usize,
            ) {
                guard.position -= aligned_length as u64;
                break;
            }
        }

        let consumed = (guard.position - initial_head) as usize;
        drop(guard);
        consumed
    }

    #[cold]
    #[inline(never)]
    fn resize(&mut self, new_message_length: usize) -> bool {
        let Some(needed) = self.capacity.checked_add(new_message_length) else {
            return false;
        };
        let Some(new_capacity) = BitUtil::find_next_positive_power_of_two_usize(needed) else {
            return false;
        };
        if new_capacity < self.capacity || new_capacity > self.max_capacity {
            return false;
        }

        let mut new_buffer = AlignedBuffer::new(new_capacity);
        let remaining = self.size();
        if remaining > 0 {
            let head_offset = (self.head as usize) & self.mask;
            let tail_offset = (self.tail as usize) & self.mask;

            if head_offset < tail_offset {
                new_buffer.put_bytes(0, &self.buffer.as_slice()[head_offset..tail_offset]);
            } else {
                let to_end = self.capacity - head_offset;
                new_buffer.put_bytes(0, &self.buffer.as_slice()[head_offset..self.capacity]);
                new_buffer.put_bytes(to_end, &self.buffer.as_slice()[0..tail_offset]);
            }
        }

        self.buffer = new_buffer;
        self.capacity = new_capacity;
        self.mask = new_capacity - 1;
        self.head = 0;
        self.tail = remaining as u64;

        true
    }

    #[inline]
    pub fn head(&self) -> u64 {
        self.head
    }

    #[inline]
    pub fn tail(&self) -> u64 {
        self.tail
    }

    /// Reads up to `limit` messages starting at the current `head` without advancing `head`.
    pub fn for_each_from_head<F>(&self, limit: usize, consumer: F) -> usize
    where
        F: FnMut(&UnsafeBuffer, usize, usize, usize) -> bool,
    {
        self.for_each(0, limit, consumer).unwrap_or(0)
    }

    /// Reads up to `limit` messages starting at `head_offset` with a mutable buffer view.
    ///
    /// Returns the number of bytes scanned (including padding).
    pub fn for_each_mut<F>(
        &mut self,
        head_offset: usize,
        limit: usize,
        mut consumer: F,
    ) -> Result<usize, AgronaError>
    where
        F: FnMut(&mut UnsafeBuffer, usize, usize, usize) -> bool,
    {
        let buffered = self.size();
        if head_offset > buffered {
            return Err(AgronaError::InvalidArgument(format!(
                "head_offset={head_offset} exceeds buffered bytes={buffered}"
            )));
        }
        if !BitUtil::is_aligned(head_offset, Self::HEADER_ALIGNMENT)? {
            return Err(AgronaError::InvalidArgument(format!(
                "head_offset={head_offset} must be aligned to {}",
                Self::HEADER_ALIGNMENT
            )));
        }

        let mut position = self.head + head_offset as u64;
        let mut count = 0usize;
        // SAFETY: `view` does not outlive `&mut self`, and we hold exclusive mutable access.
        let mut view = unsafe { self.buffer.as_unsafe_buffer() };

        while count < limit && position < self.tail {
            let offset = (position as usize) & self.mask;
            let length = view.get_i32(offset + MESSAGE_LENGTH_OFFSET) as usize;
            let message_type_id = view.get_i32(offset + MESSAGE_TYPE_OFFSET);

            let aligned_length = BitUtil::align_usize(length, Self::HEADER_ALIGNMENT);
            position += aligned_length as u64;

            if message_type_id == MESSAGE_TYPE_PADDING {
                continue;
            }

            count += 1;
            let new_head_offset = (position - self.head) as usize;
            if !consumer(
                &mut view,
                offset + Self::HEADER_LENGTH,
                length - Self::HEADER_LENGTH,
                new_head_offset,
            ) {
                break;
            }
        }

        Ok((position - (self.head + head_offset as u64)) as usize)
    }
}

impl Default for ExpandableRingBuffer {
    fn default() -> Self {
        Self::new()
    }
}
