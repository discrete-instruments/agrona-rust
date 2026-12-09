use core::cell::Cell;
use core::hash::{Hash, Hasher};
use core::time::Duration;
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::io::{Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use agrona::buffer::{
    AlignedBuffer, AtomicAlignedBuffer, AtomicBuffer, DirectBuffer, ExpandableRingBuffer,
    MutableDirectBuffer,
};
use agrona::collections::hashing::Hashing;
use agrona::collections::{
    BitSet, Int2ObjectCache, Int2ObjectHashMap, IntArrayList, Object2ObjectHashMap, ObjectHashSet,
};
use agrona::concurrent::broadcast::{
    BroadcastBufferDescriptor, BroadcastReceiver, BroadcastTransmitter, CopyBroadcastReceiver,
    RecordDescriptor as BroadcastRecord,
};
use agrona::concurrent::errors::{DistinctErrorLog, ErrorCharset, ErrorKey, ErrorLogReader};
use agrona::concurrent::queues::{ManyToOneConcurrentArrayQueue, ManyToOneConcurrentLinkedQueue};
use agrona::concurrent::ringbuffer::{
    ManyToOneRingBuffer, OneToOneRingBuffer, RingBuffer, RingBufferDescriptor,
};
use agrona::concurrent::status::ConcurrentCountersManager;
use agrona::concurrent::{
    Agent, AgentError, AgentRunner, DynamicCompositeAgent, EpochClock, NoOpIdleStrategy,
    ShutdownSignalBarrier, SnowflakeIdGenerator,
};
use agrona::error::{AgronaError, FnErrorHandler};
use agrona::generation::{
    DynamicPackageOutputManager, OutputManager, PackageOutputManager, SpecialisationGenerator,
    StringWriterOutputManager, Substitution,
};
use agrona::{
    AsciiEncoding, BitUtil, DeadlineTimerWheel, DirectBufferDataInput, DirectBufferInputStream,
    IoUtil, MapMode, MarkFile, PropertyAction, SystemUtil, TimeUnit,
};

static NEXT_DIR_ID: AtomicU64 = AtomicU64::new(1);

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let id = NEXT_DIR_ID.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "agrona_audit_reg_{prefix}_{}_{id}",
            std::process::id()
        ));
        let _ = IoUtil::delete(&dir, true);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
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

struct ConstClock(i64);
impl EpochClock for ConstClock {
    fn time(&self) -> i64 {
        self.0
    }
}

#[test]
fn prim2obj_cache_shift_overwrite_and_remove() {
    let evicted = Arc::new(Mutex::new(Vec::new()));
    let ev_cb = Arc::clone(&evicted);
    {
        let mut cache =
            Int2ObjectCache::new(1, 2, move |v: String| ev_cb.lock().unwrap().push(v)).unwrap();
        cache.put(1, "v1".to_string());
        cache.put(2, "v2".to_string());
        assert_eq!(cache.len(), 2);
        // Overwrite second item (`1`) in place after shift -> evicts old "v1".
        cache.put(1, "v1_new".to_string());
        assert_eq!(*evicted.lock().unwrap(), vec!["v1".to_string()]);
        assert_eq!(cache.get(1).map(String::as_str), Some("v1_new"));
        assert_eq!(cache.get(2).map(String::as_str), Some("v2"));
        // Remove item (`2`) and insert a new one (`3`) -> clean counts & eviction order.
        assert!(cache.remove(2));
        assert!(!cache.remove(99));
        assert_eq!(cache.len(), 1);
        cache.put(3, "v3".to_string());
        cache.put(4, "v4".to_string());
        assert_eq!(cache.len(), 2);
    }
    let list = evicted.lock().unwrap();
    assert!(list.contains(&"v1_new".to_string()));
    assert!(list.contains(&"v2".to_string()));
    assert!(list.contains(&"v3".to_string()));
    assert!(list.contains(&"v4".to_string()));
}

#[test]
fn bitset_ones_iter_is_fused() {
    let mut bs = BitSet::new(130);
    bs.set(1);
    bs.set(64);
    bs.set(129);
    let mut it = bs.iter_ones();
    assert_eq!(it.next(), Some(1));
    assert_eq!(it.next(), Some(64));
    assert_eq!(it.next(), Some(129));
    assert_eq!(it.next(), None);
    assert_eq!(it.next(), None);
    assert_eq!(it.next(), None);
}

#[test]
#[should_panic]
fn bitset_get_out_of_range_panics() {
    let bs = BitSet::new(64);
    let _ = bs.get(64);
}

#[test]
fn primitive_array_list_eq_and_hash_with_differing_null_value() {
    let mut a = IntArrayList::with_capacity(4, -1);
    let mut b = IntArrayList::with_capacity(4, -2);
    for v in [10, 20, 30] {
        a.add(v);
        b.add(v);
    }
    assert_eq!(a, b);
    let mut ha = DefaultHasher::new();
    let mut hb = DefaultHasher::new();
    a.hash(&mut ha);
    b.hash(&mut hb);
    assert_eq!(ha.finish(), hb.finish());
}

#[test]
fn fast_hasher_non_zero_and_object_slot_tag_distribution() {
    let empty_hash = Hashing::hash_object_u64(&());
    let zero_u64_hash = Hashing::hash_object_u64(&0u64);
    assert_ne!(empty_hash, 0);
    assert_ne!(zero_u64_hash, 0);
    assert_ne!(Hashing::hash_object(&()), 0);

    let mask = 255usize;
    let mut slots = std::collections::HashSet::new();
    let mut tags = std::collections::HashSet::new();
    for d in 0..128u64 {
        let key = d << 40;
        let (slot, tag) = Hashing::hash_object_slot_and_tag(&key, mask);
        assert!(slot <= mask);
        assert!(tag >= 0x80);
        slots.insert(slot);
        tags.insert(tag);
    }
    assert!(slots.len() > 64, "poor slot spread: {}", slots.len());
    assert!(tags.len() > 64, "poor H2 tag spread: {}", tags.len());
}

#[test]
fn object_map_cell_key_post_resize_and_set_resize_notifier() {
    #[derive(Clone, Debug)]
    struct CellKey {
        id: usize,
        mutable_hash: Cell<u64>,
    }
    impl PartialEq for CellKey {
        fn eq(&self, other: &Self) -> bool {
            self.id == other.id
        }
    }
    impl Eq for CellKey {}
    impl Hash for CellKey {
        fn hash<H: Hasher>(&self, state: &mut H) {
            self.mutable_hash.get().hash(state);
        }
    }

    let mut map = Object2ObjectHashMap::with_capacity(4, 0.5).unwrap();
    let mut kept_keys = Vec::new();
    for i in 0..4usize {
        let k = CellKey {
            id: i,
            mutable_hash: Cell::new(i as u64 + 100),
        };
        kept_keys.push(k.clone());
        assert!(map.put(k, i * 10).is_none());
    }
    // Mutate hashes so keys land on colliding slots across resize without corrupting `size`/slots.
    for (i, k) in map.keys().enumerate() {
        let _ = i;
        k.mutable_hash.set(0xDEAD_BEEF);
    }
    // Trigger resize with colliding hashes (`insert_vacant` handles duplicate/colliding slots cleanly).
    for j in 10..20usize {
        assert!(map
            .put(
                CellKey {
                    id: j,
                    mutable_hash: Cell::new(0xDEAD_BEEF),
                },
                j * 10,
            )
            .is_none());
    }
    assert_eq!(map.len(), 14);

    let events = Arc::new(AtomicUsize::new(0));
    let events_cb = Arc::clone(&events);
    let mut set = ObjectHashSet::with_capacity(4, 0.5).unwrap();
    set.set_resize_notifier(move |_new_cap| {
        events_cb.fetch_add(1, Ordering::Relaxed);
    });
    set.add("a".to_string());
    set.reserve(64);
    assert!(events.load(Ordering::Relaxed) >= 1);
    let before_extend = events.load(Ordering::Relaxed);
    set.extend((0..300).map(|i| format!("k-{i}")));
    assert!(events.load(Ordering::Relaxed) > before_extend);
    let before_compact = events.load(Ordering::Relaxed);
    for i in 0..295 {
        set.remove(&format!("k-{i}"));
    }
    set.compact();
    assert!(events.load(Ordering::Relaxed) > before_compact);
}

#[test]
fn prim2obj_clear_drop_panic_remains_consistent() {
    #[derive(Debug)]
    struct BombOnDrop {
        arm_panic: bool,
        drops: Arc<AtomicUsize>,
    }
    impl Drop for BombOnDrop {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::Relaxed);
            if self.arm_panic {
                panic!("drop boom");
            }
        }
    }

    let drops = Arc::new(AtomicUsize::new(0));
    let mut map = Int2ObjectHashMap::with_capacity(8, 0.65).unwrap();
    map.put(
        1,
        BombOnDrop {
            arm_panic: false,
            drops: Arc::clone(&drops),
        },
    );
    map.put(
        2,
        BombOnDrop {
            arm_panic: true,
            drops: Arc::clone(&drops),
        },
    );
    map.put(
        3,
        BombOnDrop {
            arm_panic: false,
            drops: Arc::clone(&drops),
        },
    );

    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        map.clear();
    }));
    assert!(res.is_err());
    assert!(map.is_empty());
    // Dropping `map` now must not double-drop already-dropped slots.
    drop(map);
    assert_eq!(drops.load(Ordering::Relaxed), 3);
}

#[test]
#[should_panic]
fn direct_buffer_get_string_ascii_len_overflow_panics() {
    let buf = AlignedBuffer::new(16);
    let _ = buf.get_string_ascii_len(usize::MAX - 3, 4);
}

#[test]
#[should_panic]
fn direct_buffer_get_string_without_length_ascii_oob_before_oom() {
    let buf = AlignedBuffer::new(16);
    let _ = buf.get_string_without_length_ascii(0, i32::MAX as usize);
}

#[test]
#[should_panic]
fn direct_buffer_negative_put_natural_int_panics() {
    let mut buf = AlignedBuffer::new(16);
    let _ = buf.put_natural_int_ascii(0, -1);
}

#[test]
#[should_panic]
fn direct_buffer_negative_put_natural_long_panics() {
    let mut buf = AlignedBuffer::new(32);
    let _ = buf.put_natural_long_ascii(0, -1);
}

#[test]
#[should_panic]
fn direct_buffer_put_natural_int_from_end_underflow_panics() {
    let mut buf = AlignedBuffer::new(16);
    let _ = buf.put_natural_int_ascii_from_end(1234, 2);
}

#[test]
fn ascii_encoding_digit_count_and_padded_precheck() {
    assert_eq!(
        AsciiEncoding::digit_count_u64(9_999_999_999_999_999_999),
        19
    );
    assert_eq!(
        AsciiEncoding::digit_count_u64(10_000_000_000_000_000_000),
        20
    );
    assert_eq!(AsciiEncoding::digit_count_u64(u64::MAX), 20);

    let mut dst = *b"XXXX";
    assert!(AsciiEncoding::write_natural_padded_int_ascii(&mut dst, 12345).is_err());
    assert_eq!(&dst, b"XXXX", "destination must not be mutated on Err");

    assert!(std::panic::catch_unwind(|| {
        let mut out = [0u8; 16];
        AsciiEncoding::write_natural_int_ascii(&mut out, -5);
    })
    .is_err());
    assert!(std::panic::catch_unwind(|| {
        let mut out = [0u8; 32];
        AsciiEncoding::write_natural_long_ascii(&mut out, -5);
    })
    .is_err());
}

#[test]
fn bit_util_next_and_to_hex_str_range_overflow_safe() {
    assert_eq!(BitUtil::next(usize::MAX, 8), 0);
    assert_eq!(BitUtil::next(0, 0), 0);
    assert_eq!(BitUtil::to_hex_str_range("abc", 0, usize::MAX), b"616263");
}

#[test]
fn system_util_parse_duration_and_properties_escapes() {
    assert!(SystemUtil::parse_duration("d", "10ss").is_err());
    assert_eq!(
        SystemUtil::parse_duration("d", "10s").unwrap(),
        10_000_000_000
    );

    let mut props = HashMap::new();
    let cfg = "\
        # comment ending in backslash \\\n\
        not_a_continuation = still_parsed\n\
        key\\=eq\\:col = val\\nline\\t\\r\\\\end\\u0041   \n\
        ws.key   hello   \n\
        cont = part1 \\\n\
            part2\\\n\
            part3\n";
    SystemUtil::parse_properties_str(cfg, PropertyAction::Replace, &mut props);
    assert_eq!(props.get("not_a_continuation").unwrap(), "still_parsed");
    assert_eq!(props.get("key=eq:col").unwrap(), "val\nline\t\r\\endA   ");
    assert_eq!(props.get("ws.key").unwrap(), "hello   ");
    assert_eq!(props.get("cont").unwrap(), "part1 part2part3");
}

#[test]
fn expandable_ring_buffer_zero_header_terminates() {
    let mut erb = ExpandableRingBuffer::with_capacity(64, 128).unwrap();
    // Append an 8-byte zeroed payload (frame = 16B: header @ 0..8, zeroed bytes @ 8..16).
    assert!(erb.append_slice(&[0u8; 8]));
    // Scanning from `head_offset = 8` reads zero length and must return Err instead of looping.
    let res = erb.for_each(8, 10, |_, _, _, _| true);
    assert!(matches!(res, Err(AgronaError::InvalidState(_))));
}

#[test]
fn ring_buffer_corrupt_lengths_and_readonly_mmap() {
    // 1. Corrupt length = i32::MAX and 4 on unblock/read do not OOB or underflow.
    let buf = AtomicAlignedBuffer::new(128 + RingBufferDescriptor::TRAILER_LENGTH);
    buf.put_i64_ordered(128 + RingBufferDescriptor::TAIL_POSITION_OFFSET, 16);
    buf.put_i32_ordered(0, i32::MAX);
    buf.put_i32_ordered(4, 1);
    let rb = OneToOneRingBuffer::new(buf).unwrap();
    let read = rb.read_fn(|_, _, _, _| panic!("must not read corrupt record"), 8);
    assert_eq!(read, 0);

    let buf2 = AtomicAlignedBuffer::new(128 + RingBufferDescriptor::TRAILER_LENGTH);
    buf2.put_i64_ordered(128 + RingBufferDescriptor::TAIL_POSITION_OFFSET, 16);
    buf2.put_i32_ordered(0, 4);
    buf2.put_i32_ordered(4, 1);
    let rb2 = ManyToOneRingBuffer::new(buf2).unwrap();
    assert!(!rb2.unblock());

    // 2. commit/abort with i32::MIN rejects cleanly.
    let buf3 = AtomicAlignedBuffer::new(128 + RingBufferDescriptor::TRAILER_LENGTH);
    let rb3 = OneToOneRingBuffer::new(buf3).unwrap();
    let idx = rb3.try_claim(1, 8).unwrap() as usize;
    rb3.buffer().put_i32_ordered(0, i32::MIN);
    assert!(rb3.commit(idx).is_err());
    assert!(rb3.abort(idx).is_err());

    // 3. Read-only MappedFile returns Err for ring buffers.
    let dir = TempDirGuard::new("rb_ro_mmap");
    let path = dir.path().join("rb.dat");
    drop(IoUtil::map_new_file(&path, 128 + RingBufferDescriptor::TRAILER_LENGTH, true).unwrap());
    let ro1 = IoUtil::map_existing_file(&path, MapMode::ReadOnly).unwrap();
    assert!(OneToOneRingBuffer::new(ro1).is_err());
    let ro2 = IoUtil::map_existing_file(&path, MapMode::ReadOnly).unwrap();
    assert!(ManyToOneRingBuffer::new(ro2).is_err());
}

#[test]
fn broadcast_capacity_torn_padding_panic_and_readonly_mmap() {
    // 1. capacity == 8 rejected (`MIN_CAPACITY == 16`).
    let too_small = AtomicAlignedBuffer::new(8 + BroadcastBufferDescriptor::TRAILER_LENGTH);
    assert!(BroadcastTransmitter::new(too_small).is_err());

    // 2. Torn padding header (`PADDING_MSG_TYPE_ID`) + advance tail >= cursor + cap => validate() == false.
    let cap = 64usize;
    let bc_buf = Arc::new(AtomicAlignedBuffer::new(
        cap + BroadcastBufferDescriptor::TRAILER_LENGTH,
    ));
    let mut rx = BroadcastReceiver::new(Arc::clone(&bc_buf)).unwrap();
    bc_buf.put_i32_ordered(4, BroadcastRecord::PADDING_MSG_TYPE_ID);
    bc_buf.put_i32_ordered(0, 16);
    bc_buf.put_i64_ordered(
        cap + BroadcastBufferDescriptor::TAIL_INTENT_COUNTER_OFFSET,
        16,
    );
    bc_buf.put_i64_ordered(cap + BroadcastBufferDescriptor::TAIL_COUNTER_OFFSET, 16);
    // Torn overwrite while cursor is at 0 and tail jumps past cap.
    bc_buf.put_i64_ordered(
        cap + BroadcastBufferDescriptor::TAIL_INTENT_COUNTER_OFFSET,
        cap as i64 + 16,
    );
    assert!(rx.receive_next());
    assert!(!rx.validate());

    // 3. `transmit_with` panic never rewinds `tail_intent_counter`.
    let panicking_buf = Arc::new(AtomicAlignedBuffer::new(
        128 + BroadcastBufferDescriptor::TRAILER_LENGTH,
    ));
    let mut tx = BroadcastTransmitter::new(Arc::clone(&panicking_buf)).unwrap();
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = tx.transmit_with(1, 8, |_, _| panic!("tx writer boom"));
    }));
    assert!(res.is_err());
    assert_eq!(
        panicking_buf.get_i64_volatile(128 + BroadcastBufferDescriptor::TAIL_INTENT_COUNTER_OFFSET),
        16
    );
    assert_eq!(
        panicking_buf.get_i64_volatile(128 + BroadcastBufferDescriptor::TAIL_COUNTER_OFFSET),
        0
    );

    // 4. Read-only MappedFile succeeds for BroadcastReceiver.
    let dir = TempDirGuard::new("bc_ro_mmap");
    let path = dir.path().join("bc.dat");
    drop(
        IoUtil::map_new_file(&path, 128 + BroadcastBufferDescriptor::TRAILER_LENGTH, true).unwrap(),
    );
    let ro = IoUtil::map_existing_file(&path, MapMode::ReadOnly).unwrap();
    let ro_rx = BroadcastReceiver::new(ro).unwrap();
    let mut copy_rx = CopyBroadcastReceiver::new(ro_rx);
    assert_eq!(copy_rx.receive_fn(|_, _, _, _| {}).unwrap(), 0);
}

#[test]
fn distinct_error_log_ascii_and_mixed_dedup() {
    let log = DistinctErrorLog::with_clock_and_charset(
        AtomicAlignedBuffer::new(4096),
        ConstClock(1234),
        ErrorCharset::Ascii,
    )
    .unwrap();
    assert!(log.record_message("héllo"));
    assert!(log.record_with_key(ErrorKey::from_message("dup"), "dup"));
    assert!(log.record_message("dup"));

    let mut seen = Vec::new();
    let entries = ErrorLogReader::read(log.buffer(), 0, |count, _, _, text| {
        seen.push((count, text.to_string()));
    });
    assert_eq!(entries, 2);
    assert_eq!(seen[0], (1, "h?llo".to_string()));
    assert_eq!(seen[1], (2, "dup".to_string()));
}

#[test]
fn concurrent_counters_panic_safety_and_managed_drop() {
    let meta = AtomicAlignedBuffer::new(512 * 4);
    let vals = Arc::new(AtomicAlignedBuffer::new(128 * 4));
    let cc = Arc::new(ConcurrentCountersManager::from_buffers(meta, vals).unwrap());

    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = cc.allocate_with_key("will-panic", 1, |_| panic!("key writer boom"));
    }));
    assert!(res.is_err());

    // Mutex must remain usable and managed counter must free its slot on drop.
    let avail_before = cc.available();
    {
        let c = cc.new_counter_managed("managed").unwrap();
        c.increment();
        assert_eq!(cc.reader().get_counter_value(c.id()).unwrap(), 1);
        assert_eq!(cc.available(), avail_before - 1);
    }
    assert_eq!(cc.available(), avail_before);
}

#[test]
fn mark_file_offsets_readonly_panic_is_active_and_link() {
    assert!(MarkFile::validate_offsets(0, usize::MAX - 7).is_err());

    let dir = TempDirGuard::new("mf_reg");
    let mf_path = dir.path().join("node.mark");
    {
        let mapped = IoUtil::map_new_file(&mf_path, 64, true).unwrap();
        let mf = MarkFile::from_mapped(mapped, 0, 8).unwrap();
        // version == 0 with ACTIVATION_IN_PROGRESS_TIMESTAMP => Ok(true).
        mf.timestamp_release(MarkFile::ACTIVATION_IN_PROGRESS_TIMESTAMP);
        assert!(MarkFile::is_active(mf.buffer(), 0, 8, 1_000, 5_000, &mut |_| Ok(())).unwrap());
        // version == 0 with normal timestamp on static `is_active` => immediate Err.
        mf.timestamp_release(4_500);
        assert!(MarkFile::is_active(mf.buffer(), 0, 8, 1_000, 5_000, &mut |_| Ok(())).is_err());
    }

    // Read-only MappedFile via from_mapped panics cleanly instead of SIGSEGV on signal_ready.
    let ro = IoUtil::map_existing_file(&mf_path, MapMode::ReadOnly).unwrap();
    let ro_mf = MarkFile::from_mapped(ro, 0, 8).unwrap();
    let sig_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        ro_mf.signal_ready(1);
    }));
    assert!(sig_res.is_err());

    // ensure_mark_file_link rejects path traversal and maps non-ASCII to `?`.
    let svc_dir = dir.path().join("svc");
    std::fs::create_dir_all(&svc_dir).unwrap();
    assert!(MarkFile::ensure_mark_file_link(&svc_dir, &mf_path, "../escape").is_err());

    let non_ascii_dir = dir.path().join("café");
    if std::fs::create_dir_all(&non_ascii_dir).is_ok() {
        let target_mark = non_ascii_dir.join("node.mark");
        MarkFile::ensure_mark_file_link(&svc_dir, &target_mark, "mark.lnk").unwrap();
        let content = std::fs::read_to_string(svc_dir.join("mark.lnk")).unwrap();
        assert!(content.is_ascii() && content.ends_with("caf?"), "{content}");
    }
}

#[test]
fn deadline_timer_wheel_reentrant_poll_and_advance_preserve_counts() {
    let mut wheel = DeadlineTimerWheel::new(TimeUnit::Milliseconds, 0, 1, 8).unwrap();
    let t0 = wheel.schedule_timer(0);
    let t1 = wheel.schedule_timer(1);
    let mut seen = Vec::new();
    let mut inner_id = None;

    let expired = wheel.poll(2, 10, |w, _, now, id| {
        seen.push(id);
        if id == t0 {
            // Re-entrant schedule + advance + poll inside active handler.
            inner_id = Some(w.schedule_timer(2));
            w.advance_current_tick_time(now);
            let nested = w.poll(now, 10, |_, _, _, nested_id| {
                seen.push(nested_id);
                true
            });
            assert_eq!(nested, 1);
            // Rejecting t0 afterward restores it cleanly into original slot!
            return false;
        }
        true
    });

    assert!(seen.contains(&t0));
    let id2 = inner_id.unwrap();
    assert!(seen.contains(&id2));
    assert_eq!(expired, 0);
    assert_eq!(wheel.timer_count(), 2);
    assert_ne!(wheel.deadline(t0), DeadlineTimerWheel::NULL_DEADLINE);
    assert_ne!(wheel.deadline(t1), DeadlineTimerWheel::NULL_DEADLINE);
    assert_eq!(wheel.deadline(id2), DeadlineTimerWheel::NULL_DEADLINE);
}

#[test]
fn agent_runner_self_close_retry_panic_and_dynamic_composite_order() {
    // 1. Self-close from inside do_work does not deadlock and on_retry panic does not poison done_lock.
    struct SelfClosingAgent {
        runner_slot: Arc<std::sync::Mutex<Option<Arc<AgentRunner>>>>,
        did_close: Arc<AtomicBool>,
    }
    impl Agent for SelfClosingAgent {
        fn do_work(&mut self) -> Result<i32, AgentError> {
            let guard = self.runner_slot.lock().unwrap().take();
            if let Some(runner) = guard {
                runner.close_with_timeout(Duration::from_millis(50), || {});
                self.did_close.store(true, Ordering::Release);
            }
            Ok(0)
        }
        fn role_name(&self) -> &str {
            "self-close"
        }
    }
    let runner_slot = Arc::new(std::sync::Mutex::new(None));
    let did_close = Arc::new(AtomicBool::new(false));
    let eh = Arc::new(FnErrorHandler::new(|_| {}));
    let runner = Arc::new(
        AgentRunner::start_on_thread(
            SelfClosingAgent {
                runner_slot: Arc::clone(&runner_slot),
                did_close: Arc::clone(&did_close),
            },
            NoOpIdleStrategy,
            eh.clone(),
            None,
        )
        .unwrap(),
    );
    *runner_slot.lock().unwrap() = Some(Arc::clone(&runner));
    while !did_close.load(Ordering::Acquire) {
        std::thread::yield_now();
    }
    runner.close_with_timeout(Duration::from_secs(2), || {});
    assert!(did_close.load(Ordering::Acquire));

    let in_work = Arc::new(AtomicBool::new(false));
    let release = Arc::new(AtomicBool::new(false));
    struct SlowStopAgent {
        in_work: Arc<AtomicBool>,
        release: Arc<AtomicBool>,
    }
    impl Agent for SlowStopAgent {
        fn do_work(&mut self) -> Result<i32, AgentError> {
            self.in_work.store(true, Ordering::Release);
            while !self.release.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(1)
        }
        fn role_name(&self) -> &str {
            "slow-stop"
        }
    }
    let slow_runner = AgentRunner::start_on_thread(
        SlowStopAgent {
            in_work: Arc::clone(&in_work),
            release: Arc::clone(&release),
        },
        NoOpIdleStrategy,
        eh,
        None,
    )
    .unwrap();
    while !in_work.load(Ordering::Acquire) {
        std::thread::yield_now();
    }
    let retry_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        slow_runner.close_with_timeout(Duration::from_millis(2), || panic!("retry boom"));
    }));
    release.store(true, Ordering::Release);
    assert!(retry_res.is_err());
    // Must still close cleanly without PoisonError on done_lock.
    slow_runner.close();
    assert!(slow_runner.is_closed());

    // 2. DynamicCompositeAgent: `has_add_agent_completed()` stays false during child's `on_start()`.
    let mut dca = DynamicCompositeAgent::empty("dca");
    let ctrl = dca.controller();
    dca.on_start().unwrap();
    let observed_in_start = Arc::new(AtomicBool::new(true));
    let obs_clone = Arc::clone(&observed_in_start);
    let ctrl_clone = ctrl.clone();
    struct CheckStartAgent {
        ctrl: agrona::concurrent::DynamicCompositeAgentController,
        observed: Arc<AtomicBool>,
    }
    impl Agent for CheckStartAgent {
        fn on_start(&mut self) -> Result<(), AgentError> {
            self.observed.store(
                self.ctrl.has_add_agent_completed().unwrap(),
                Ordering::SeqCst,
            );
            Ok(())
        }
        fn do_work(&mut self) -> Result<i32, AgentError> {
            Ok(0)
        }
        fn role_name(&self) -> &str {
            "check-start"
        }
    }
    ctrl.try_add(Box::new(CheckStartAgent {
        ctrl: ctrl_clone,
        observed: obs_clone,
    }))
    .unwrap();
    dca.do_work().unwrap();
    assert!(!observed_in_start.load(Ordering::SeqCst));
    assert!(ctrl.has_add_agent_completed().unwrap());
}

#[test]
fn snowflake_timestamp_overflow_returns_err_in_cancellable() {
    let max_ts = (1i64 << 41) - 1;
    let gen = SnowflakeIdGenerator::with_clock(10, 12, 0, 0, ConstClock(max_ts + 1));
    assert!(gen.is_err());

    let clock = Arc::new(std::sync::atomic::AtomicI64::new(max_ts));
    struct SharedClock(Arc<std::sync::atomic::AtomicI64>);
    impl EpochClock for SharedClock {
        fn time(&self) -> i64 {
            self.0.load(Ordering::Relaxed)
        }
    }
    let gen =
        SnowflakeIdGenerator::with_clock(10, 12, 1, 0, SharedClock(Arc::clone(&clock))).unwrap();
    clock.store(max_ts + 1, Ordering::Relaxed);
    let cancel = AtomicBool::new(false);
    assert!(matches!(
        gen.next_id_cancellable(&cancel),
        Err(AgronaError::InvalidState(_))
    ));
}

#[test]
fn io_seek_overflow_data_input_clamp_and_generation_safety() {
    let mut raw = AlignedBuffer::new(64);
    raw.put_bytes(10, b"ABCDEF");
    let mut din = DirectBufferDataInput::with_range(&raw, 10, 6).unwrap();
    assert_eq!(din.offset(), 10);
    assert_eq!(din.read_u8().unwrap(), b'A');
    assert_eq!(din.skip_bytes(-500), -1);
    assert_eq!(din.position(), 0);
    assert_eq!(din.read_u8().unwrap(), b'A');

    let mut is = DirectBufferInputStream::new(&raw);
    assert!(is.seek(SeekFrom::Start(u64::MAX)).is_err());
    assert!(is.seek(SeekFrom::Current(i64::MAX)).is_err());

    let dir = TempDirGuard::new("gen_reg");
    assert!(PackageOutputManager::new(dir.path(), "../escape").is_err());
    let mut pm = PackageOutputManager::new(dir.path(), "ok.pkg").unwrap();
    assert!(pm.create_output("../evil").is_err());
    assert!(pm.create_output("a/b").is_err());
    assert!(SpecialisationGenerator::specialise(
        &[Substitution::new("long", "Long", "Long")],
        "../escape",
        "IntList",
        dir.path(),
        dir.path(),
    )
    .is_err());

    let mut sw = StringWriterOutputManager::new();
    sw.set_package_name("com.example");
    {
        let mut out = sw.create_output("BadUtf8").unwrap();
        out.write_all(&[0xFF, 0xFE, 0xFD]).unwrap();
        assert!(out.flush().is_err());
    }
    assert!(sw.get_source("com.example.BadUtf8").is_none());
}

#[test]
fn mpsc_producers_clone_for_non_clone_item() {
    struct NonClone(i32);

    let (p1, mut c1) = ManyToOneConcurrentArrayQueue::new(8).split();
    let p2 = p1.clone();
    p1.offer(NonClone(1)).ok().unwrap();
    p2.offer(NonClone(2)).ok().unwrap();
    assert_eq!(c1.poll().unwrap().0 + c1.poll().unwrap().0, 3);

    let (lp1, mut lc1) = ManyToOneConcurrentLinkedQueue::new().split();
    let lp2 = lp1.clone();
    lp1.offer(NonClone(10));
    lp2.offer(NonClone(20));
    assert_eq!(lc1.poll().unwrap().0 + lc1.poll().unwrap().0, 30);
}

#[test]
fn shutdown_barrier_remove_skips_handler_on_drop() {
    let ran = Arc::new(AtomicBool::new(false));
    let ran_clone = Arc::clone(&ran);
    let barrier = ShutdownSignalBarrier::with_handler(move || {
        ran_clone.store(true, Ordering::SeqCst);
    });
    barrier.remove();
    drop(barrier);
    ShutdownSignalBarrier::signal_all();
    assert!(!ran.load(Ordering::SeqCst));
}
