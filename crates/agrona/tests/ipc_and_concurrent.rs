use core::time::Duration;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};

use agrona::buffer::{AtomicAlignedBuffer, AtomicBuffer, DirectBuffer, ExpandableArrayBuffer};
use agrona::concurrent::broadcast::{
    BroadcastBufferDescriptor, BroadcastReceiver, BroadcastTransmitter, CopyBroadcastReceiver,
};
use agrona::concurrent::errors::{DistinctErrorLog, ErrorKey, ErrorLogReader, LoggingErrorHandler};
use agrona::concurrent::ringbuffer::{
    ManyToOneRingBuffer, OneToOneRingBuffer, RingBuffer, RingBufferDescriptor,
    INSUFFICIENT_CAPACITY,
};
use agrona::concurrent::status::{
    AtomicCounter, AtomicLongPosition, ConcurrentCountersManager, CounterCharset, CountersManager,
    Position, ReadablePosition, StatusIndicator, UnsafeBufferPosition, UnsafeBufferStatusIndicator,
};
use agrona::concurrent::{
    Action, Agent, AgentError, AgentInvoker, AgentRunner, BackoffIdleStrategy, BackoffState,
    BusySpinIdleStrategy, CachedEpochClock, CachedNanoClock, CompositeAgent,
    ControllableIdleStrategy, CountedErrorHandler, DynamicAgentStatus, DynamicCompositeAgent,
    EpochNanoClock, HighResolutionTimer, IdleStrategy, NanoClock, NoOpIdleStrategy, NoOpLock,
    OffsetEpochNanoClock, ShutdownSignalBarrier, SleepingIdleStrategy, SleepingMillisIdleStrategy,
    SnowflakeIdGenerator, SystemEpochClock, SystemNanoClock, ThreadAffinity, YieldingIdleStrategy,
};
use agrona::error::{AgronaError, FnErrorHandler, ThreadAffinityError};

#[test]
fn test_one_to_one_ring_buffer_wrap_claim_controlled_read_and_panic() {
    let cap = 64usize;
    let buf = AtomicAlignedBuffer::new(cap + RingBufferDescriptor::TRAILER_LENGTH);
    let rb = OneToOneRingBuffer::new(buf).unwrap();

    // Write 8 bytes (aligned 16), then try_claim + commit 8 bytes (aligned 16).
    assert!(rb.write(1, &[1u8; 8]).unwrap());
    let idx = rb.try_claim(2, 8).unwrap();
    assert!(idx >= 8);
    rb.commit(idx as usize).unwrap();
    assert!(rb.commit(idx as usize).is_err());

    // try_claim + abort
    let idx2 = rb.try_claim(3, 8).unwrap() as usize;
    rb.abort(idx2).unwrap();
    assert!(rb.abort(idx2).is_err());

    // Controlled read: Commit, Abort, Break, Continue.
    let mut actions = vec![Action::Commit, Action::Abort];
    let mut seen = Vec::new();
    let count = rb.controlled_read_fn(
        |msg_type_id, _buf, _off, len| {
            seen.push((msg_type_id, len));
            actions.remove(0)
        },
        10,
    );
    assert_eq!(count, 1);
    assert_eq!(seen, vec![(1, 8), (2, 8)]);

    // Second message (type 2) was aborted, so still readable; aborted claim (type 3) is skipped.
    let mut seen2 = Vec::new();
    let count2 = rb.read_fn(
        |msg_type_id, _buf, _off, _len| {
            seen2.push(msg_type_id);
        },
        10,
    );
    assert_eq!(count2, 1);
    assert_eq!(seen2, vec![2]);
    assert_eq!(rb.size(), 0);
    assert!(!rb.unblock());

    // Panic during read handler still advances head past consumed bytes!
    assert!(rb.write(5, &[9u8; 8]).unwrap());
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        rb.read_fn(|_, _, _, _| panic!("boom"), 10);
    }));
    assert!(res.is_err());
    assert_eq!(rb.size(), 0);
}

#[test]
fn test_many_to_one_ring_buffer_unblock_and_zeroing() {
    let cap = 64usize;
    let buf = AtomicAlignedBuffer::new(cap + RingBufferDescriptor::TRAILER_LENGTH);
    let rb = ManyToOneRingBuffer::new(buf).unwrap();

    // 1. Unblock uncommitted negative length claim.
    let idx = rb.try_claim(10, 8).unwrap() as usize;
    assert_eq!(rb.read_fn(|_, _, _, _| {}, 10), 0);
    assert!(rb.unblock());
    // Padding record is skipped cleanly on read and head advances!
    assert_eq!(rb.read_fn(|_, _, _, _| {}, 10), 0);
    assert_eq!(rb.consumer_position(), rb.producer_position());
    let _ = idx;

    // 2. Unblock zeroed gap followed by a committed message.
    assert!(rb.write(11, &[1u8; 8]).unwrap());
    assert!(rb.write(12, &[2u8; 8]).unwrap());
    // Simulate a stalled producer that claimed slot 1 (16 bytes at consumer_position) before writing -len:
    let base = rb.consumer_position() as usize & (cap - 1);
    rb.buffer().set_memory_at(base, 16, 0);
    assert!(rb.unblock());
    let mut types = Vec::new();
    assert_eq!(rb.read_fn(|msg_type, _, _, _| types.push(msg_type), 10), 1);
    assert_eq!(types, vec![12]);
    // ManyToOneRingBuffer zeros freed slots before updating head.
    assert_eq!(rb.buffer().get_i64_plain(base), 0);

    // 3. Wrap with insufficient room still pads end and returns INSUFFICIENT_CAPACITY.
    let rb2 = ManyToOneRingBuffer::new(AtomicAlignedBuffer::new(
        64 + RingBufferDescriptor::TRAILER_LENGTH,
    ))
    .unwrap();
    for _ in 0..3 {
        assert!(rb2.write(1, &[0u8; 8]).unwrap()); // 3 * 16 = 48 bytes
    }
    // Consume 0 -> head is at 0, tail at 48, 16B left at end, cannot fit 8B? Wait: 16B fits!
    // Consume 0 -> try 24B (fails max_msg_length=8). Let's read 1st message (16B) and leave 16B?
    // Actually tail=48, head=0, try_claim(1, 8) fits at 48..64.
    assert!(rb2.write(1, &[0u8; 8]).unwrap()); // tail = 64
    assert_eq!(rb2.try_claim(1, 8).unwrap(), INSUFFICIENT_CAPACITY);
}

#[test]
fn test_broadcast_wrap_lapping_and_copy_receiver() {
    let cap = 64usize;
    let buf = AtomicAlignedBuffer::new(cap + BroadcastBufferDescriptor::TRAILER_LENGTH);
    // SAFETY: `buf` lives inside `tx` / test scope and outlives `rx`.
    let view = unsafe { buf.as_unsafe_buffer() };
    let mut tx = BroadcastTransmitter::new(buf).unwrap();
    let rx = BroadcastReceiver::new(view).unwrap();
    let mut copy_rx = CopyBroadcastReceiver::new(rx);

    tx.transmit(1, b"hello").unwrap();
    let mut got = Vec::new();
    assert_eq!(
        copy_rx
            .receive_fn(|t, b, off, len| {
                got.push((t, b.as_slice()[off..off + len].to_vec()));
            })
            .unwrap(),
        1
    );
    assert_eq!(got, vec![(1, b"hello".to_vec())]);

    // Transmit enough messages to wrap and lap receiver!
    for i in 0..10 {
        tx.transmit(2, &[i as u8; 8]).unwrap();
    }
    let err = copy_rx.receive_fn(|_, _, _, _| {}).unwrap_err();
    assert!(matches!(err, AgronaError::InvalidState(_)));
    assert!(copy_rx.receiver().lapped_count() >= 1);

    // Expandable scratch buffer test
    let rx2 = BroadcastReceiver::new(view).unwrap();
    let mut exp_copy =
        CopyBroadcastReceiver::with_scratch(rx2, ExpandableArrayBuffer::with_capacity(2));
    tx.transmit(3, b"12345678").unwrap();
    let mut got_len = 0usize;
    assert_eq!(
        exp_copy.receive_fn(|_, _, _, len| got_len = len).unwrap(),
        1
    );
    assert_eq!(got_len, 8);
}

#[test]
fn test_distinct_error_log_and_logging_handler() {
    let clock = CachedEpochClock::new();
    clock.update(100);
    let buf = AtomicAlignedBuffer::new(128);
    let log = DistinctErrorLog::with_clock(buf, &clock).unwrap();

    assert!(log.record_message("errA"));
    clock.update(200);
    assert!(log.record_message("errA"));
    clock.update(300);
    assert!(log.record_message("errB"));

    assert!(ErrorLogReader::has_errors(log.buffer()));
    let mut entries = Vec::new();
    let count = ErrorLogReader::read(log.buffer(), 250, |obs_count, first_ts, last_ts, text| {
        entries.push((obs_count, first_ts, last_ts, text.to_string()));
    });
    assert_eq!(count, 1);
    assert_eq!(entries, vec![(1, 300, 300, "errB".to_string())]);

    // Exact arg order (count, first, last, text) & inclusive since_timestamp.
    let mut all = Vec::new();
    assert_eq!(
        ErrorLogReader::read(log.buffer(), 200, |c, f, l, t| all.push((
            c,
            f,
            l,
            t.to_string()
        ))),
        2
    );
    assert_eq!(all[0], (2, 100, 200, "errA".to_string()));

    // Overflow & closed logging error handler
    let overflow = Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    struct SharedWriter(Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for SharedWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    use agrona::error::ErrorHandler;
    let handler = LoggingErrorHandler::with_overflow_writer(
        DistinctErrorLog::with_clock(AtomicAlignedBuffer::new(32), SystemEpochClock::INSTANCE)
            .unwrap(),
        Box::new(SharedWriter(Arc::clone(&overflow))),
    );
    let sample_err = std::io::Error::other("too long for 32 byte buffer!");
    handler.on_error(&sample_err);
    assert!(String::from_utf8_lossy(&overflow.lock().unwrap()).contains("error log is full"));
    handler.close();
    handler.on_error(&sample_err);
    assert!(String::from_utf8_lossy(&overflow.lock().unwrap()).contains("error log is closed"));
}

#[test]
fn test_counters_positions_and_status_indicators() {
    let values = AtomicAlignedBuffer::new(128 * 4);
    let meta = AtomicAlignedBuffer::new(512 * 4);
    let clock = CachedEpochClock::new();
    clock.update(1_000);

    let mut mgr =
        CountersManager::with_clock(meta, values, CounterCharset::Utf8, &clock, 100).unwrap();
    assert_eq!(mgr.capacity(), 4);
    assert_eq!(mgr.available(), 4);

    let id0 = mgr.allocate_with_type(10, "first").unwrap();
    mgr.set_counter_registration_id(id0, 555).unwrap();
    mgr.set_counter_value(id0, 42).unwrap();
    mgr.append_to_label(id0, "-ext").unwrap();
    assert_eq!(mgr.reader().get_counter_label(id0).unwrap(), "first-ext");
    assert_eq!(mgr.reader().find_by_registration_id(555), id0);
    assert_eq!(
        mgr.reader().find_by_type_id_and_registration_id(10, 555),
        id0
    );
    assert!(mgr.append_to_label(999, "bad").is_err());
    assert!(mgr.set_counter_key(id0, &[0u8; 113]).is_err());

    // Free and verify reuse deadline boundary `now >= deadline` + reset of reg/owner/ref/value.
    mgr.free(id0).unwrap();
    assert_eq!(mgr.available(), 3); // deadline = 1100, now = 1000
    clock.update(1_100);
    assert_eq!(mgr.available(), 4);
    let reused = mgr.allocate("reused").unwrap();
    assert_eq!(reused, id0);
    assert_eq!(mgr.reader().get_counter_value(reused).unwrap(), 0);
    assert_eq!(mgr.reader().get_counter_registration_id(reused).unwrap(), 0);

    // ConcurrentCountersManager
    let cmgr = ConcurrentCountersManager::new(mgr).unwrap();
    let id1 = cmgr.allocate("concurrent").unwrap();
    cmgr.set_counter_value(id1, 77).unwrap();
    assert_eq!(cmgr.reader().get_counter_value(id1).unwrap(), 77);

    // AtomicCounter, UnsafeBufferPosition, AtomicLongPosition, UnsafeBufferStatusIndicator
    let v_view = unsafe {
        agrona::buffer::UnsafeBuffer::from_raw_parts(
            cmgr.reader().values_buffer().raw_ptr(),
            cmgr.reader().values_buffer().capacity(),
        )
    };
    let ac = AtomicCounter::new(v_view, id1).unwrap();
    assert_eq!(ac.get(), 77);
    assert_eq!(ac.increment(), 77);
    assert_eq!(ac.get(), 78);
    assert!(ac.propose_max_release(100));
    assert!(!ac.propose_max_release(50));

    let pos = UnsafeBufferPosition::new(v_view, id1).unwrap();
    pos.set_volatile(200);
    assert_eq!(pos.get_volatile(), 200);
    assert!(pos.propose_max_release(300));

    let al_pos = AtomicLongPosition::new(5);
    assert!(al_pos.propose_max(10));
    assert_eq!(al_pos.get_volatile(), 10);

    let si = UnsafeBufferStatusIndicator::new(v_view, 2).unwrap();
    si.set_volatile(ControllableIdleStrategy::<UnsafeBufferStatusIndicator>::BUSY_SPIN as i64);
    let mut cis = ControllableIdleStrategy::new(si);
    cis.idle(0);
    cis.idle(1);
}

#[test]
fn test_clocks_idle_strategies_snowflake_affinity_and_agents() {
    let nano = SystemNanoClock::INSTANCE.nano_time();
    assert!(SystemNanoClock::INSTANCE.nano_time() >= nano);
    let _ = CachedNanoClock::new();

    let offset_clock = OffsetEpochNanoClock::new();
    let t1 = offset_clock.nano_time();
    let t2 = offset_clock.nano_time();
    assert!(t2 >= t1);

    // Zero resample interval must resample without stack overflow.
    let zero_interval_clock = OffsetEpochNanoClock::with_params(10, 1_000, 0);
    assert!(zero_interval_clock.nano_time() > 0);

    HighResolutionTimer::enable();
    assert!(HighResolutionTimer::is_enabled());
    HighResolutionTimer::disable();
    assert!(!HighResolutionTimer::is_enabled());

    // Idle strategies + exact BackoffIdleStrategy transitions.
    assert_eq!(NoOpIdleStrategy::INSTANCE.alias(), "noop");
    assert_eq!(BusySpinIdleStrategy::INSTANCE.alias(), "spin");
    assert_eq!(YieldingIdleStrategy::INSTANCE.alias(), "yield");
    let mut sleep_ns = SleepingIdleStrategy::with_period_ns(1);
    sleep_ns.idle(0);
    let mut sleep_ms = SleepingMillisIdleStrategy::with_period_ms(0);
    sleep_ms.idle(0);

    let mut backoff = BackoffIdleStrategy::with_params(2, 1, 10, 100);
    assert_eq!(backoff.state(), BackoffState::NotIdle);
    backoff.idle(0);
    assert_eq!(backoff.state(), BackoffState::Spinning);
    backoff.idle(0);
    backoff.idle(0);
    assert_eq!(backoff.state(), BackoffState::Yielding);
    backoff.idle(0);
    backoff.idle(0);
    assert_eq!(backoff.state(), BackoffState::Parking);
    backoff.idle(1);
    assert_eq!(backoff.state(), BackoffState::NotIdle);

    // Park doubling stays valid up to max_park_period_ns = u64::MAX without overflow.
    let mut max_backoff = BackoffIdleStrategy::with_params(0, 0, 1, u64::MAX);
    for _ in 0..8 {
        max_backoff.idle(0);
    }
    assert_eq!(max_backoff.state(), BackoffState::Parking);

    // SnowflakeIdGenerator: now == offset gives seq == 1, backwards clock increments seq.
    let clock = CachedEpochClock::new();
    clock.update(1_000);
    let sf = SnowflakeIdGenerator::with_clock(10, 2, 7, 1_000, &clock).unwrap();
    let id1 = sf.next_id();
    assert_eq!(sf.extract_sequence(id1), 1);
    clock.update(900); // backwards!
    let id2 = sf.next_id();
    assert_eq!(sf.extract_sequence(id2), 2);
    let cancel = AtomicBool::new(true);
    // max_sequence is 3; next call gets seq 3, then next spins and hits cancel.
    assert_eq!(sf.extract_sequence(sf.next_id()), 3);
    assert!(sf.next_id_cancellable(&cancel).is_err());

    // ThreadAffinity on macOS returns Unsupported.
    if !ThreadAffinity::is_supported() {
        assert!(matches!(
            ThreadAffinity::get_affinity(0),
            Err(ThreadAffinityError::Unsupported)
        ));
    }

    // ShutdownSignalBarrier & NoOpLock & CountedErrorHandler
    assert!(NoOpLock::INSTANCE.try_lock());
    let b = ShutdownSignalBarrier::new();
    b.signal();
    b.await_signal();
    assert!(b.await_timeout(Duration::from_millis(10)));
    b.close();

    // AgentInvoker, AgentRunner (#413), CompositeAgent, DynamicCompositeAgent
    let errs = Arc::new(AtomicUsize::new(0));
    let errs_c = Arc::clone(&errs);
    let eh: Arc<dyn agrona::error::ErrorHandler> = Arc::new(FnErrorHandler::new(move |_| {
        errs_c.fetch_add(1, Ordering::Relaxed);
    }));
    let c_buf = AtomicAlignedBuffer::new(128);
    // SAFETY: `c_buf` outlives `counter`.
    let counter = Arc::new(AtomicCounter::new(unsafe { c_buf.as_unsafe_buffer() }, 0).unwrap());
    let counted_eh = Arc::new(CountedErrorHandler::new(
        Arc::clone(&eh),
        Arc::clone(&counter),
    ));

    struct TermAgent;
    impl Agent for TermAgent {
        fn do_work(&mut self) -> Result<i32, AgentError> {
            Err(AgentError::termination(true, "done"))
        }
        fn role_name(&self) -> &str {
            "term"
        }
    }
    let mut inv = AgentInvoker::new(counted_eh, Some(Arc::clone(&counter)), TermAgent);
    inv.start();
    assert!(inv.is_running());
    inv.invoke();
    assert!(inv.is_closed());
    assert_eq!(counter.get(), 0); // Expected termination does NOT increment error counter.

    // AgentRunner commit #413: closed state only transitions AFTER on_close returns.
    let closed_inside_on_close = Arc::new(AtomicBool::new(true));
    let flag_c = Arc::clone(&closed_inside_on_close);
    struct HookAgent(Arc<AtomicBool>);
    impl Agent for HookAgent {
        fn do_work(&mut self) -> Result<i32, AgentError> {
            Err(AgentError::termination(true, "exit"))
        }
        fn on_close(&mut self) -> Result<(), AgentError> {
            self.0.store(false, Ordering::SeqCst);
            Ok(())
        }
        fn role_name(&self) -> &str {
            "runner-test"
        }
    }
    let runner =
        AgentRunner::start_on_thread(HookAgent(flag_c), NoOpIdleStrategy, Arc::clone(&eh), None)
            .unwrap();
    runner.close();
    assert!(runner.is_closed());
    assert!(!closed_inside_on_close.load(Ordering::SeqCst));

    // CompositeAgent + DynamicCompositeAgent
    struct CountAgent(&'static str, Arc<AtomicUsize>);
    impl Agent for CountAgent {
        fn do_work(&mut self) -> Result<i32, AgentError> {
            self.1.fetch_add(1, Ordering::Relaxed);
            Ok(1)
        }
        fn role_name(&self) -> &str {
            self.0
        }
    }
    let ticks = Arc::new(AtomicUsize::new(0));
    let mut comp = CompositeAgent::new(vec![
        Box::new(CountAgent("a", Arc::clone(&ticks))),
        Box::new(CountAgent("b", Arc::clone(&ticks))),
    ])
    .unwrap();
    assert_eq!(comp.role_name(), "[a,b]");
    assert_eq!(comp.do_work().unwrap(), 2);

    let mut dyn_comp = DynamicCompositeAgent::new("dyn", vec![]);
    assert_eq!(dyn_comp.status(), DynamicAgentStatus::Init);
    dyn_comp.on_start().unwrap();
    assert_eq!(dyn_comp.status(), DynamicAgentStatus::Active);
    let id = dyn_comp
        .try_add(Box::new(CountAgent("c", Arc::clone(&ticks))))
        .unwrap()
        .unwrap();
    assert_eq!(dyn_comp.do_work().unwrap(), 1);
    assert!(dyn_comp.has_add_agent_completed().unwrap());
    assert!(dyn_comp.try_remove(id).unwrap());
    assert_eq!(dyn_comp.do_work().unwrap(), 0);
    assert!(dyn_comp.has_remove_agent_completed().unwrap());
    dyn_comp.on_close().unwrap();
    assert_eq!(dyn_comp.status(), DynamicAgentStatus::Closed);
}

#[test]
fn test_error_log_counters_ring_alignment_and_agent_close_barrier() {
    // 1. DistinctErrorLog dedup across record / record_message / record_with_key + small & large reader records
    let clock = CachedEpochClock::new();
    clock.update(10);
    let log = DistinctErrorLog::with_clock(AtomicAlignedBuffer::new(4096), &clock).unwrap();

    assert!(log.record_message("small-msg"));
    clock.update(20);
    assert!(log.record_with_key(ErrorKey::from_message("small-msg"), "small-msg"));

    let large_msg = "L".repeat(1200);
    clock.update(30);
    assert!(log.record_message(&large_msg));
    clock.update(40);
    assert!(log.record_message(&large_msg));

    let fixed_err = std::io::Error::other("io-boom");
    for ts in [50, 60] {
        clock.update(ts);
        // Same call-site line inside loop deduplicates without reformatting.
        assert!(log.record(&fixed_err));
    }

    let mut read_back = Vec::new();
    let n = ErrorLogReader::read(log.buffer(), 0, |count, first_ts, last_ts, text| {
        read_back.push((count, first_ts, last_ts, text.len(), text.starts_with('L')));
    });
    assert_eq!(n, 3);
    assert_eq!(read_back[0], (2, 10, 20, "small-msg".len(), false));
    assert_eq!(read_back[1], (2, 30, 40, 1200, true));
    assert_eq!(read_back[2].0, 2);
    assert_eq!((read_back[2].1, read_back[2].2), (50, 60));

    // 2. CountersManager 380B UTF-8 char-boundary truncation & ASCII charset for_each*
    let values_u = AtomicAlignedBuffer::new(128 * 2);
    let meta_u = AtomicAlignedBuffer::new(512 * 2);
    let mut utf8_mgr =
        CountersManager::with_clock(meta_u, values_u, CounterCharset::Utf8, &clock, 100).unwrap();
    // 379 ASCII bytes + 1 two-byte UTF-8 char ('é' = 2B) => 381B -> truncated cleanly at char boundary 379.
    let mut long_utf8 = "a".repeat(379);
    long_utf8.push('é');
    let cid = utf8_mgr.allocate(&long_utf8).unwrap();
    let got_label = utf8_mgr.reader().get_counter_label(cid).unwrap();
    assert_eq!(got_label.len(), 379);
    let cid2 = utf8_mgr.allocate("base").unwrap();
    let mut append_suffix = "b".repeat(375);
    append_suffix.push('é'); // 375 + 2 + 4 = 381 -> cap 376 => truncated at 375
    utf8_mgr.append_to_label(cid2, &append_suffix).unwrap();
    assert_eq!(
        utf8_mgr.reader().get_counter_label(cid2).unwrap().len(),
        379
    );

    let values_a = AtomicAlignedBuffer::new(128 * 2);
    let meta_a = AtomicAlignedBuffer::new(512 * 2);
    let mut ascii_mgr =
        CountersManager::with_clock(meta_a, values_a, CounterCharset::Ascii, &clock, 100).unwrap();
    let aid = ascii_mgr.allocate_with_type(77, "cpu-é").unwrap();
    ascii_mgr.set_counter_value(aid, 99).unwrap();
    ascii_mgr.set_counter_key(aid, b"k1").unwrap();

    let mut seen_for_each = Vec::new();
    ascii_mgr
        .reader()
        .for_each(|id, lbl| seen_for_each.push((id, lbl.to_string())));
    assert_eq!(seen_for_each, vec![(aid, "cpu-?".to_string())]);

    let mut seen_vals = Vec::new();
    ascii_mgr
        .reader()
        .for_each_value(|val, id, lbl| seen_vals.push((val, id, lbl.to_string())));
    assert_eq!(seen_vals, vec![(99, aid, "cpu-?".to_string())]);

    let mut seen_meta = Vec::new();
    ascii_mgr
        .reader()
        .for_each_metadata(|id, ty, key_buf, lbl| {
            seen_meta.push((id, ty, key_buf.get_u8(0), lbl.to_string()));
        });
    assert_eq!(seen_meta, vec![(aid, 77, b'k', "cpu-?".to_string())]);

    // 3. Unaligned ring buffer commit(9) / abort(9) rejected cleanly without UB
    let spsc_rb = OneToOneRingBuffer::new(AtomicAlignedBuffer::new(
        64 + RingBufferDescriptor::TRAILER_LENGTH,
    ))
    .unwrap();
    assert!(matches!(
        spsc_rb.commit(9),
        Err(AgronaError::InvalidArgument(_))
    ));
    assert!(matches!(
        spsc_rb.abort(9),
        Err(AgronaError::InvalidArgument(_))
    ));

    let mpsc_rb = ManyToOneRingBuffer::new(AtomicAlignedBuffer::new(
        64 + RingBufferDescriptor::TRAILER_LENGTH,
    ))
    .unwrap();
    assert!(matches!(
        mpsc_rb.commit(9),
        Err(AgronaError::InvalidArgument(_))
    ));
    assert!(matches!(
        mpsc_rb.abort(9),
        Err(AgronaError::InvalidArgument(_))
    ));

    // 4. AgentRunner commit #413: is_closed() stays false while inside on_close()
    let enter_close = Arc::new(Barrier::new(2));
    let exit_close = Arc::new(Barrier::new(2));
    struct CloseBarrierAgent {
        enter: Arc<Barrier>,
        exit: Arc<Barrier>,
    }
    impl Agent for CloseBarrierAgent {
        fn do_work(&mut self) -> Result<i32, AgentError> {
            Err(AgentError::termination(true, "stop"))
        }
        fn on_close(&mut self) -> Result<(), AgentError> {
            self.enter.wait();
            self.exit.wait();
            Ok(())
        }
        fn role_name(&self) -> &str {
            "close-barrier"
        }
    }
    let eh = Arc::new(FnErrorHandler::new(|_| {}));
    let runner = AgentRunner::start_on_thread(
        CloseBarrierAgent {
            enter: Arc::clone(&enter_close),
            exit: Arc::clone(&exit_close),
        },
        NoOpIdleStrategy,
        eh,
        None,
    )
    .unwrap();
    enter_close.wait();
    assert!(
        !runner.is_closed(),
        "is_closed() must remain false while agent.on_close() is executing"
    );
    exit_close.wait();
    runner.close();
    assert!(runner.is_closed());
}

#[test]
fn test_phase5_queues_agent_runner_and_error_log() {
    use agrona::concurrent::errors::{ErrorCharset, ErrorConsumer};
    use agrona::concurrent::queues::{
        ManyToManyConcurrentArrayQueue, ManyToOneConcurrentArrayQueue, OneToOneConcurrentArrayQueue,
    };

    // 1. SPSC partial drain_unchecked updates tail_cache so subsequent poll_unchecked succeeds.
    let mut spsc = OneToOneConcurrentArrayQueue::new(8);
    for i in 0..5 {
        spsc.offer(i).unwrap();
    }
    let mut drained = Vec::new();
    let n = unsafe { spsc.drain_unchecked(|v| drained.push(v), 2) };
    assert_eq!(n, 2);
    assert_eq!(drained, vec![0, 1]);
    assert_eq!(spsc.poll(), Some(2));
    assert_eq!(spsc.poll(), Some(3));
    assert_eq!(spsc.poll(), Some(4));
    assert_eq!(spsc.poll(), None);

    // 2. MPSC wrap-around near-empty offer/poll & batched drain_unchecked.
    let mut mpsc = ManyToOneConcurrentArrayQueue::new(4);
    for round in 0..10 {
        assert!(mpsc.offer(round).is_ok());
        assert_eq!(mpsc.poll(), Some(round));
    }
    for i in 0..4 {
        mpsc.offer(i).unwrap();
    }
    let mut mpsc_drained = Vec::new();
    assert_eq!(
        unsafe { mpsc.drain_unchecked(|v| mpsc_drained.push(v), 3) },
        3
    );
    assert_eq!(mpsc_drained, vec![0, 1, 2]);
    assert_eq!(mpsc.poll(), Some(3));

    // 3. MPMC peek, clear_shared, drain_all_shared, drain_to_shared
    let mut mpmc = ManyToManyConcurrentArrayQueue::new(16);
    mpmc.offer(10).unwrap();
    mpmc.offer(20).unwrap();
    mpmc.offer(30).unwrap();
    assert_eq!(mpmc.peek(), Some(&10));
    let mut target = Vec::new();
    assert_eq!(mpmc.drain_to_shared(&mut target, 2), 2);
    assert_eq!(target, vec![10, 20]);
    let mut rest = Vec::new();
    assert_eq!(mpmc.drain_all_shared(|v| rest.push(v)), 1);
    assert_eq!(rest, vec![30]);
    mpmc.offer(99).unwrap();
    assert_eq!(mpmc.clear_shared(), 1);
    assert!(mpmc.is_empty());

    // 4. DistinctErrorLog with ErrorCharset + ErrorConsumer + key collision guard
    let clock = Arc::new(CachedEpochClock::new());
    clock.update(500);
    let err_log = DistinctErrorLog::with_clock_and_charset(
        AtomicAlignedBuffer::new(2048),
        Arc::clone(&clock),
        ErrorCharset::Ascii,
    )
    .unwrap();
    assert!(err_log.record_message("boom-1"));
    assert!(err_log.record_message("boom-1"));
    #[derive(Debug)]
    struct CustomErr;
    impl core::fmt::Display for CustomErr {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            f.write_str("boom-1")
        }
    }
    impl std::error::Error for CustomErr {}
    assert!(err_log.record(&CustomErr));

    struct VecConsumer<'a>(&'a mut Vec<(i32, i64, i64, String)>);
    impl ErrorConsumer for VecConsumer<'_> {
        fn accept(&mut self, count: i32, first_ts: i64, last_ts: i64, encoded_error: &str) {
            self.0
                .push((count, first_ts, last_ts, encoded_error.to_string()));
        }
    }
    let mut vc_out = Vec::new();
    let entries = ErrorLogReader::read_with_consumer(err_log.buffer(), 0, VecConsumer(&mut vc_out));
    assert_eq!(entries, 2);
    assert_eq!(vc_out[0].0, 2);
    assert_eq!(vc_out[0].3, "boom-1");
    assert_eq!(vc_out[1].0, 1);

    // 5. AgentRunner panic in on_close still marks is_closed + DynamicCompositeAgentController
    struct PanicCloseAgent;
    impl Agent for PanicCloseAgent {
        fn do_work(&mut self) -> Result<i32, AgentError> {
            Err(AgentError::termination(true, "stop"))
        }
        fn on_close(&mut self) -> Result<(), AgentError> {
            panic!("boom on close");
        }
        fn role_name(&self) -> &str {
            "panic-close"
        }
    }
    let eh = Arc::new(FnErrorHandler::new(|_| {}));
    let panic_runner =
        AgentRunner::start_on_thread(PanicCloseAgent, NoOpIdleStrategy, eh.clone(), None).unwrap();
    panic_runner.close();
    assert!(panic_runner.is_closed());

    let mut dca = DynamicCompositeAgent::empty("dyn");
    let ctrl = dca.controller();
    assert_eq!(ctrl.status(), DynamicAgentStatus::Init);
    assert!(dca.initial_agent_ids().is_empty());
    dca.on_start().unwrap();
    assert_eq!(ctrl.status(), DynamicAgentStatus::Active);
    struct Child;
    impl Agent for Child {
        fn do_work(&mut self) -> Result<i32, AgentError> {
            Ok(1)
        }
        fn role_name(&self) -> &str {
            "child"
        }
    }
    let id = ctrl.try_add(Box::new(Child)).unwrap().unwrap();
    assert_eq!(dca.do_work().unwrap(), 1);
    assert!(ctrl.has_add_agent_completed().unwrap());
    assert!(ctrl.try_remove(id).unwrap());
    let _ = dca.do_work().unwrap();
    assert!(ctrl.has_remove_agent_completed().unwrap());
    dca.on_close().unwrap();
    assert_eq!(ctrl.status(), DynamicAgentStatus::Closed);
}

#[test]
fn test_aeron_enablers_cnc_slice_claim_guard_broadcast_and_counters() {
    use agrona::buffer::BufferSlice;
    use agrona::concurrent::errors::DistinctErrorLog;
    use agrona::IoUtil;

    // 1. Partition one shared MappedFile into cnc-style regions using BufferSlice with zero unsafe.
    let dir = std::env::temp_dir().join(format!("agrona_cnc_slice_{}", std::process::id()));
    let _ = IoUtil::delete(&dir, true);
    std::fs::create_dir_all(&dir).unwrap();
    let cnc_path = dir.join("cnc.dat");

    let ring_len = 1024 + RingBufferDescriptor::TRAILER_LENGTH;
    let bcast_len = 1024 + BroadcastBufferDescriptor::TRAILER_LENGTH;
    let meta_len = 512 * 8;
    let vals_len = 128 * 8;
    let err_len = 1024;
    let total_len = ring_len + bcast_len + meta_len + vals_len + err_len;

    let mapped = Arc::new(IoUtil::map_new_file(&cnc_path, total_len, true).unwrap());
    let ring_buf = BufferSlice::new(Arc::clone(&mapped), 0, ring_len).unwrap();
    let bcast_buf = BufferSlice::new(Arc::clone(&mapped), ring_len, bcast_len).unwrap();
    let meta_buf = BufferSlice::new(Arc::clone(&mapped), ring_len + bcast_len, meta_len).unwrap();
    let vals_buf = BufferSlice::new(
        Arc::clone(&mapped),
        ring_len + bcast_len + meta_len,
        vals_len,
    )
    .unwrap();
    let err_buf = BufferSlice::new(
        Arc::clone(&mapped),
        ring_len + bcast_len + meta_len + vals_len,
        err_len,
    )
    .unwrap();

    // 2. RAII RingBufferClaim commit(), abort(), and Drop auto-abort across SPSC and MPSC rings
    let spsc = OneToOneRingBuffer::new(ring_buf.clone()).unwrap();
    {
        let claim = spsc.try_claim_guard(1, 16).unwrap().unwrap();
        claim.set_memory(0, 16, 0xEE).unwrap();
        // Dropped without commit -> auto-aborts cleanly!
    }
    assert_eq!(
        spsc.read_fn(|_, _, _, _| panic!("unexpected committed msg"), 8),
        0
    );

    let claim = spsc.try_claim_guard(10, 8).unwrap().unwrap();
    assert_eq!(claim.len(), 8);
    assert!(!claim.is_empty());
    claim.put_bytes(0, b"cmd-ok!!").unwrap();
    claim.commit().unwrap();

    let mut seen_ring = Vec::new();
    spsc.read_fn(
        |ty, buf, off, len| seen_ring.push((ty, buf.as_slice()[off..off + len].to_vec())),
        4,
    );
    assert_eq!(seen_ring, vec![(10, b"cmd-ok!!".to_vec())]);

    let mpsc = ManyToOneRingBuffer::new(AtomicAlignedBuffer::new(ring_len)).unwrap();
    let mpsc_abort = mpsc.try_claim_guard(2, 4).unwrap().unwrap();
    mpsc_abort.abort().unwrap();
    let mpsc_commit = mpsc.try_claim_guard(3, 4).unwrap().unwrap();
    mpsc_commit.put_bytes(0, b"mpsc").unwrap();
    mpsc_commit.commit().unwrap();
    let mut mpsc_seen = 0usize;
    mpsc.read_fn(
        |ty, _, _, len| {
            if ty == 3 {
                mpsc_seen += len
            }
        },
        4,
    );
    assert_eq!(mpsc_seen, 4);

    // 3. Zero-copy BroadcastTransmitter::transmit_with
    let mut tx = BroadcastTransmitter::new(bcast_buf.clone()).unwrap();
    let mut copy_rx = CopyBroadcastReceiver::new(BroadcastReceiver::new(bcast_buf).unwrap());
    tx.transmit_with(12, 9, |b, off| b.put_bytes_relaxed(off, b"zero-copy"))
        .unwrap();
    let mut got_bc = Vec::new();
    assert_eq!(
        copy_rx
            .receive_fn(|ty, b, off, len| got_bc.push((ty, b.as_slice()[off..off + len].to_vec())))
            .unwrap(),
        1
    );
    assert_eq!(got_bc, vec![(12, b"zero-copy".to_vec())]);

    // 4. CountersReader type/key filters, new_position*, and ConcurrentCountersManager helpers
    let mut mgr = CountersManager::new(meta_buf, vals_buf).unwrap();
    let p0 = mgr
        .new_position_with_key("pub-lmt", 101, |k| {
            k[0..4].copy_from_slice(&42i32.to_le_bytes());
        })
        .unwrap();
    p0.set_release(1024);
    let _p1 = mgr.new_position("sub-pos").unwrap();
    let p2 = mgr.new_position_with_type(101, "snd-pos").unwrap();
    p2.set_release(512);

    let mut matched = Vec::new();
    mgr.reader()
        .for_each_with_type_id(101, |id, _key, lbl| matched.push((id, lbl.to_string())));
    assert_eq!(
        matched,
        vec![
            (p0.id(), "pub-lmt".to_string()),
            (p2.id(), "snd-pos".to_string())
        ]
    );
    assert_eq!(
        mgr.reader()
            .find_by_type_id_and_key(101, |k| k.get_i32(0) == 42),
        p0.id()
    );

    let cc = ConcurrentCountersManager::new(mgr).unwrap();
    let c3 = cc.new_counter("concurrent-ctr").unwrap();
    c3.increment();
    assert_eq!(cc.reader().get_counter_value(c3.id()).unwrap(), 1);
    let c4 = cc
        .new_position_with_key("cc-pos", 202, |k| k[0] = 0xAA)
        .unwrap();
    c4.set_release(77);
    assert_eq!(cc.reader().get_counter_value(c4.id()).unwrap(), 77);

    let err_log = DistinctErrorLog::new(err_buf).unwrap();
    assert!(err_log.record_message("cnc-err"));

    drop(err_log);
    drop(tx);
    drop(copy_rx);
    drop(spsc);
    drop(c3);
    drop(c4);
    drop(p0);
    drop(_p1);
    drop(p2);
    drop(cc);
    drop(mapped);
    let _ = IoUtil::delete(&dir, true);
}
