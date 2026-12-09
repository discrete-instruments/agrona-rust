use core::cmp::Ordering;
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrd};
use std::sync::Arc;

use agrona::buffer::{
    AlignedBuffer, AsciiSequenceView, AtomicAlignedBuffer, ByteOrder, DirectBuffer,
    ExpandableArrayBuffer, ExpandableDirectByteBuffer, ExpandableRingBuffer, MutableDirectBuffer,
    PrintBufferUtil, UnsafeBuffer,
};
use agrona::error::{AgronaError, CloseHelper, Closeable, FnErrorHandler};
use agrona::generation::{
    DynamicPackageOutputManager, OutputManager, PackageOutputManager, SpecialisationGenerator,
    StringWriterOutputManager, Substitution,
};
use agrona::sbe::{
    CompositeDecoderFlyweight, DecoderFlyweight, EncoderFlyweight, Flyweight,
    MessageDecoderFlyweight, MessageEncoderFlyweight, MessageFlyweight,
};
use agrona::{
    AsciiEncoding, BitUtil, Checksum, ContinueBarrier, Crc32, Crc32c, DeadlineTimerWheel,
    DirectBufferDataInput, DirectBufferInputStream, DirectBufferOutputStream,
    ExpandableDirectBufferOutputStream, IoUtil, MapMode, MarkFile, PropertyAction, SemanticVersion,
    Strings, SystemUtil, ThreadHints, TimeUnit, Verify,
};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let mut p = std::env::temp_dir();
        let id = BitUtil::generate_randomised_id() as u32;
        p.push(format!(
            "agrona_rust_test_{prefix}_{}_{}",
            std::process::id(),
            id
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = IoUtil::delete(&self.0, true);
    }
}

#[test]
fn test_bit_util_strings_verify_close_and_hints() {
    assert_eq!(
        BitUtil::find_next_positive_power_of_two_i32(i32::MIN),
        i32::MIN
    );
    assert_eq!(
        BitUtil::find_next_positive_power_of_two_i64(1 << 62),
        1 << 62
    );
    assert_eq!(
        BitUtil::find_next_positive_power_of_two_i64((1 << 62) + 1),
        i64::MIN
    );
    assert_eq!(BitUtil::align_i32(17, 16), 32);
    assert_eq!(BitUtil::align_i64(65, 64), 128);
    assert!(BitUtil::is_even_i32(4));
    assert!(!BitUtil::is_even_i64(5));
    assert_eq!(BitUtil::next(2, 3), 0);
    assert_eq!(BitUtil::previous(0, 3), 2);
    assert_eq!(BitUtil::calculate_shift_for_scale(4).unwrap(), 2);
    assert_eq!(BitUtil::calculate_shift_for_scale(8).unwrap(), 3);
    assert!(BitUtil::calculate_shift_for_scale(16).is_err());
    assert!(BitUtil::is_aligned(64, 64).unwrap());
    assert!(BitUtil::is_aligned(64, 3).is_err());
    assert_eq!(BitUtil::from_hex_bytes(b"0A1bF"), vec![0x0A, 0x1B]);

    assert!(Strings::is_empty(None));
    assert!(Strings::is_empty(Some("")));
    assert!(!Strings::is_empty(Some("x")));
    assert_eq!(Strings::parse_int_or_default(None, 99).unwrap(), 99);
    assert!(Strings::parse_int_or_default(Some(""), 99).is_err());
    assert_eq!(Strings::parse_int_or_default(Some("-12"), 99).unwrap(), -12);

    assert!(Verify::not_none(Some(&1), "x").is_ok());
    assert!(Verify::not_none::<i32>(None, "x").is_err());
    assert!(Verify::verify_none(Some(&1), "x").is_err());
    assert!(Verify::verify_none::<i32>(None, "x").is_ok());
    let mut map = HashMap::new();
    map.insert("a", 1);
    assert_eq!(*Verify::present(&map, &"a", "m").unwrap(), 1);
    assert!(Verify::present(&map, &"b", "m").is_err());

    struct DummyClose(bool, bool);
    impl Closeable for DummyClose {
        type Error = std::io::Error;
        fn close(&mut self) -> Result<(), Self::Error> {
            self.0 = true;
            if self.1 {
                Err(std::io::Error::other("close failed"))
            } else {
                Ok(())
            }
        }
    }
    let errs = Arc::new(AtomicUsize::new(0));
    let errs_c = Arc::clone(&errs);
    let handler = FnErrorHandler::new(move |_| {
        errs_c.fetch_add(1, AtomicOrd::Relaxed);
    });
    let mut c1 = DummyClose(false, true);
    let mut c2 = DummyClose(false, false);
    CloseHelper::close_all_with_handler(Some(&handler), [&mut c1, &mut c2]).unwrap();
    assert!(c1.0 && c2.0);
    assert_eq!(errs.load(AtomicOrd::Relaxed), 1);

    ThreadHints::on_spin_wait();
    assert!(ThreadHints::is_spin_wait_enabled());
}

#[test]
fn test_ascii_encoding_and_buffer_strings() {
    // Commit #416: zero-padded overflow & valid zero-padded values.
    assert_eq!(
        AsciiEncoding::parse_int_ascii(b"0000000000000000000").unwrap(),
        0
    );
    assert_eq!(
        AsciiEncoding::parse_int_ascii(b"-000000000002147483648").unwrap(),
        i32::MIN
    );
    assert!(AsciiEncoding::parse_int_ascii(b"-000000000002147483649").is_err());
    assert!(AsciiEncoding::parse_int_ascii(b"+42").is_err());
    assert!(AsciiEncoding::parse_int_ascii(b"-").is_err());
    assert_eq!(
        AsciiEncoding::parse_long_ascii(b"-0000000000000000009223372036854775808").unwrap(),
        i64::MIN
    );
    assert!(AsciiEncoding::parse_long_ascii(b"00000000000000000009223372036854775808").is_err());
    assert_eq!(
        AsciiEncoding::parse_natural_int_ascii(b"2147483647").unwrap(),
        i32::MAX
    );
    assert!(AsciiEncoding::parse_natural_int_ascii(b"-1").is_err());
    assert_eq!(
        AsciiEncoding::parse_natural_long_ascii(b"9223372036854775807").unwrap(),
        i64::MAX
    );

    let mut buf = ExpandableArrayBuffer::new();
    assert!(buf.is_expandable());
    buf.put_i16_order(0, 0x1234, ByteOrder::BigEndian);
    assert_eq!(buf.get_i16_order(0, ByteOrder::BigEndian), 0x1234);
    buf.put_i32_order(2, -123_456, ByteOrder::LittleEndian);
    assert_eq!(buf.get_i32_order(2, ByteOrder::LittleEndian), -123_456);
    buf.put_f64_order(8, 3.25, ByteOrder::BigEndian);
    assert_eq!(buf.get_f64_order(8, ByteOrder::BigEndian), 3.25);

    // Commit #411: put_natural_int_ascii_from_end.
    let start = buf.put_natural_int_ascii_from_end(98765, 30);
    assert_eq!(start, 25);
    assert_eq!(buf.get_string_without_length_ascii(25, 5), "98765");
    assert_eq!(buf.put_natural_int_ascii_from_end(0, 40), 39);
    assert_eq!(buf.get_u8(39), b'0');

    // Null string asymmetry & non-ASCII replacement.
    let n = buf.put_string_ascii_opt(50, None, ByteOrder::NATIVE);
    assert_eq!(n, 4);
    assert_eq!(buf.get_i32(50), 0);

    let n = buf.put_string_utf8_opt(60, None, ByteOrder::NATIVE);
    assert_eq!(n, 8);
    assert_eq!(buf.get_string_utf8(60).unwrap(), "null");

    let n = buf.put_string_without_length_ascii(70, "ab\u{00E9}c");
    assert_eq!(n, 4);
    assert_eq!(buf.get_string_without_length_ascii(70, 4), "ab?c");

    // Expansion past initial capacity (128).
    let long_str = "x".repeat(300);
    let written = buf.put_string_utf8(100, &long_str);
    assert_eq!(written, 304);
    assert!(buf.capacity() >= 404);
    assert_eq!(buf.get_string_utf8(100).unwrap(), long_str);

    // AsciiSequenceView
    let view = AsciiSequenceView::new(&buf, 70, 4);
    assert_eq!(view.to_string(), "ab?c");
    assert_eq!(view.sub_sequence(1, 3).to_string(), "b?");

    // Commit #408: signed byte comparison across buffer types.
    let mut a = AlignedBuffer::new(16);
    let mut b = ExpandableDirectByteBuffer::with_capacity(16);
    a.put_u8(5, 0x7F);
    b.put_u8(5, 0x80); // -128 signed < 127 signed!
    assert_eq!(a.compare_signed(&b), Ordering::Greater);
    assert_eq!(b.compare_signed(&a), Ordering::Less);
}

#[test]
fn test_expandable_ring_buffer_commit_422_and_consume_rollback() {
    // Commit #422: empty ring buffer at max_capacity with tail_offset > 0 must wrap to 0.
    let mut rb = ExpandableRingBuffer::with_capacity(1024, 1024).unwrap();
    let msg1 = vec![1u8; 504]; // 8 + 504 = 512
    assert!(rb.append_slice(&msg1));
    let mut seen = 0usize;
    let consumed = rb.consume(1, |_, _, len, _| {
        seen = len;
        true
    });
    assert_eq!((seen, consumed), (504, 512));
    assert!(rb.is_empty());

    // Now head == tail == 512; appending 600B (608B aligned > 512 remaining) must fit at offset 0!
    let msg2 = vec![2u8; 600];
    assert!(rb.append_slice(&msg2));
    assert_eq!(rb.capacity(), 1024);

    let mut read_len = 0usize;
    let mut got_byte = 0u8;
    rb.for_each(0, 10, |buf, off, len, _| {
        read_len = len;
        got_byte = buf.get_u8(off);
        true
    })
    .unwrap();
    assert_eq!((read_len, got_byte), (600, 2));

    // Verify consume rolls back rejected message while for_each does not.
    assert_eq!(rb.consume(10, |_, _, _, _| false), 0);
    assert!(!rb.is_empty());
    assert_eq!(rb.for_each(0, 10, |_, _, _, _| false).unwrap(), 608);
    assert_eq!(rb.consume(10, |_, _, _, _| true), 608);
    assert!(rb.is_empty());
}

#[test]
fn test_print_buffer_util_netty_format() {
    let mut buf = AlignedBuffer::new(18);
    for (i, b) in b"Hello, Agrona!\x00\x7fAB".iter().enumerate() {
        buf.put_u8(i, *b);
    }
    assert_eq!(PrintBufferUtil::byte_to_hex_string_padded(0x0a), "0a");
    let dump = PrintBufferUtil::pretty_hex_dump(&buf);
    assert!(dump.starts_with("         +-------------------------------------------------+"));
    assert!(dump
        .contains("|00000000| 48 65 6c 6c 6f 2c 20 41 67 72 6f 6e 61 21 00 7f |Hello, Agrona!..|"));
    assert!(dump
        .contains("|00000010| 41 42                                           |AB              |"));
}

#[test]
fn test_deadline_timer_wheel_commit_414_and_growth() {
    // Commit #414: scheduling an already-due timer inside an expired tick handler.
    let mut wheel = DeadlineTimerWheel::new(TimeUnit::Milliseconds, 0, 1, 8).unwrap();
    let t0 = wheel.schedule_timer(0);
    assert_eq!(wheel.deadline(t0), 0);

    let mut rescheduled_id = -1i64;
    let mut expired = Vec::new();
    // Advance clock to 1ms so tick 0 is expired during poll.
    let count = wheel.poll(1, 10, |w, _, _now, id| {
        expired.push(id);
        if id == t0 {
            rescheduled_id = w.schedule_timer(0);
        }
        true
    });
    assert_eq!(count, 1);
    assert_ne!(rescheduled_id, -1);
    // Rescheduled timer must expire on the VERY NEXT poll (tick 1), not after 8 ticks!
    let mut expired2 = Vec::new();
    let count2 = wheel.poll(1, 10, |_, _, _, id| {
        expired2.push(id);
        true
    });
    assert_eq!(count2, 1);
    assert_eq!(expired2, vec![rescheduled_id]);

    // Trigger spoke allocation growth (> 16 timers in same spoke) & verify ID stability.
    let mut ids = Vec::new();
    for _ in 0..20 {
        ids.push(wheel.schedule_timer(5));
    }
    assert_eq!(wheel.timer_count(), 20);
    assert!(wheel.cancel_timer(ids[19]));
    assert!(!wheel.cancel_timer(-1));
    assert_eq!(wheel.deadline(-1), DeadlineTimerWheel::NULL_DEADLINE);

    // Abort expiry (handler returning false restores timer).
    let mut abort_once = true;
    let mut total = 0usize;
    while wheel.timer_count() > 0 {
        total += wheel.poll(10, 10, |_, _, _, _| {
            if abort_once {
                abort_once = false;
                false
            } else {
                true
            }
        });
    }
    assert_eq!(total, 19);
}

#[test]
fn test_io_streams_and_data_input_commit_406() {
    let mut buf = ExpandableArrayBuffer::with_capacity(8);
    {
        let mut out = ExpandableDirectBufferOutputStream::new(&mut buf).unwrap();
        out.write_all(b"line1\r\n\x80\xff\n").unwrap();
    }
    let mut fixed = AlignedBuffer::new(16);
    {
        let mut out = DirectBufferOutputStream::new(&mut fixed);
        out.write_all(&[0, 3, b'a', b'b', b'c']).unwrap();
        assert!(out.write_all(&[0u8; 32]).is_err());
    }

    let mut din = DirectBufferDataInput::with_range(&buf, 0, 10).unwrap();
    assert_eq!(din.read_line().unwrap().unwrap(), "line1");
    // Commit #406: unsigned bytes 0x80 and 0xFF preserved without sign extension / corruption.
    let line2 = din.read_line().unwrap().unwrap();
    let chars: Vec<u32> = line2.chars().map(|c| c as u32).collect();
    assert_eq!(chars, vec![0x80, 0xFF]);
    assert_eq!(din.read_line().unwrap(), None);

    let mut din2 = DirectBufferDataInput::new(&fixed);
    assert_eq!(din2.read_utf().unwrap(), "abc");

    let mut stream = DirectBufferInputStream::with_range(&buf, 0, 5).unwrap();
    let mut read_buf = [0u8; 5];
    assert_eq!(stream.seek(SeekFrom::Start(1)).unwrap(), 1);
    assert_eq!(stream.read(&mut read_buf[..4]).unwrap(), 4);
    assert_eq!(&read_buf[..4], b"ine1");
}

#[test]
fn test_io_util_system_util_mark_file_console_generation_and_sbe() {
    let dir = TempDirGuard::new("io_sys_mf");

    // IoUtil mmap new, existing unaligned range, and NOFOLLOW_LINKS delete.
    let file_path = dir.path().join("mapped.dat");
    {
        use agrona::buffer::AtomicBuffer;
        let mapped = IoUtil::map_new_file(&file_path, 8192, true).unwrap();
        mapped.put_i64_plain(4100, 0x1122_3344_5566_7788);
        mapped.flush(true).unwrap();
    }
    {
        use agrona::buffer::AtomicBuffer;
        let sub = IoUtil::map_existing_file_range(&file_path, MapMode::ReadOnly, 4100, 8).unwrap();
        assert_eq!(sub.get_i64_plain(0), 0x1122_3344_5566_7788);
    }

    // SystemUtil size/duration & Java test properties files.
    assert_eq!(SystemUtil::parse_size("test", "4k").unwrap(), 4096);
    assert_eq!(
        SystemUtil::parse_size("test", "2M").unwrap(),
        2 * 1024 * 1024
    );
    assert_eq!(
        SystemUtil::parse_size("test", "1G").unwrap(),
        1024 * 1024 * 1024
    );
    assert!(SystemUtil::parse_size("test", "9999999999999999g").is_err());
    assert_eq!(SystemUtil::format_size(0).unwrap(), "0");
    assert_eq!(SystemUtil::format_size(4096).unwrap(), "4k");

    assert_eq!(SystemUtil::parse_duration("d", "500us").unwrap(), 500_000);
    assert_eq!(
        SystemUtil::parse_duration("d", "2s").unwrap(),
        2_000_000_000
    );
    assert_eq!(
        SystemUtil::parse_duration("d", "9223372036854775807s").unwrap(),
        i64::MAX
    );
    assert_eq!(SystemUtil::format_duration(0).unwrap(), "0ns");
    assert_eq!(SystemUtil::format_duration(3_000_000).unwrap(), "3ms");

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let res_dir = manifest_dir
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("agrona/src/test/resources");
    let mut props = HashMap::new();
    props.insert("TestFileA.foo".to_string(), "EXISTING".to_string());
    let prop_a = res_dir.join("TestFileA.properties");
    let prop_b = res_dir.join("TestFileB.properties");
    SystemUtil::load_properties_files(&[&prop_a, &prop_b], PropertyAction::Preserve, &mut props);
    assert_eq!(props.get("TestFileA.foo").unwrap(), "EXISTING");
    assert_eq!(props.get("TestFileB.foo").unwrap(), "BBB");
    SystemUtil::load_properties_file(&prop_a, PropertyAction::Replace, &mut props).unwrap();
    assert_eq!(props.get("TestFileA.foo").unwrap(), "AAA");

    // MarkFile creation, activation CAS, is_active boundary, and link file (no trailing newline).
    let mf_dir = dir.path().join("mf");
    let mut mf = MarkFile::create_or_open(
        &mf_dir,
        "node.mark",
        false,
        false,
        0,
        8,
        1024,
        1_000,
        10_000,
        |_| Ok(()),
        |_| {},
    )
    .unwrap();
    mf.signal_ready(SemanticVersion::compose(1, 0, 0).unwrap());
    mf.timestamp_release(10_000);
    assert!(MarkFile::is_active(mf.buffer(), 0, 8, 1_000, 11_000, &mut |_| Ok(())).unwrap());
    let link_dir = dir.path().join("service");
    std::fs::create_dir_all(&link_dir).unwrap();
    MarkFile::ensure_mark_file_link(&link_dir, &mf_dir.join("node.mark"), "mark.lnk").unwrap();
    let link_contents = std::fs::read_to_string(link_dir.join("mark.lnk")).unwrap();
    assert!(!link_contents.ends_with('\n'));
    assert!(link_contents.ends_with("mf"));
    mf.close();

    // ContinueBarrier.
    let barrier = ContinueBarrier::new("Proceed");
    let mut out = Vec::new();
    let mut input = std::io::Cursor::new(b"Y\n".as_slice());
    assert!(barrier.await_with(&mut input, &mut out).unwrap());
    assert_eq!(String::from_utf8_lossy(&out), "\nProceed (y/n): ");

    // Generation: StringWriterOutputManager package revert on drop + SpecialisationGenerator.
    let mut sw = StringWriterOutputManager::new();
    sw.set_package_name("org.example.base");
    sw.set_package_name("org.example.override");
    sw.with_output("Foo", |w| write!(w, "class Foo {{}}"))
        .unwrap();
    sw.with_output("Bar", |w| write!(w, "class Bar {{}}"))
        .unwrap();
    assert!(sw.get_source("org.example.override.Foo").is_some());
    assert!(sw.get_source("org.example.base.Bar").is_some());

    let gen_src = dir.path().join("gen_src");
    let gen_dst = dir.path().join("gen_dst");
    let mut pm = PackageOutputManager::new(&gen_src, "pkg").unwrap();
    pm.with_output("IntSample", |w| {
        writeln!(
            w,
            "class IntSample {{\n    int x;\n    @DoNotSub int y;\n}}"
        )
    })
    .unwrap();
    SpecialisationGenerator::specialise(
        &[Substitution::new("long", "Long", "Long")],
        "pkg",
        "IntSample",
        &gen_src,
        &gen_dst,
    )
    .unwrap();
    let specialized = std::fs::read_to_string(gen_dst.join("pkg/LongSample.java")).unwrap();
    assert!(specialized.contains("class LongSample"));
    assert!(specialized.contains("long x;"));
    assert!(specialized.contains("@DoNotSub int y;"));

    // Checksums: CRC32 + CRC32C trait & raw API.
    let raw_bytes = b"123456789";
    assert_eq!(Crc32::INSTANCE.compute(raw_bytes) as u32, 0xCBF4_3926);
    assert_eq!(Crc32c::INSTANCE.compute(raw_bytes) as u32, 0xE306_9283);
    assert_eq!(Crc32::crc32(&[]), 0);
    assert_eq!(Crc32c::crc32c(&[]), 0);

    // SBE flyweight smoke test.
    struct DummyMsg {
        buf: UnsafeBuffer,
        offset: usize,
        limit: usize,
    }
    impl Flyweight for DummyMsg {
        type Buffer = UnsafeBuffer;
        fn buffer(&self) -> &Self::Buffer {
            &self.buf
        }
        fn offset(&self) -> usize {
            self.offset
        }
        fn encoded_length(&self) -> usize {
            self.limit - self.offset
        }
        fn sbe_schema_id(&self) -> u16 {
            1
        }
        fn sbe_schema_version(&self) -> u16 {
            2
        }
    }
    impl DecoderFlyweight for DummyMsg {}
    impl EncoderFlyweight for DummyMsg {
        fn buffer_mut(&mut self) -> &mut Self::Buffer {
            &mut self.buf
        }
        fn wrap_mut(&mut self, buffer: &mut Self::Buffer, offset: usize) -> &mut Self {
            self.buf = *buffer;
            self.offset = offset;
            self
        }
    }
    impl CompositeDecoderFlyweight for DummyMsg {
        fn wrap(&mut self, buffer: &Self::Buffer, offset: usize) -> &mut Self {
            self.buf = *buffer;
            self.offset = offset;
            self
        }
    }
    impl MessageFlyweight for DummyMsg {
        fn sbe_block_length(&self) -> u16 {
            8
        }
        fn sbe_template_id(&self) -> u16 {
            10
        }
        fn sbe_semantic_type(&self) -> &str {
            "D"
        }
        fn limit(&self) -> usize {
            self.limit
        }
        fn set_limit(&mut self, limit: usize) {
            self.limit = limit;
        }
    }
    impl MessageDecoderFlyweight for DummyMsg {
        fn wrap_message(
            &mut self,
            buffer: &Self::Buffer,
            offset: usize,
            acting_block_length: u16,
            _acting_version: u16,
        ) -> &mut Self {
            self.buf = *buffer;
            self.offset = offset;
            self.limit = offset + acting_block_length as usize;
            self
        }
        fn append_to(&self, builder: &mut dyn core::fmt::Write) -> core::fmt::Result {
            write!(builder, "DummyMsg({})", self.encoded_length())
        }
    }
    impl MessageEncoderFlyweight for DummyMsg {}

    let ab = AlignedBuffer::new(16);
    // SAFETY: `ab` outlives `dm` in this test scope.
    let mut dm = DummyMsg {
        buf: unsafe { ab.as_unsafe_buffer() },
        offset: 0,
        limit: 8,
    };
    dm.wrap_message(unsafe { &ab.as_unsafe_buffer() }, 0, 8, 2);
    assert_eq!(dm.sbe_decoded_length(), None);
    let mut s = String::new();
    dm.append_to(&mut s).unwrap();
    assert_eq!(s, "DummyMsg(8)");
}

#[test]
fn test_crc32_and_crc32c_hw_matches_sw_exhaustive_and_unaligned() {
    let mut buf = vec![0u8; 4208];
    for (i, b) in buf.iter_mut().enumerate() {
        *b = ((i.wrapping_mul(131)) ^ (i >> 3) ^ 0x5A) as u8;
    }

    for len in [
        0usize, 1, 2, 3, 4, 7, 8, 9, 15, 16, 63, 64, 255, 256, 257, 511, 512, 513, 767, 768, 769,
        775, 1024, 1535, 1536, 1537, 2304, 3072, 4095, 4096, 4200,
    ] {
        for off in 0..8 {
            let slice = &buf[off..off + len];
            assert_eq!(
                Crc32::crc32(slice),
                Crc32::compute_sw(slice),
                "CRC32 mismatch at len={len}, off={off}"
            );
            assert_eq!(
                Crc32c::crc32c(slice),
                Crc32c::compute_sw(slice),
                "CRC32C mismatch at len={len}, off={off}"
            );
        }
    }

    for len in 0..=800 {
        let slice = &buf[3..3 + len];
        assert_eq!(Crc32::crc32(slice), Crc32::compute_sw(slice), "len={len}");
        assert_eq!(
            Crc32c::crc32c(slice),
            Crc32c::compute_sw(slice),
            "len={len}"
        );
    }
}

#[test]
fn test_ascii_padded_mark_file_offsets_and_timer_wheel_optimizations() {
    let mut dst = [0u8; 4];
    assert!(AsciiEncoding::write_natural_padded_int_ascii(&mut dst, -1).is_err());
    assert!(AsciiEncoding::write_natural_padded_int_ascii(&mut dst, i32::MIN).is_err());
    AsciiEncoding::write_natural_padded_int_ascii(&mut dst, 42).unwrap();
    assert_eq!(&dst, b"0042");
    assert!(AsciiEncoding::write_natural_padded_int_ascii(&mut dst[..3], 1000).is_err());

    assert!(matches!(
        MarkFile::validate_offsets(2, 8),
        Err(AgronaError::Unaligned(_))
    ));
    assert!(matches!(
        MarkFile::validate_offsets(0, 4),
        Err(AgronaError::Unaligned(_))
    ));
    assert!(MarkFile::validate_offsets(usize::MAX - 3, usize::MAX).is_err());
    assert!(MarkFile::validate_offsets(usize::MAX - 7, usize::MAX - 7).is_err());
    MarkFile::validate_offsets(0, 8).unwrap();

    // DeadlineTimerWheel spoke_counts fast-skip, expiry_limit=0, abort-restore, growth, cancel, clear
    let mut wheel =
        DeadlineTimerWheel::with_initial_allocation(TimeUnit::Milliseconds, 0, 1, 8, 2).unwrap();
    // Schedule 3 timers on spoke 5 to force growth (initial tick_allocation=2 -> 4).
    let t0 = wheel.schedule_timer(5);
    let t1 = wheel.schedule_timer(5);
    let t2 = wheel.schedule_timer(5);
    assert_eq!(wheel.timer_count(), 3);
    assert!(wheel.cancel_timer(t1));
    assert_eq!(wheel.timer_count(), 2);

    // expiry_limit == 0 must not expire timers and must not skip past current_tick on empty spoke.
    assert_eq!(wheel.poll(0, 0, |_, _, _, _| true), 0);
    assert_eq!(wheel.current_tick_time(), 1);

    // Spokes 0..5 are empty; each poll skips immediately to tick 5.
    for tick in 0..5 {
        assert_eq!(wheel.poll(tick + 1, 10, |_, _, _, _| true), 0);
    }
    assert_eq!(wheel.timer_count(), 2);

    // Spoke 5: abort first expiry, confirm timer restored, then accept both remaining timers.
    let mut aborted = false;
    let expired = wheel.poll(10, 10, |_, _, _, id| {
        if !aborted && id == t0 {
            aborted = true;
            return false;
        }
        true
    });
    assert_eq!(expired, 0);
    assert_eq!(wheel.timer_count(), 2);

    let mut ids = Vec::new();
    let expired2 = wheel.poll(10, 10, |_, _, _, id| {
        ids.push(id);
        true
    });
    assert_eq!(expired2, 2);
    assert_eq!(ids, vec![t0, t2]);
    assert_eq!(wheel.timer_count(), 0);

    // Clear resets spoke_counts so newly scheduled spoke uses slot 0 cleanly.
    let a = wheel.schedule_timer(20);
    let _b = wheel.schedule_timer(20);
    wheel.clear();
    assert_eq!(wheel.timer_count(), 0);
    let c = wheel.schedule_timer(20);
    assert_eq!(c, a);
}

#[test]
fn test_ascii_hex_timer_wheel_and_sequence_view_phase5_regressions() {
    use core::hash::{Hash, Hasher};
    use std::collections::hash_map::DefaultHasher;
    use std::panic::{catch_unwind, AssertUnwindSafe};

    // 1. write_natural_int_ascii_from_end panics safely on negative or out-of-bounds.
    let mut scratch = [b'0'; 8];
    assert!(catch_unwind(AssertUnwindSafe(|| {
        let _ = AsciiEncoding::write_natural_int_ascii_from_end(&mut scratch, -5, 4);
    }))
    .is_err());
    assert!(catch_unwind(AssertUnwindSafe(|| {
        let _ = AsciiEncoding::write_natural_int_ascii_from_end(&mut scratch[..2], 1234, 2);
    }))
    .is_err());
    let start = AsciiEncoding::write_natural_int_ascii_from_end(&mut scratch, 42, 8);
    assert_eq!(start, 6);
    assert_eq!(&scratch[start..], b"42");

    // 2. BitUtil hex rejection & helpers
    assert!(BitUtil::is_even_usize(0));
    assert!(BitUtil::is_even_usize(14));
    assert!(!BitUtil::is_even_usize(15));
    assert!(BitUtil::from_hex("abc").is_err()); // odd length
    assert!(BitUtil::from_hex("zz").is_err()); // non-hex
    assert!(BitUtil::from_hex("é1").is_err()); // non-ASCII
    assert!(catch_unwind(|| {
        let _ = BitUtil::from_hex_bytes(b"0G");
    })
    .is_err());
    let hex_s = BitUtil::to_hex_str_range("\x0a\u{00ff}\x12", 0, 2);
    assert_eq!(hex_s, b"0aff");

    // 3. DeadlineTimerWheel: TimeUnit::Minutes/Hours/Days, Clone, now == i64::MAX, re-entrant schedule+abort
    assert!(TimeUnit::Milliseconds < TimeUnit::Minutes);
    assert!(TimeUnit::Minutes < TimeUnit::Hours);
    assert!(TimeUnit::Hours < TimeUnit::Days);

    let mut wheel = DeadlineTimerWheel::new(TimeUnit::Milliseconds, 0, 1, 8).unwrap();
    let tid = wheel.schedule_timer(5);
    let cloned = wheel.clone();
    assert_eq!(cloned.timer_count(), 1);
    assert_eq!(cloned.deadline(tid), 5);

    // Scheduling during poll + aborting the expired timer restores the original timer safely.
    let mut resched = None;
    let mut aborted_once = false;
    let mut wheel_abort =
        DeadlineTimerWheel::with_initial_allocation(TimeUnit::Milliseconds, 0, 1, 8, 2).unwrap();
    let first_id = wheel_abort.schedule_timer(0);
    let expired = wheel_abort.poll(0, 10, |w, _, _, id| {
        if !aborted_once && id == first_id {
            aborted_once = true;
            // Re-entrant schedule onto another spoke or same spoke must not clobber slot of `first_id`.
            resched = Some(w.schedule_timer(0));
            return false;
        }
        true
    });
    assert_eq!(expired, 0);
    assert_eq!(wheel_abort.timer_count(), 2);
    assert_eq!(wheel_abort.deadline(first_id), 0);
    let r_id = resched.unwrap();
    assert_ne!(r_id, first_id);
    assert_eq!(wheel_abort.deadline(r_id), 0);

    // Advance clock near i64::MAX (NULL_DEADLINE): active timers scheduled at i64::MAX - 1 must expire cleanly.
    let mut max_wheel =
        DeadlineTimerWheel::new(TimeUnit::Milliseconds, i64::MAX - 5, 1, 8).unwrap();
    let max_tid = max_wheel.schedule_timer(i64::MAX - 1);
    assert_ne!(max_tid, DeadlineTimerWheel::NULL_DEADLINE);
    let mut got_max = false;
    while max_wheel.timer_count() > 0 {
        max_wheel.poll(i64::MAX, 10, |_, _, _, id| {
            if id == max_tid {
                got_max = true;
            }
            true
        });
    }
    assert!(got_max);

    // 4. AsciiSequenceView as_bytes, Eq, Ord, Hash
    let mut b1 = AlignedBuffer::new(16);
    let mut b2 = AlignedBuffer::new(16);
    b1.put_string_without_length_ascii(0, "alpha");
    b2.put_string_without_length_ascii(2, "alpha");
    let v1 = AsciiSequenceView::new(&b1, 0, 5);
    let v2 = AsciiSequenceView::new(&b2, 2, 5);
    assert_eq!(v1, v2);
    assert_eq!(v1.as_bytes(), b"alpha");
    let mut h1 = DefaultHasher::new();
    let mut h2 = DefaultHasher::new();
    v1.hash(&mut h1);
    v2.hash(&mut h2);
    assert_eq!(h1.finish(), h2.finish());
    b2.put_string_without_length_ascii(2, "beta ");
    let v3 = AsciiSequenceView::new(&b2, 2, 4);
    assert_eq!(v1.cmp(&v3), Ordering::Less);
}

#[test]
fn test_buffer_slice_atomic_bulk_le_and_mapped_vm_helpers() {
    use agrona::buffer::{AtomicBuffer, BufferSlice};
    use agrona::{MapMode, MemoryAdvice};

    // 1. BufferSlice bounds, sub-slicing, and read-only enforcement
    let raw = Arc::new(AtomicAlignedBuffer::new(128));
    assert!(BufferSlice::new(Arc::clone(&raw), 100, 32).is_err());
    let outer = BufferSlice::new(Arc::clone(&raw), 16, 64).unwrap();
    assert_eq!(outer.offset(), 16);
    assert_eq!(outer.len(), 64);
    assert!(!outer.is_empty());
    let inner = outer.slice(8, 32).unwrap();
    assert_eq!(inner.offset(), 24);
    assert!(outer.slice(50, 20).is_err());

    // 2. set_memory_relaxed, put_buffer_relaxed (forward + overlapping + unaligned), and LE atomics
    inner.set_memory_relaxed(3, 19, 0x5A);
    let mut read_back = [0u8; 19];
    inner.get_bytes_relaxed(3, &mut read_back);
    assert_eq!(read_back, [0x5A; 19]);

    let src_buf = AtomicAlignedBuffer::new(64);
    src_buf.put_bytes_relaxed(1, b"0123456789ABCDEFG");
    inner.put_buffer_relaxed(2, &src_buf, 1, 17);
    let mut dst_bytes = [0u8; 17];
    inner.get_bytes_relaxed(2, &mut dst_bytes);
    assert_eq!(&dst_bytes, b"0123456789ABCDEFG");

    // Overlapping same-buffer forward shift (`dst > src`)
    inner.put_buffer_relaxed(5, &inner, 2, 8);
    let mut shifted = [0u8; 8];
    inner.get_bytes_relaxed(5, &mut shifted);
    assert_eq!(&shifted, b"01234567");

    inner.put_i32_release_le(0, 0x1122_3344);
    assert_eq!(inner.get_i32_acquire_le(0), 0x1122_3344);
    inner.put_i32_opaque_le(4, -777);
    assert_eq!(inner.get_i32_opaque_le(4), -777);
    inner.put_i64_release_le(8, 0x0102_0304_0506_0708);
    assert_eq!(inner.get_i64_acquire_le(8), 0x0102_0304_0506_0708);
    inner.put_i64_opaque_le(16, -987_654_321_012);
    assert_eq!(inner.get_i64_opaque_le(16), -987_654_321_012);

    // 3. IoUtil::page_size + MappedFile VM helpers
    let page_size = IoUtil::page_size();
    assert!(page_size >= 4096 && BitUtil::is_power_of_two_usize(page_size));

    let dir = TempDirGuard::new("vm_helpers");
    let path = dir.path().join("vm.dat");
    let mapped = IoUtil::map_new_file(&path, page_size * 2, false).unwrap();
    mapped.put_u8_plain(0, 0xAB);
    mapped.put_u8_plain(page_size * 2 - 1, 0xCD);
    mapped.advise(MemoryAdvice::Sequential).unwrap();
    mapped.advise(MemoryAdvice::HugePage).unwrap();
    mapped.pre_touch();
    mapped.pre_touch_write();
    assert_eq!(mapped.get_u8_plain(0), 0xAB);
    assert_eq!(mapped.get_u8_plain(page_size * 2 - 1), 0xCD);
    if mapped.lock_memory().is_ok() {
        mapped.unlock_memory().unwrap();
    }
    drop(mapped);

    let ro = IoUtil::map_existing_file(&path, MapMode::ReadOnly).unwrap();
    let ro_slice = BufferSlice::full(ro);
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        ro_slice.put_u8_plain(0, 1);
    }))
    .is_err());
}
