#![cfg_attr(not(feature = "std"), no_std)]

//! High-performance primitives, buffers, collections, and off-heap IPC data structures
//! ported from Real Logic Agrona (`2.8.0-SNAPSHOT`).
//!
//! # Architecture
//! - [`buffer`]: `DirectBuffer`, `MutableDirectBuffer`, `AtomicBuffer`, [`AlignedBuffer`],
//!   [`UnsafeBuffer`], [`ExpandableArrayBuffer`], [`ExpandableDirectByteBuffer`], and
//!   [`ExpandableRingBuffer`].
//! - [`collections`]: Open-addressing primitive/object hash maps, counter maps, hash sets,
//!   set-associative caches, LRU caches, primitive lists, and circular queues.
//! - [`concurrent`]: Lock-free SPSC/MPSC/MPMC queues, off-heap IPC [`concurrent::ringbuffer`],
//!   [`concurrent::broadcast`], [`concurrent::errors`], [`concurrent::status`], clocks, idle
//!   strategies, agents, [`concurrent::SnowflakeIdGenerator`], and [`concurrent::ShutdownSignalBarrier`].
//! - [`checksum`]: Hardware-accelerated (`aarch64` CRC / `x86_64` SSE4.2) and slicing-by-8
//!   software [`Crc32`] and [`Crc32c`].
//! - [`deadline_timer_wheel`], [`mark_file`], [`io_util`], [`system_util`], [`io`], [`sbe`].
//!
//! # Quickstart
//! ```
//! # #[cfg(feature = "alloc")]
//! # fn main() {
//! use agrona::buffer::{AtomicAlignedBuffer, DirectBuffer};
//! use agrona::concurrent::ringbuffer::{OneToOneRingBuffer, RingBuffer, RingBufferDescriptor};
//!
//! let buf = AtomicAlignedBuffer::new(1024 + RingBufferDescriptor::TRAILER_LENGTH);
//! let rb = OneToOneRingBuffer::new(buf).unwrap();
//! assert!(rb.write(1, b"hello agrona").unwrap());
//!
//! let mut received = Vec::new();
//! let count = rb.read_fn(|msg_type, buffer, offset, len| {
//!     received.push((msg_type, buffer.as_slice()[offset..offset + len].to_vec()));
//! }, 1);
//! assert_eq!(count, 1);
//! assert_eq!(received, vec![(1, b"hello agrona".to_vec())]);
//! # }
//! # #[cfg(not(feature = "alloc"))]
//! # fn main() {}
//! ```

#[cfg(feature = "alloc")]
extern crate alloc;

#[cfg(feature = "alloc")]
pub mod ascii_encoding;
#[cfg(feature = "alloc")]
pub mod bit_util;
#[cfg(feature = "alloc")]
pub mod buffer;
pub mod checksum;
#[cfg(feature = "alloc")]
pub mod collections;
pub mod concurrent;
#[cfg(feature = "std")]
pub mod console;
#[cfg(feature = "alloc")]
pub mod deadline_timer_wheel;
#[cfg(feature = "alloc")]
pub mod error;
#[cfg(feature = "std")]
pub mod generation;
pub mod hints;
#[cfg(feature = "std")]
pub mod io;
#[cfg(feature = "std")]
pub mod io_util;
pub mod managed_resource;
#[cfg(feature = "std")]
pub mod mark_file;
#[cfg(feature = "alloc")]
pub mod sbe;
pub mod semantic_version;
#[cfg(feature = "alloc")]
pub mod strings;
#[cfg(feature = "std")]
pub(crate) mod sys;
#[cfg(feature = "std")]
pub mod system_util;
#[cfg(feature = "alloc")]
pub mod verify;

#[cfg(feature = "alloc")]
pub use ascii_encoding::AsciiEncoding;
#[cfg(feature = "alloc")]
pub use bit_util::BitUtil;
#[cfg(feature = "alloc")]
pub use buffer::{
    AlignedBuffer, AsciiSequenceView, AtomicAlignedBuffer, AtomicBuffer, BufferSlice, ByteOrder,
    DirectBuffer, ExpandableArrayBuffer, ExpandableDirectByteBuffer, ExpandableRingBuffer,
    MutableDirectBuffer, PrintBufferUtil, UnsafeBuffer, UnsafeBufferMut, UnsafeBufferRef,
};
pub use checksum::{Checksum, Crc32, Crc32c};
#[cfg(feature = "std")]
pub use console::ContinueBarrier;
#[cfg(feature = "alloc")]
pub use deadline_timer_wheel::{DeadlineTimerWheel, TimeUnit};
#[cfg(feature = "alloc")]
pub use error::{AgronaError, AsciiNumberFormatError};
#[cfg(feature = "std")]
pub use error::{
    CloseHelper, Closeable, DelegatingErrorHandler, ErrorHandler, FnErrorHandler,
    ThreadAffinityError,
};
pub use hints::ThreadHints;
#[cfg(feature = "std")]
pub use io::{
    DirectBufferDataInput, DirectBufferInputStream, DirectBufferOutputStream,
    ExpandableDirectBufferOutputStream,
};
#[cfg(feature = "std")]
pub use io_util::{IoUtil, MapMode, MappedFile, MemoryAdvice};
pub use managed_resource::ManagedResource;
#[cfg(feature = "std")]
pub use mark_file::MarkFile;
pub use semantic_version::SemanticVersion;
#[cfg(feature = "alloc")]
pub use strings::Strings;
#[cfg(feature = "std")]
pub use system_util::{PropertyAction, SystemUtil};
#[cfg(feature = "alloc")]
pub use verify::Verify;

#[cfg(all(test, feature = "alloc"))]
mod phase1_tests {
    use super::*;
    use alloc::{vec, vec::Vec};

    #[test]
    fn test_bit_util() {
        assert_eq!(BitUtil::find_next_positive_power_of_two_i32(0), 1);
        assert_eq!(BitUtil::find_next_positive_power_of_two_i32(1), 1);
        assert_eq!(BitUtil::find_next_positive_power_of_two_i32(3), 4);
        assert_eq!(
            BitUtil::find_next_positive_power_of_two_i32(1 << 30),
            1 << 30
        );
        assert_eq!(
            BitUtil::find_next_positive_power_of_two_i32((1 << 30) + 1),
            i32::MIN
        );
        assert_eq!(BitUtil::align_usize(13, 8), 16);
        assert!(BitUtil::is_power_of_two_usize(64));
        assert!(!BitUtil::is_power_of_two_usize(0));
        assert_eq!(BitUtil::to_hex(&[0x0A, 0xFF]), "0aff");
        assert_eq!(BitUtil::from_hex("0aFF").unwrap(), vec![0x0A, 0xFF]);
    }

    #[test]
    fn test_semantic_version() {
        assert!(SemanticVersion::compose(0, 0, 0).is_err());
        let v = SemanticVersion::compose(2, 8, 1).unwrap();
        assert_eq!(SemanticVersion::major(v), 2);
        assert_eq!(SemanticVersion::minor(v), 8);
        assert_eq!(SemanticVersion::patch(v), 1);
        assert_eq!(SemanticVersion::format(v), "2.8.1");
    }

    #[test]
    fn test_ascii_encoding_and_swar() {
        assert_eq!(AsciiEncoding::digit_count_u32(0), 1);
        assert_eq!(AsciiEncoding::digit_count_u32(9), 1);
        assert_eq!(AsciiEncoding::digit_count_u32(10), 2);
        assert_eq!(AsciiEncoding::digit_count_i32(i32::MAX), 10);
        assert_eq!(AsciiEncoding::digit_count_i64(i64::MAX), 19);
        assert_eq!(AsciiEncoding::digit_count_u64(u64::MAX), 20);

        assert_eq!(
            AsciiEncoding::parse_int_ascii(b"-2147483648").unwrap(),
            i32::MIN
        );
        assert_eq!(
            AsciiEncoding::parse_int_ascii(b"2147483647").unwrap(),
            i32::MAX
        );
        assert_eq!(
            AsciiEncoding::parse_int_ascii(b"000000000000042").unwrap(),
            42
        );
        assert!(AsciiEncoding::parse_int_ascii(b"00000000002147483648").is_err());
        assert_eq!(
            AsciiEncoding::parse_long_ascii(b"-9223372036854775808").unwrap(),
            i64::MIN
        );
        assert_eq!(
            AsciiEncoding::parse_long_ascii(b"9223372036854775807").unwrap(),
            i64::MAX
        );
        assert_eq!(
            AsciiEncoding::parse_long_ascii(b"0000000000000000000012345").unwrap(),
            12345
        );

        let mut buf = [0u8; 32];
        let n = AsciiEncoding::write_int_ascii(&mut buf, i32::MIN);
        assert_eq!(&buf[..n], b"-2147483648");
        let n = AsciiEncoding::write_long_ascii(&mut buf, i64::MIN);
        assert_eq!(&buf[..n], b"-9223372036854775808");
    }

    #[test]
    fn test_crc32_and_crc32c() {
        assert_eq!(Crc32::crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(Crc32c::crc32c(b"123456789"), 0xE306_9283);

        let data: Vec<u8> = (0..265).map(|i| (i * 31 + 7) as u8).collect();
        for offset in 0..8 {
            for len in 0..=257 {
                let slice = &data[offset..offset + len];
                assert_eq!(Crc32::crc32(slice), Crc32::compute_sw(slice));
                assert_eq!(Crc32c::crc32c(slice), Crc32c::compute_sw(slice));
            }
        }
    }
}
