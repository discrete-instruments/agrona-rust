use agrona::buffer::{AlignedBuffer, DirectBuffer, ExpandableRingBuffer, MutableDirectBuffer};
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
    assert_eq!(OneToOneRingBuffer::<AlignedBuffer>::MIN_CAPACITY, 16);
    assert_eq!(ManyToOneRingBuffer::<AlignedBuffer>::MIN_CAPACITY, 8);
}

#[test]
fn ring_buffer_wire_layout_and_max_msg_length() {
    let min_1_to_1 = AlignedBuffer::new(16 + RingBufferDescriptor::TRAILER_LENGTH);
    let rb_min = OneToOneRingBuffer::new(min_1_to_1).unwrap();
    assert_eq!(rb_min.max_msg_length(), 0);

    let min_m_to_1 = AlignedBuffer::new(8 + RingBufferDescriptor::TRAILER_LENGTH);
    let mrb_min = ManyToOneRingBuffer::new(min_m_to_1).unwrap();
    assert_eq!(mrb_min.max_msg_length(), 0);

    let cap = 128usize;
    let buf = AlignedBuffer::new(cap + RingBufferDescriptor::TRAILER_LENGTH);
    let rb = OneToOneRingBuffer::new(buf).unwrap();
    assert_eq!(rb.max_msg_length(), 16);

    assert!(rb.write(42, b"hello").unwrap());
    let raw = rb.buffer();
    // Unaligned record length (8 + 5 = 13) at +0, type 42 at +4, payload at +8..+13.
    assert_eq!(raw.get_i32(0), 13);
    assert_eq!(raw.get_i32(4), 42);
    assert_eq!(&raw.as_slice()[8..13], b"hello");
    // Tail position advanced by align(13, 8) = 16 at trailer + 128.
    assert_eq!(raw.get_i64(cap + RingBufferDescriptor::TAIL_POSITION_OFFSET), 16);
    // Next header pre-zeroed.
    assert_eq!(raw.get_i64(16), 0);

    let corr0 = rb.next_correlation_id();
    let corr1 = rb.next_correlation_id();
    assert_eq!((corr0, corr1), (0, 1));
    assert_eq!(
        raw.get_i64(cap + RingBufferDescriptor::CORRELATION_COUNTER_OFFSET),
        2
    );

    rb.set_consumer_heartbeat_time(987_654_321);
    assert_eq!(
        raw.get_i64(cap + RingBufferDescriptor::CONSUMER_HEARTBEAT_OFFSET),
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
    let buf = AlignedBuffer::new(cap + BroadcastBufferDescriptor::TRAILER_LENGTH);
    let mut tx = BroadcastTransmitter::new(buf).unwrap();
    assert_eq!(tx.max_msg_length(), 8);

    tx.transmit(7, b"abc").unwrap();
    let raw = tx.buffer();
    assert_eq!(raw.get_i32(0), 11); // 8 + 3
    assert_eq!(raw.get_i32(4), 7);
    assert_eq!(&raw.as_slice()[8..11], b"abc");
    assert_eq!(raw.get_i64(cap + BroadcastBufferDescriptor::TAIL_INTENT_COUNTER_OFFSET), 16);
    assert_eq!(raw.get_i64(cap + BroadcastBufferDescriptor::LATEST_COUNTER_OFFSET), 0);
    assert_eq!(raw.get_i64(cap + BroadcastBufferDescriptor::TAIL_COUNTER_OFFSET), 16);
}

#[test]
fn distinct_error_log_wire_layout_matches_java_agrona() {
    assert_eq!(DistinctErrorLog::<AlignedBuffer>::LENGTH_OFFSET, 0);
    assert_eq!(DistinctErrorLog::<AlignedBuffer>::OBSERVATION_COUNT_OFFSET, 4);
    assert_eq!(
        DistinctErrorLog::<AlignedBuffer>::LAST_OBSERVATION_TIMESTAMP_OFFSET,
        8
    );
    assert_eq!(
        DistinctErrorLog::<AlignedBuffer>::FIRST_OBSERVATION_TIMESTAMP_OFFSET,
        16
    );
    assert_eq!(DistinctErrorLog::<AlignedBuffer>::ENCODED_ERROR_OFFSET, 24);
    assert_eq!(DistinctErrorLog::<AlignedBuffer>::RECORD_ALIGNMENT, 8);

    let clock = CachedEpochClock::new();
    clock.update(1_000);
    let buf = AlignedBuffer::new(256);
    let log = DistinctErrorLog::with_clock(buf, &clock).unwrap();

    assert!(log.record_message("boom1"));
    clock.update(2_500);
    assert!(log.record_message("boom1"));
    clock.update(3_000);
    assert!(log.record_message("boom2"));

    let raw = log.buffer();
    // Record 0: 24 + 5 = 29, aligned to 32.
    assert_eq!(raw.get_i32(0), 29);
    assert_eq!(raw.get_i32(4), 2);
    assert_eq!(raw.get_i64(8), 2_500); // LAST at +8
    assert_eq!(raw.get_i64(16), 1_000); // FIRST at +16
    assert_eq!(&raw.as_slice()[24..29], b"boom1");
    // Record 1 starts at aligned 32.
    assert_eq!(raw.get_i32(32), 29);
    assert_eq!(raw.get_i32(36), 1);
    assert_eq!(raw.get_i64(40), 3_000);
    assert_eq!(raw.get_i64(48), 3_000);
    assert_eq!(&raw.as_slice()[56..61], b"boom2");
}

#[test]
fn counters_wire_layout_matches_java_agrona() {
    assert_eq!(CountersReader::<AlignedBuffer, AlignedBuffer>::COUNTER_LENGTH, 128);
    assert_eq!(CountersReader::<AlignedBuffer, AlignedBuffer>::METADATA_LENGTH, 512);
    assert_eq!(CountersReader::<AlignedBuffer, AlignedBuffer>::REGISTRATION_ID_OFFSET, 8);
    assert_eq!(CountersReader::<AlignedBuffer, AlignedBuffer>::OWNER_ID_OFFSET, 16);
    assert_eq!(CountersReader::<AlignedBuffer, AlignedBuffer>::REFERENCE_ID_OFFSET, 24);
    assert_eq!(CountersReader::<AlignedBuffer, AlignedBuffer>::TYPE_ID_OFFSET, 4);
    assert_eq!(
        CountersReader::<AlignedBuffer, AlignedBuffer>::FREE_FOR_REUSE_DEADLINE_OFFSET,
        8
    );
    assert_eq!(CountersReader::<AlignedBuffer, AlignedBuffer>::KEY_OFFSET, 16);
    assert_eq!(CountersReader::<AlignedBuffer, AlignedBuffer>::MAX_KEY_LENGTH, 112);
    assert_eq!(CountersReader::<AlignedBuffer, AlignedBuffer>::LABEL_OFFSET, 128);
    assert_eq!(CountersReader::<AlignedBuffer, AlignedBuffer>::FULL_LABEL_LENGTH, 384);
    assert_eq!(CountersReader::<AlignedBuffer, AlignedBuffer>::MAX_LABEL_LENGTH, 380);

    let values = AlignedBuffer::new(128 * 4);
    let meta = AlignedBuffer::new(512 * 4);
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
    assert_eq!(vbuf.get_i64(0), 4242);
    assert_eq!(vbuf.get_i64(8), 99);
    assert_eq!(vbuf.get_i64(16), 11);
    assert_eq!(vbuf.get_i64(24), 22);

    let mbuf = mgr.reader().meta_data_buffer();
    assert_eq!(mbuf.get_i32(0), CountersReader::<AlignedBuffer, AlignedBuffer>::RECORD_ALLOCATED);
    assert_eq!(mbuf.get_i32(4), 77);
    assert_eq!(mbuf.get_i64(8), CountersReader::<AlignedBuffer, AlignedBuffer>::NOT_FREE_TO_REUSE);
    assert_eq!(mbuf.get_u8(16), 0xAB);
    assert_eq!(mbuf.get_u8(127), 0xCD);
    assert_eq!(mbuf.get_i32(128), 10);
    assert_eq!(&mbuf.as_slice()[132..142], b"my-counter");
}

#[test]
fn mark_file_snowflake_semantic_version_and_expandable_ring_wire_layouts() {
    assert_eq!(MarkFile::ACTIVATION_IN_PROGRESS_TIMESTAMP, i64::MAX);
    let mut mf_buf = AlignedBuffer::new(64);
    let mf = MarkFile::from_buffer(mf_buf.as_unsafe_buffer(), 0, 8).unwrap();
    mf.signal_ready(SemanticVersion::compose(2, 8, 0).unwrap());
    mf.timestamp_release(123_456);
    assert_eq!(mf_buf.get_i32(0), (2 << 16) | (8 << 8));
    assert_eq!(mf_buf.get_i64(8), 123_456);
    let _ = mf_buf.as_mut_slice();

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
