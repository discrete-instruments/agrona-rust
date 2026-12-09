use alloc::format;

use crate::buffer::{AtomicBuffer, DirectBuffer, MutableDirectBuffer};
use crate::error::AgronaError;

/// Bounds-checked sub-region view retaining ownership (e.g. `Arc<MappedFile>` or
/// `Arc<AlignedBuffer>`) of the backing buffer without lifetime parameters.
///
/// Useful for partitioning a single memory-mapped IPC region (`cnc.dat`, `LogBuffer`)
/// into independent [`AtomicBuffer`] handles with zero `unsafe` in application code.
///
/// # Example
/// ```
/// use std::sync::Arc;
/// use agrona::buffer::{AlignedBuffer, BufferSlice, DirectBuffer};
/// use agrona::concurrent::broadcast::{
///     BroadcastBufferDescriptor, BroadcastReceiver, BroadcastTransmitter, CopyBroadcastReceiver,
/// };
/// use agrona::concurrent::ringbuffer::{OneToOneRingBuffer, RingBuffer, RingBufferDescriptor};
///
/// let ring_size = 1024 + RingBufferDescriptor::TRAILER_LENGTH;
/// let bcast_size = 1024 + BroadcastBufferDescriptor::TRAILER_LENGTH;
/// let region = Arc::new(AlignedBuffer::new(ring_size + bcast_size));
///
/// let ring_slice = BufferSlice::new(Arc::clone(&region), 0, ring_size).unwrap();
/// let bcast_slice = BufferSlice::new(region, ring_size, bcast_size).unwrap();
///
/// let rb = OneToOneRingBuffer::new(ring_slice).unwrap();
/// assert!(rb.write(1, b"ring").unwrap());
///
/// let mut tx = BroadcastTransmitter::new(bcast_slice.clone()).unwrap();
/// let mut rx = CopyBroadcastReceiver::new(BroadcastReceiver::new(bcast_slice).unwrap());
/// tx.transmit(2, b"bcast").unwrap();
/// assert_eq!(rx.receive_fn(|ty, b, o, l| {
///     assert_eq!(ty, 2);
///     assert_eq!(&b.as_slice()[o..o + l], b"bcast");
/// }).unwrap(), 1);
/// ```
#[derive(Debug, Clone, Copy)]
pub struct BufferSlice<B> {
    inner: B,
    offset: usize,
    length: usize,
}

impl<B: DirectBuffer> BufferSlice<B> {
    /// Creates a bounded slice covering `[offset .. offset + length)` within `inner`.
    pub fn new(inner: B, offset: usize, length: usize) -> Result<Self, AgronaError> {
        let cap = inner.capacity();
        if offset.checked_add(length).map_or(true, |end| end > cap) {
            return Err(AgronaError::OutOfBounds(format!(
                "BufferSlice offset={offset}, length={length} out of bounds for capacity={cap}"
            )));
        }
        Ok(Self {
            inner,
            offset,
            length,
        })
    }

    /// Creates a slice spanning the full capacity of `inner`.
    #[inline]
    pub fn full(inner: B) -> Self {
        let length = inner.capacity();
        Self {
            inner,
            offset: 0,
            length,
        }
    }

    /// Sub-slices relative to `self`, keeping a flat offset into the underlying `B`.
    pub fn slice(&self, rel_offset: usize, length: usize) -> Result<Self, AgronaError>
    where
        B: Clone,
    {
        if rel_offset
            .checked_add(length)
            .map_or(true, |end| end > self.length)
        {
            return Err(AgronaError::OutOfBounds(format!(
                "BufferSlice sub-slice rel_offset={rel_offset}, length={length} out of bounds for slice length={}",
                self.length
            )));
        }
        Ok(Self {
            inner: self.inner.clone(),
            offset: self.offset + rel_offset,
            length,
        })
    }

    #[inline]
    pub fn inner(&self) -> &B {
        &self.inner
    }

    #[inline]
    pub fn into_inner(self) -> B {
        self.inner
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
}

impl<B: DirectBuffer> DirectBuffer for BufferSlice<B> {
    #[inline]
    fn capacity(&self) -> usize {
        self.length
    }

    #[inline]
    fn as_ptr(&self) -> *const u8 {
        // SAFETY: `self.offset <= self.inner.capacity()` verified on construction.
        unsafe { self.inner.as_ptr().add(self.offset) }
    }
}

impl<B: MutableDirectBuffer> MutableDirectBuffer for BufferSlice<B> {
    #[inline]
    fn as_mut_ptr(&mut self) -> *mut u8 {
        // SAFETY: `self.offset <= self.inner.capacity()` verified on construction.
        unsafe { self.inner.as_mut_ptr().add(self.offset) }
    }
}

impl<B: AtomicBuffer> AtomicBuffer for BufferSlice<B> {
    #[inline]
    fn raw_ptr(&self) -> *mut u8 {
        // SAFETY: `self.offset <= self.inner.capacity()` verified on construction.
        unsafe { self.inner.raw_ptr().add(self.offset) }
    }

    #[inline(always)]
    fn assert_writable(&self) {
        self.inner.assert_writable();
    }
}
