use core::time::Duration;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};

use agrona::buffer::{AlignedBuffer, AtomicBuffer, DirectBuffer, ExpandableArrayBuffer};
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
    let buf = AlignedBuffer::new(cap + RingBufferDescriptor::TRAILER_LENGTH);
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
    let buf = AlignedBuffer::new(cap + RingBufferDescriptor::TRAILER_LENGTH);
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
    assert_eq!(
        rb.read_fn(|msg_type, _, _, _| types.push(msg_type), 10),
        1
    );
    assert_eq!(types, vec![12]);
    // ManyToOneRingBuffer zeros freed slots before updating head.
    assert_eq!(rb.buffer().get_i64(base), 0);

    // 3. Wrap with insufficient room still pads end and returns INSUFFICIENT_CAPACITY.
    let rb2 = ManyToOneRingBuffer::new(AlignedBuffer::new(64 + RingBufferDescriptor::TRAILER_LENGTH))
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
    let buf = AlignedBuffer::new(cap + BroadcastBufferDescriptor::TRAILER_LENGTH);
    let view = buf.as_unsafe_buffer();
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
    let mut exp_copy = CopyBroadcastReceiver::with_scratch(
        rx2,
        ExpandableArrayBuffer::with_capacity(2),
    );
    tx.transmit(3, b"12345678").unwrap();
    let mut got_len = 0usize;
    assert_eq!(
        exp_copy
            .receive_fn(|_, _, _, len| got_len = len)
            .unwrap(),
        1
    );
    assert_eq!(got_len, 8);
}

#[test]
fn test_distinct_error_log_and_logging_handler() {
    let clock = CachedEpochClock::new();
    clock.update(100);
    let buf = AlignedBuffer::new(128);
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
        ErrorLogReader::read(log.buffer(), 200, |c, f, l, t| all.push((c, f, l, t.to_string()))),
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
        DistinctErrorLog::with_clock(AlignedBuffer::new(32), SystemEpochClock::INSTANCE).unwrap(),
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
    let values = AlignedBuffer::new(128 * 4);
    let meta = AlignedBuffer::new(512 * 4);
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
    let c_buf = AlignedBuffer::new(128);
    let counter = Arc::new(AtomicCounter::new(c_buf.as_unsafe_buffer(), 0).unwrap());
    let counted_eh = Arc::new(CountedErrorHandler::new(Arc::clone(&eh), Arc::clone(&counter)));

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
    let runner = AgentRunner::start_on_thread(
        HookAgent(flag_c),
        NoOpIdleStrategy,
        Arc::clone(&eh),
        None,
    )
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
    let log = DistinctErrorLog::with_clock(AlignedBuffer::new(4096), &clock).unwrap();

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
    let values_u = AlignedBuffer::new(128 * 2);
    let meta_u = AlignedBuffer::new(512 * 2);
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
    assert_eq!(utf8_mgr.reader().get_counter_label(cid2).unwrap().len(), 379);

    let values_a = AlignedBuffer::new(128 * 2);
    let meta_a = AlignedBuffer::new(512 * 2);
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
    let spsc_rb =
        OneToOneRingBuffer::new(AlignedBuffer::new(64 + RingBufferDescriptor::TRAILER_LENGTH))
            .unwrap();
    assert!(matches!(spsc_rb.commit(9), Err(AgronaError::InvalidArgument(_))));
    assert!(matches!(spsc_rb.abort(9), Err(AgronaError::InvalidArgument(_))));

    let mpsc_rb =
        ManyToOneRingBuffer::new(AlignedBuffer::new(64 + RingBufferDescriptor::TRAILER_LENGTH))
            .unwrap();
    assert!(matches!(mpsc_rb.commit(9), Err(AgronaError::InvalidArgument(_))));
    assert!(matches!(mpsc_rb.abort(9), Err(AgronaError::InvalidArgument(_))));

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
