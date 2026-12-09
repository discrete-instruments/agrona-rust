use agrona::buffer::{
    AlignedBuffer, AtomicAlignedBuffer, AtomicBuffer, DirectBuffer, ExpandableRingBuffer,
    MutableDirectBuffer, UnsafeBufferRef,
};
use agrona::concurrent::broadcast::{
    BroadcastBufferDescriptor, BroadcastTransmitter, RecordDescriptor as BroadcastRecord,
};
use agrona::concurrent::clocks::CachedEpochClock;
use agrona::concurrent::errors::DistinctErrorLog;
use agrona::concurrent::ringbuffer::{
    ManyToOneRingBuffer, OneToOneRingBuffer, RecordDescriptor as RingRecord, RingBuffer,
    RingBufferDescriptor,
};
use agrona::concurrent::status::{CounterCharset, CountersManager, CountersReader};
use agrona::concurrent::SnowflakeIdGenerator;
use agrona::{MarkFile, SemanticVersion};

#[test]
fn ring_buffer_descriptor_offsets_match_java_agrona() {
    assert_eq!(RingBufferDescriptor::TAIL_POSITION_OFFSET, 128);
    assert_eq!(RingBufferDescriptor::HEAD_CACHE_POSITION_OFFSET, 256);
    assert_eq!(RingBufferDescriptor::HEAD_POSITION_OFFSET, 384);
    assert_eq!(RingBufferDescriptor::CORRELATION_COUNTER_OFFSET, 512);
    assert_eq!(RingBufferDescriptor::CONSUMER_HEARTBEAT_OFFSET, 640);
    assert_eq!(RingBufferDescriptor::TRAILER_LENGTH, 768);

    assert_eq!(RingRecord::HEADER_LENGTH, 8);
    assert_eq!(RingRecord::ALIGNMENT, 8);
    assert_eq!(OneToOneRingBuffer::<AtomicAlignedBuffer>::MIN_CAPACITY, 16);
    assert_eq!(ManyToOneRingBuffer::<AtomicAlignedBuffer>::MIN_CAPACITY, 8);
}

#[test]
fn ring_buffer_wire_layout_and_max_msg_length() {
    let min_1_to_1 = AtomicAlignedBuffer::new(16 + RingBufferDescriptor::TRAILER_LENGTH);
    let rb_min = OneToOneRingBuffer::new(min_1_to_1).unwrap();
    assert_eq!(rb_min.max_msg_length(), 0);

    let min_m_to_1 = AtomicAlignedBuffer::new(8 + RingBufferDescriptor::TRAILER_LENGTH);
    let mrb_min = ManyToOneRingBuffer::new(min_m_to_1).unwrap();
    assert_eq!(mrb_min.max_msg_length(), 0);

    let cap = 128usize;
    let buf = AtomicAlignedBuffer::new(cap + RingBufferDescriptor::TRAILER_LENGTH);
    let rb = OneToOneRingBuffer::new(buf).unwrap();
    assert_eq!(rb.max_msg_length(), 16);

    assert!(rb.write(42, b"hello").unwrap());
    let raw = rb.buffer();
    // Unaligned record length (8 + 5 = 13) at +0, type 42 at +4, payload at +8..+13.
    assert_eq!(raw.get_i32_plain(0), 13);
    assert_eq!(raw.get_i32_plain(4), 42);
    let mut payload_bytes = [0u8; 5];
    raw.get_bytes_at(8, &mut payload_bytes);
    assert_eq!(&payload_bytes, b"hello");
    // Tail position advanced by align(13, 8) = 16 at trailer + 128.
    assert_eq!(
        raw.get_i64_plain(cap + RingBufferDescriptor::TAIL_POSITION_OFFSET),
        16
    );
    // Next header pre-zeroed.
    assert_eq!(raw.get_i64_plain(16), 0);

    let corr0 = rb.next_correlation_id();
    let corr1 = rb.next_correlation_id();
    assert_eq!((corr0, corr1), (0, 1));
    assert_eq!(
        raw.get_i64_plain(cap + RingBufferDescriptor::CORRELATION_COUNTER_OFFSET),
        2
    );

    rb.set_consumer_heartbeat_time(987_654_321);
    assert_eq!(
        raw.get_i64_plain(cap + RingBufferDescriptor::CONSUMER_HEARTBEAT_OFFSET),
        987_654_321
    );
}

#[test]
fn broadcast_buffer_wire_layout_matches_java_agrona() {
    assert_eq!(BroadcastBufferDescriptor::TAIL_INTENT_COUNTER_OFFSET, 0);
    assert_eq!(BroadcastBufferDescriptor::TAIL_COUNTER_OFFSET, 8);
    assert_eq!(BroadcastBufferDescriptor::LATEST_COUNTER_OFFSET, 16);
    assert_eq!(BroadcastBufferDescriptor::TRAILER_LENGTH, 128);
    assert_eq!(BroadcastRecord::HEADER_LENGTH, 8);
    assert_eq!(BroadcastRecord::PADDING_MSG_TYPE_ID, -1);

    let cap = 64usize;
    let buf = AtomicAlignedBuffer::new(cap + BroadcastBufferDescriptor::TRAILER_LENGTH);
    let mut tx = BroadcastTransmitter::new(buf).unwrap();
    assert_eq!(tx.max_msg_length(), 8);

    tx.transmit(7, b"abc").unwrap();
    let raw = tx.buffer();
    assert_eq!(raw.get_i32_plain(0), 11); // 8 + 3
    assert_eq!(raw.get_i32_plain(4), 7);
    let mut bc_bytes = [0u8; 3];
    raw.get_bytes_at(8, &mut bc_bytes);
    assert_eq!(&bc_bytes, b"abc");
    assert_eq!(
        raw.get_i64_plain(cap + BroadcastBufferDescriptor::TAIL_INTENT_COUNTER_OFFSET),
        16
    );
    assert_eq!(
        raw.get_i64_plain(cap + BroadcastBufferDescriptor::LATEST_COUNTER_OFFSET),
        0
    );
    assert_eq!(
        raw.get_i64_plain(cap + BroadcastBufferDescriptor::TAIL_COUNTER_OFFSET),
        16
    );
}

#[test]
fn distinct_error_log_wire_layout_matches_java_agrona() {
    assert_eq!(DistinctErrorLog::<AtomicAlignedBuffer>::LENGTH_OFFSET, 0);
    assert_eq!(
        DistinctErrorLog::<AtomicAlignedBuffer>::OBSERVATION_COUNT_OFFSET,
        4
    );
    assert_eq!(
        DistinctErrorLog::<AtomicAlignedBuffer>::LAST_OBSERVATION_TIMESTAMP_OFFSET,
        8
    );
    assert_eq!(
        DistinctErrorLog::<AtomicAlignedBuffer>::FIRST_OBSERVATION_TIMESTAMP_OFFSET,
        16
    );
    assert_eq!(
        DistinctErrorLog::<AtomicAlignedBuffer>::ENCODED_ERROR_OFFSET,
        24
    );
    assert_eq!(DistinctErrorLog::<AtomicAlignedBuffer>::RECORD_ALIGNMENT, 8);

    let clock = CachedEpochClock::new();
    clock.update(1_000);
    let buf = AtomicAlignedBuffer::new(256);
    let log = DistinctErrorLog::with_clock(buf, &clock).unwrap();

    assert!(log.record_message("boom1"));
    clock.update(2_500);
    assert!(log.record_message("boom1"));
    clock.update(3_000);
    assert!(log.record_message("boom2"));

    let raw = log.buffer();
    // Record 0: 24 + 5 = 29, aligned to 32.
    assert_eq!(raw.get_i32_plain(0), 29);
    assert_eq!(raw.get_i32_plain(4), 2);
    assert_eq!(raw.get_i64_plain(8), 2_500); // LAST at +8
    assert_eq!(raw.get_i64_plain(16), 1_000); // FIRST at +16
    let mut err_bytes = [0u8; 5];
    raw.get_bytes_at(24, &mut err_bytes);
    assert_eq!(&err_bytes, b"boom1");
    // Record 1 starts at aligned 32.
    assert_eq!(raw.get_i32_plain(32), 29);
    assert_eq!(raw.get_i32_plain(36), 1);
    assert_eq!(raw.get_i64_plain(40), 3_000);
    assert_eq!(raw.get_i64_plain(48), 3_000);
    raw.get_bytes_at(56, &mut err_bytes);
    assert_eq!(&err_bytes, b"boom2");
}

#[test]
fn counters_wire_layout_matches_java_agrona() {
    assert_eq!(
        CountersReader::<AtomicAlignedBuffer, AtomicAlignedBuffer>::COUNTER_LENGTH,
        128
    );
    assert_eq!(
        CountersReader::<AtomicAlignedBuffer, AtomicAlignedBuffer>::METADATA_LENGTH,
        512
    );
    assert_eq!(
        CountersReader::<AtomicAlignedBuffer, AtomicAlignedBuffer>::REGISTRATION_ID_OFFSET,
        8
    );
    assert_eq!(
        CountersReader::<AtomicAlignedBuffer, AtomicAlignedBuffer>::OWNER_ID_OFFSET,
        16
    );
    assert_eq!(
        CountersReader::<AtomicAlignedBuffer, AtomicAlignedBuffer>::REFERENCE_ID_OFFSET,
        24
    );
    assert_eq!(
        CountersReader::<AtomicAlignedBuffer, AtomicAlignedBuffer>::TYPE_ID_OFFSET,
        4
    );
    assert_eq!(
        CountersReader::<AtomicAlignedBuffer, AtomicAlignedBuffer>::FREE_FOR_REUSE_DEADLINE_OFFSET,
        8
    );
    assert_eq!(
        CountersReader::<AtomicAlignedBuffer, AtomicAlignedBuffer>::KEY_OFFSET,
        16
    );
    assert_eq!(
        CountersReader::<AtomicAlignedBuffer, AtomicAlignedBuffer>::MAX_KEY_LENGTH,
        112
    );
    assert_eq!(
        CountersReader::<AtomicAlignedBuffer, AtomicAlignedBuffer>::LABEL_OFFSET,
        128
    );
    assert_eq!(
        CountersReader::<AtomicAlignedBuffer, AtomicAlignedBuffer>::FULL_LABEL_LENGTH,
        384
    );
    assert_eq!(
        CountersReader::<AtomicAlignedBuffer, AtomicAlignedBuffer>::MAX_LABEL_LENGTH,
        380
    );

    let values = AtomicAlignedBuffer::new(128 * 4);
    let meta = AtomicAlignedBuffer::new(512 * 4);
    let clock = CachedEpochClock::new();
    let mut mgr =
        CountersManager::with_clock(meta, values, CounterCharset::Utf8, &clock, 0).unwrap();

    let id = mgr
        .allocate_with_key("my-counter", 77, |key| {
            key[0] = 0xAB;
            key[111] = 0xCD;
        })
        .unwrap();
    assert_eq!(id, 0);
    mgr.set_counter_value(id, 4242).unwrap();
    mgr.set_counter_registration_id(id, 99).unwrap();
    mgr.set_counter_owner_id(id, 11).unwrap();
    mgr.set_counter_reference_id(id, 22).unwrap();

    let vbuf = mgr.reader().values_buffer();
    assert_eq!(vbuf.get_i64_plain(0), 4242);
    assert_eq!(vbuf.get_i64_plain(8), 99);
    assert_eq!(vbuf.get_i64_plain(16), 11);
    assert_eq!(vbuf.get_i64_plain(24), 22);

    let mbuf = mgr.reader().meta_data_buffer();
    assert_eq!(
        mbuf.get_i32_plain(0),
        CountersReader::<AtomicAlignedBuffer, AtomicAlignedBuffer>::RECORD_ALLOCATED
    );
    assert_eq!(mbuf.get_i32_plain(4), 77);
    assert_eq!(
        mbuf.get_i64_plain(8),
        CountersReader::<AtomicAlignedBuffer, AtomicAlignedBuffer>::NOT_FREE_TO_REUSE
    );
    assert_eq!(mbuf.get_u8_plain(16), 0xAB);
    assert_eq!(mbuf.get_u8_plain(127), 0xCD);
    assert_eq!(mbuf.get_i32_plain(128), 10);
    let mut label_bytes = [0u8; 10];
    mbuf.get_bytes_at(132, &mut label_bytes);
    assert_eq!(&label_bytes, b"my-counter");
}

#[test]
fn mark_file_snowflake_semantic_version_and_expandable_ring_wire_layouts() {
    assert_eq!(MarkFile::ACTIVATION_IN_PROGRESS_TIMESTAMP, i64::MAX);
    let mf_buf = AtomicAlignedBuffer::new(64);
    // SAFETY: `mf_buf` outlives `mf` in this test scope.
    let mf = MarkFile::from_buffer(unsafe { mf_buf.as_unsafe_buffer() }, 0, 8).unwrap();
    mf.signal_ready(SemanticVersion::compose(2, 8, 0).unwrap());
    mf.timestamp_release(123_456);
    assert_eq!(mf_buf.get_i32_volatile(0), (2 << 16) | (8 << 8));
    assert_eq!(mf_buf.get_i64_volatile(8), 123_456);

    // SnowflakeIdGenerator shifts timestamp by node_id_bits + sequence_bits (even when < 22).
    let clock = CachedEpochClock::new();
    clock.update(1000);
    let gen = SnowflakeIdGenerator::with_clock(4, 6, 9, 900, &clock).unwrap();
    let id = gen.next_id();
    assert_eq!(gen.extract_timestamp(id), 100);
    assert_eq!(gen.extract_node_id(id), 9);
    assert_eq!(gen.extract_sequence(id), 0);
    assert_eq!(id, (100 << 10) | (9 << 6));

    // ExpandableRingBuffer header: length @ +0, type_id (1=data) @ +4, payload @ +8.
    let mut erb = ExpandableRingBuffer::with_capacity(64, 128).unwrap();
    assert!(erb.append_slice(b"xyz"));
    assert_eq!(erb.buffer().get_i32(0), 11);
    assert_eq!(erb.buffer().get_i32(4), 1);
    assert_eq!(&erb.buffer().as_slice()[8..11], b"xyz");
}

#[test]
fn phase5_ipc_wire_helpers_and_guards() {
    use agrona::buffer::AtomicBuffer;
    use agrona::concurrent::broadcast::{BroadcastReceiver, CopyBroadcastReceiver};
    use agrona::concurrent::status::{
        AtomicCounter, UnsafeBufferPosition, UnsafeBufferStatusIndicator,
    };
    use agrona::concurrent::Action;
    use agrona::error::AgronaError;
    use std::sync::Arc;

    // 1. Broadcast RecordDescriptor helpers + transmit_buffer + torn-header receive_next/validate + with_scratch_length
    assert_eq!(BroadcastRecord::length_offset(16), 16);
    assert_eq!(BroadcastRecord::type_offset(16), 20);
    assert_eq!(BroadcastRecord::msg_offset(16), 24);

    let bc_buf = Arc::new(AtomicAlignedBuffer::new(
        1024 + BroadcastBufferDescriptor::TRAILER_LENGTH,
    ));
    let mut tx = BroadcastTransmitter::new(Arc::clone(&bc_buf)).unwrap();
    let mut payload = AlignedBuffer::new(32);
    payload.put_bytes(4, b"hello-wire");
    tx.transmit_buffer(9, &payload, 4, 10).unwrap();

    let rx = BroadcastReceiver::new(Arc::clone(&bc_buf)).unwrap();
    let mut copy_rx = CopyBroadcastReceiver::with_scratch_length(rx, 256).unwrap();
    let mut got = Vec::new();
    assert_eq!(
        copy_rx
            .receive_fn(|msg_type, buf, offset, len| {
                got.push((msg_type, buf.as_slice()[offset..offset + len].to_vec()));
            })
            .unwrap(),
        1
    );
    assert_eq!(got, vec![(9, b"hello-wire".to_vec())]);

    // Torn header: advance tail beyond cursor with zero length left in record ->
    // receive_next reads length() == -8, CopyBroadcastReceiver errors, and lapping sets validate() == false.
    let mut rx_torn = BroadcastReceiver::new(Arc::clone(&bc_buf)).unwrap();
    assert!(rx_torn.receive_next());
    let cap = rx_torn.capacity();
    let torn_tail = cap + BroadcastBufferDescriptor::TAIL_COUNTER_OFFSET;
    let torn_intent = cap + BroadcastBufferDescriptor::TAIL_INTENT_COUNTER_OFFSET;
    let prev_tail = rx_torn.buffer().get_i64_volatile(torn_tail);
    rx_torn
        .buffer()
        .put_i64_volatile(torn_intent, prev_tail + 16);
    rx_torn.buffer().put_i64_volatile(torn_tail, prev_tail + 16);
    let mut copy_rx_torn = CopyBroadcastReceiver::with_scratch_length(
        BroadcastReceiver::new(Arc::clone(&bc_buf)).unwrap(),
        256,
    )
    .unwrap();
    assert_eq!(copy_rx_torn.receive_fn(|_, _, _, _| {}).unwrap(), 1);
    assert!(matches!(
        copy_rx_torn.receive_fn(|_, _, _, _| {}),
        Err(AgronaError::InvalidState(_))
    ));
    assert!(rx_torn.receive_next());
    assert_eq!(rx_torn.length(), -8);
    assert!(rx_torn.validate());
    // Lap the receiver by advancing tail past `cursor + cap`: validate() must return false.
    rx_torn
        .buffer()
        .put_i64_volatile(torn_intent, prev_tail + cap as i64 + 16);
    rx_torn
        .buffer()
        .put_i64_volatile(torn_tail, prev_tail + cap as i64 + 16);
    assert!(!rx_torn.validate());

    // 2. CountersReader::for_each_metadata passes safe key_buf snapshot + negative counter_id checks
    let values = AtomicAlignedBuffer::new(128 * 2);
    let meta = AtomicAlignedBuffer::new(512 * 2);
    let mut cm = CountersManager::new(meta, values).unwrap();
    let cid = cm
        .allocate_with_key("meta-test", 33, |k| k[0] = 0x7E)
        .unwrap();
    cm.reader().for_each_metadata(|id, ty, key_buf, label| {
        assert_eq!(id, cid);
        assert_eq!(ty, 33);
        assert_eq!(label, "meta-test");
        assert_eq!(key_buf.get_u8(0), 0x7E);
    });
    assert_eq!(
        cm.reader()
            .meta_data_buffer()
            .get_u8_plain(CountersReader::<AtomicAlignedBuffer, AtomicAlignedBuffer>::KEY_OFFSET),
        0x7E
    );
    assert!(matches!(
        AtomicCounter::new(AtomicAlignedBuffer::new(128), -1),
        Err(AgronaError::InvalidArgument(_))
    ));
    assert!(matches!(
        UnsafeBufferPosition::new(AtomicAlignedBuffer::new(128), -1),
        Err(AgronaError::InvalidArgument(_))
    ));
    assert!(matches!(
        UnsafeBufferStatusIndicator::new(AtomicAlignedBuffer::new(128), -1),
        Err(AgronaError::InvalidArgument(_))
    ));

    // 3. RingBuffer::{write_buffer, read_all, controlled_read_all}
    let rb = OneToOneRingBuffer::new(AtomicAlignedBuffer::new(
        256 + RingBufferDescriptor::TRAILER_LENGTH,
    ))
    .unwrap();
    assert!(rb.write_buffer(3, &payload, 4, 10).unwrap());
    let mut read_msgs = Vec::new();
    struct Handler<'a>(&'a mut Vec<Vec<u8>>);
    impl agrona::concurrent::MessageHandler for Handler<'_> {
        fn on_message(
            &mut self,
            _msg_type_id: i32,
            buffer: UnsafeBufferRef<'_>,
            index: usize,
            length: usize,
        ) {
            self.0
                .push(buffer.as_slice()[index..index + length].to_vec());
        }
    }
    assert_eq!(rb.read_all(&mut Handler(&mut read_msgs)), 1);
    assert_eq!(read_msgs, vec![b"hello-wire".to_vec()]);

    assert!(rb.write_buffer(4, &payload, 4, 5).unwrap());
    struct CtrlHandler<'a>(&'a mut usize);
    impl agrona::concurrent::ControlledMessageHandler for CtrlHandler<'_> {
        fn on_message(
            &mut self,
            _msg_type_id: i32,
            _buffer: UnsafeBufferRef<'_>,
            _index: usize,
            _length: usize,
        ) -> Action {
            *self.0 += 1;
            Action::Commit
        }
    }
    let mut ctrl_count = 0usize;
    assert_eq!(rb.controlled_read_all(&mut CtrlHandler(&mut ctrl_count)), 1);
    assert_eq!(ctrl_count, 1);
}
