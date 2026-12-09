use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;

use agrona::buffer::{AtomicAlignedBuffer, AtomicBuffer, DirectBuffer};
use agrona::concurrent::broadcast::{
    BroadcastBufferDescriptor, BroadcastReceiver, BroadcastTransmitter, CopyBroadcastReceiver,
};
use agrona::concurrent::clocks::EpochClock;
use agrona::concurrent::errors::{DistinctErrorLog, ErrorLogReader};
use agrona::concurrent::queues::{
    ManyToManyConcurrentArrayQueue, ManyToOneConcurrentArrayQueue, ManyToOneConcurrentLinkedQueue,
    OneToOneConcurrentArrayQueue,
};
use agrona::concurrent::ringbuffer::{
    ManyToOneRingBuffer, OneToOneRingBuffer, RingBuffer, RingBufferDescriptor,
};
use agrona::concurrent::status::{ConcurrentCountersManager, CounterCharset, CountersManager};
use agrona::concurrent::SnowflakeIdGenerator;
use agrona::error::AgronaError;

struct PanicFlag<'a>(&'a AtomicBool);
impl Drop for PanicFlag<'_> {
    fn drop(&mut self) {
        if thread::panicking() {
            self.0.store(true, Ordering::Release);
        }
    }
}

const ITERATIONS: usize = 500;

struct AtomicTickClock(AtomicI64);
impl EpochClock for AtomicTickClock {
    fn time(&self) -> i64 {
        self.0.fetch_add(1, Ordering::SeqCst)
    }
}

struct ConstClock(i64);
impl EpochClock for ConstClock {
    fn time(&self) -> i64 {
        self.0
    }
}

// =============================================================================
// 1. SnowflakeIdGeneratorTests (3 JCStress tests + sustained uniqueness stress)
// =============================================================================

#[test]
fn jcstress_snowflake_uniqueness_test() {
    let gen = Arc::new(SnowflakeIdGenerator::new(3).unwrap());
    for _ in 0..ITERATIONS {
        let b = Arc::new(Barrier::new(2));
        let g1 = Arc::clone(&gen);
        let b1 = Arc::clone(&b);
        let t1 = thread::spawn(move || {
            b1.wait();
            g1.next_id()
        });
        b.wait();
        let v2 = gen.next_id();
        let v1 = t1.join().unwrap();
        assert_ne!(v1, v2, "Snowflake IDs collided: {v1}");
    }
}

#[test]
fn jcstress_snowflake_advance_clock_test() {
    for _ in 0..ITERATIONS {
        let gen = Arc::new(
            SnowflakeIdGenerator::with_clock(0, 0, 0, 0, AtomicTickClock(AtomicI64::new(0)))
                .unwrap(),
        );
        let b = Arc::new(Barrier::new(2));
        let g1 = Arc::clone(&gen);
        let b1 = Arc::clone(&b);
        let t1 = thread::spawn(move || {
            b1.wait();
            g1.next_id()
        });
        b.wait();
        let r2 = gen.next_id();
        let r1 = t1.join().unwrap();
        assert!(
            matches!(
                (r1, r2),
                (1, 2) | (2, 1) | (1, 3) | (3, 1) | (2, 3) | (3, 2)
            ),
            "forbidden AdvanceClock outcome: ({r1}, {r2})"
        );
    }
}

#[test]
fn jcstress_snowflake_increment_sequence_test() {
    for _ in 0..ITERATIONS {
        let gen = Arc::new(SnowflakeIdGenerator::with_clock(0, 2, 0, 0, ConstClock(0)).unwrap());
        let b = Arc::new(Barrier::new(2));
        let g1 = Arc::clone(&gen);
        let b1 = Arc::clone(&b);
        let t1 = thread::spawn(move || {
            b1.wait();
            g1.next_id()
        });
        b.wait();
        let r2 = gen.next_id();
        let r1 = t1.join().unwrap();
        assert!(
            matches!((r1, r2), (1, 2) | (2, 1)),
            "forbidden IncrementSequence outcome: ({r1}, {r2})"
        );
    }
}

#[test]
fn sustained_snowflake_4_thread_uniqueness() {
    let gen = Arc::new(SnowflakeIdGenerator::new(7).unwrap());
    let mut handles = Vec::new();
    for _ in 0..4 {
        let g = Arc::clone(&gen);
        handles.push(thread::spawn(move || {
            let mut ids = Vec::with_capacity(20_000);
            for _ in 0..20_000 {
                ids.push(g.next_id());
            }
            ids
        }));
    }
    let mut all = Vec::with_capacity(80_000);
    for h in handles {
        all.extend(h.join().unwrap());
    }
    all.sort_unstable();
    all.dedup();
    assert_eq!(all.len(), 80_000);
}

// =============================================================================
// 2. UnsafeBufferTests (8 JCStress tests, fixing upstream ReleaseAcquireInt bug!)
// =============================================================================

#[test]
fn jcstress_unsafe_buffer_release_acquire_long() {
    for _ in 0..ITERATIONS {
        let buf = Arc::new(AtomicAlignedBuffer::new(16));
        let b = Arc::new(Barrier::new(2));
        let buf1 = Arc::clone(&buf);
        let b1 = Arc::clone(&b);
        let t1 = thread::spawn(move || {
            b1.wait();
            buf1.put_i64_opaque(0, 1);
            buf1.put_i64_release(8, 1);
        });
        b.wait();
        let r1 = buf.get_i64_acquire(8);
        let r2 = buf.get_i64_opaque(0);
        t1.join().unwrap();
        assert_ne!((r1, r2), (1, 0), "FORBIDDEN causal violation (1, 0)");
        assert!(matches!((r1, r2), (0, 1) | (0, 0) | (1, 1)));
    }
}

#[test]
fn jcstress_unsafe_buffer_release_acquire_int() {
    // Upstream Java JCStress had a copy-paste bug marking (1, 0) ACCEPTABLE.
    // Release/Acquire MUST forbid (1, 0)!
    for _ in 0..ITERATIONS {
        let buf = Arc::new(AtomicAlignedBuffer::new(8));
        let b = Arc::new(Barrier::new(2));
        let buf1 = Arc::clone(&buf);
        let b1 = Arc::clone(&b);
        let t1 = thread::spawn(move || {
            b1.wait();
            buf1.put_i32_opaque(0, 1);
            buf1.put_i32_release(4, 1);
        });
        b.wait();
        let r1 = buf.get_i32_acquire(4);
        let r2 = buf.get_i32_opaque(0);
        t1.join().unwrap();
        assert_ne!((r1, r2), (1, 0), "FORBIDDEN causal violation (1, 0)");
        assert!(matches!((r1, r2), (0, 1) | (0, 0) | (1, 1)));
    }
}

#[test]
fn jcstress_unsafe_buffer_direct_buffer_long_no_tearing() {
    for _ in 0..ITERATIONS {
        let buf = Arc::new(AtomicAlignedBuffer::new(8));
        let b = Arc::new(Barrier::new(3));
        let buf1 = Arc::clone(&buf);
        let b1 = Arc::clone(&b);
        let buf2 = Arc::clone(&buf);
        let b2 = Arc::clone(&b);

        let t1 = thread::spawn(move || {
            b1.wait();
            buf1.put_i64_opaque(0, -1);
        });
        let t2 = thread::spawn(move || {
            b2.wait();
            buf2.put_i64_opaque(0, i64::MAX - 1);
        });
        b.wait();
        let r = buf.get_i64_opaque(0);
        t1.join().unwrap();
        t2.join().unwrap();
        assert!(
            r == 0 || r == -1 || r == (i64::MAX - 1),
            "torn i64 read: {r}"
        );
    }
}

#[test]
fn jcstress_unsafe_buffer_direct_buffer_int_no_tearing() {
    for _ in 0..ITERATIONS {
        let buf = Arc::new(AtomicAlignedBuffer::new(8));
        let b = Arc::new(Barrier::new(3));
        let buf1 = Arc::clone(&buf);
        let b1 = Arc::clone(&b);
        let buf2 = Arc::clone(&buf);
        let b2 = Arc::clone(&b);

        let t1 = thread::spawn(move || {
            b1.wait();
            buf1.put_i32_opaque(4, -1);
        });
        let t2 = thread::spawn(move || {
            b2.wait();
            buf2.put_i32_opaque(4, 222_222_222);
        });
        b.wait();
        let r = buf.get_i32_opaque(4);
        t1.join().unwrap();
        t2.join().unwrap();
        assert!(r == 0 || r == -1 || r == 222_222_222, "torn i32 read: {r}");
    }
}

#[test]
fn jcstress_unsafe_buffer_get_and_add_long() {
    for _ in 0..ITERATIONS {
        let buf = AtomicAlignedBuffer::new(16);
        buf.put_i64_opaque(0, -1);
        buf.put_i64_opaque(8, 5);
        let buf = Arc::new(buf);
        let b = Arc::new(Barrier::new(2));
        let buf1 = Arc::clone(&buf);
        let b1 = Arc::clone(&b);
        let t1 = thread::spawn(move || {
            b1.wait();
            buf1.get_and_add_i64(8, 1)
        });
        b.wait();
        let r2 = buf.get_and_add_i64(8, 3);
        let r1 = t1.join().unwrap();
        let r3 = buf.get_i64_volatile(8);
        assert_eq!(buf.get_i64_volatile(0), -1);
        assert!(matches!((r1, r2, r3), (5, 6, 9) | (8, 5, 9)));
    }
}

#[test]
fn jcstress_unsafe_buffer_get_and_add_int() {
    for _ in 0..ITERATIONS {
        let buf = AtomicAlignedBuffer::from_slice(&[0xFFu8; 16]);
        buf.put_i32_opaque(12, 4);
        let buf = Arc::new(buf);
        let b = Arc::new(Barrier::new(2));
        let buf1 = Arc::clone(&buf);
        let b1 = Arc::clone(&b);
        let t1 = thread::spawn(move || {
            b1.wait();
            buf1.get_and_add_i32(12, 1)
        });
        b.wait();
        let r2 = buf.get_and_add_i32(12, 8);
        let r1 = t1.join().unwrap();
        let r3 = buf.get_i32_volatile(12);
        assert_eq!(buf.get_i8_volatile(0), -1);
        assert!(matches!((r1, r2, r3), (4, 5, 13) | (12, 4, 13)));
    }
}

#[test]
fn jcstress_unsafe_buffer_get_and_set_long() {
    for _ in 0..ITERATIONS {
        let buf = AtomicAlignedBuffer::from_slice(&[111u8; 32]);
        buf.put_i64_opaque(16, 42);
        let buf = Arc::new(buf);
        let b = Arc::new(Barrier::new(2));
        let buf1 = Arc::clone(&buf);
        let b1 = Arc::clone(&b);
        let t1 = thread::spawn(move || {
            b1.wait();
            buf1.get_and_set_i64(16, 19)
        });
        b.wait();
        let r2 = buf.get_and_set_i64(16, 7);
        let r1 = t1.join().unwrap();
        let r3 = buf.get_i64_volatile(16);
        assert_eq!(buf.get_u8_volatile(31), 111);
        assert!(matches!((r1, r2, r3), (42, 19, 7) | (7, 42, 19)));
    }
}

#[test]
fn jcstress_unsafe_buffer_get_and_set_int() {
    for _ in 0..ITERATIONS {
        let buf = AtomicAlignedBuffer::from_slice(&[5u8; 16]);
        buf.put_i32_opaque(4, -1);
        let buf = Arc::new(buf);
        let b = Arc::new(Barrier::new(2));
        let buf1 = Arc::clone(&buf);
        let b1 = Arc::clone(&b);
        let t1 = thread::spawn(move || {
            b1.wait();
            buf1.get_and_set_i32(4, 8)
        });
        b.wait();
        let r2 = buf.get_and_set_i32(4, 11);
        let r1 = t1.join().unwrap();
        let r3 = buf.get_i32_volatile(4);
        assert_eq!(buf.get_u8_volatile(15), 5);
        assert!(matches!((r1, r2, r3), (-1, 8, 11) | (11, -1, 8)));
    }
}

// =============================================================================
// 3. ManyToOneRingBufferTests (4 JCStress tests + sustained MPSC stress)
// =============================================================================

#[test]
fn jcstress_mpsc_ring_write() {
    for _ in 0..ITERATIONS {
        let rb = Arc::new(
            ManyToOneRingBuffer::new(AtomicAlignedBuffer::new(
                64 + RingBufferDescriptor::TRAILER_LENGTH,
            ))
            .unwrap(),
        );
        let b = Arc::new(Barrier::new(3));
        let rb1 = Arc::clone(&rb);
        let b1 = Arc::clone(&b);
        let rb2 = Arc::clone(&rb);
        let b2 = Arc::clone(&b);

        let w1 = thread::spawn(move || {
            b1.wait();
            rb1.write(7, &5i32.to_ne_bytes()).unwrap();
        });
        let w2 = thread::spawn(move || {
            b2.wait();
            rb2.write(7, &16i32.to_ne_bytes()).unwrap();
        });
        b.wait();
        let mut r1 = 0i32;
        rb.read_fn(|_, buf, off, _| r1 = buf.get_i32(off), 1);
        w1.join().unwrap();
        w2.join().unwrap();
        let mut r2 = 0i32;
        rb.read_fn(|_, buf, off, _| r2 = buf.get_i32(off), 1);
        if r1 == 0 {
            let mut r3 = 0i32;
            rb.read_fn(|_, buf, off, _| r3 = buf.get_i32(off), 1);
            assert!(matches!((r2, r3), (5, 16) | (16, 5)));
        } else {
            assert!(matches!((r1, r2), (5, 16) | (16, 5)));
        }
    }
}

#[test]
fn jcstress_mpsc_ring_try_claim_commit() {
    for _ in 0..ITERATIONS {
        let rb = Arc::new(
            ManyToOneRingBuffer::new(AtomicAlignedBuffer::new(
                64 + RingBufferDescriptor::TRAILER_LENGTH,
            ))
            .unwrap(),
        );
        let failed = Arc::new(AtomicBool::new(false));
        let b = Arc::new(Barrier::new(3));
        let rb1 = Arc::clone(&rb);
        let b1 = Arc::clone(&b);
        let f1 = Arc::clone(&failed);
        let rb2 = Arc::clone(&rb);
        let b2 = Arc::clone(&b);
        let f2 = Arc::clone(&failed);

        let w1 = thread::spawn(move || {
            let _guard = PanicFlag(&f1);
            b1.wait();
            let raw_idx = rb1.try_claim(11, 4).unwrap();
            assert!(raw_idx >= 0);
            let idx = raw_idx as usize;
            rb1.buffer().put_i32_plain(idx, 5);
            rb1.commit(idx).unwrap();
        });
        let w2 = thread::spawn(move || {
            let _guard = PanicFlag(&f2);
            b2.wait();
            let raw_idx = rb2.try_claim(11, 4).unwrap();
            assert!(raw_idx >= 0);
            let idx = raw_idx as usize;
            rb2.buffer().put_i32_plain(idx, 16);
            rb2.commit(idx).unwrap();
        });
        b.wait();
        let mut vals = Vec::new();
        while vals.len() < 2 {
            assert!(!failed.load(Ordering::Acquire), "worker panicked");
            if rb.read_fn(|_, buf, off, _| vals.push(buf.get_i32(off)), 2) == 0 {
                thread::yield_now();
            }
        }
        w1.join().unwrap();
        w2.join().unwrap();
        vals.sort_unstable();
        assert_eq!(vals, vec![5, 16]);
    }
}

#[test]
fn jcstress_mpsc_ring_try_claim_abort() {
    for _ in 0..ITERATIONS {
        let rb = Arc::new(
            ManyToOneRingBuffer::new(AtomicAlignedBuffer::new(
                128 + RingBufferDescriptor::TRAILER_LENGTH,
            ))
            .unwrap(),
        );
        let failed = Arc::new(AtomicBool::new(false));
        let b = Arc::new(Barrier::new(3));
        let rb1 = Arc::clone(&rb);
        let b1 = Arc::clone(&b);
        let f1 = Arc::clone(&failed);
        let rb2 = Arc::clone(&rb);
        let b2 = Arc::clone(&b);
        let f2 = Arc::clone(&failed);

        let w1 = thread::spawn(move || {
            let _guard = PanicFlag(&f1);
            b1.wait();
            let raw_a = rb1.try_claim(19, 8).unwrap();
            assert!(raw_a >= 0);
            let a = raw_a as usize;
            rb1.buffer().put_i64_plain(a, -1);
            rb1.abort(a).unwrap();
            let raw_idx = rb1.try_claim(19, 4).unwrap();
            assert!(raw_idx >= 0);
            let idx = raw_idx as usize;
            rb1.buffer().put_i32_plain(idx, 5);
            rb1.commit(idx).unwrap();
        });
        let w2 = thread::spawn(move || {
            let _guard = PanicFlag(&f2);
            b2.wait();
            let raw_a = rb2.try_claim(19, 16).unwrap();
            assert!(raw_a >= 0);
            let a = raw_a as usize;
            rb2.buffer().put_i64_plain(a, i64::MAX);
            rb2.abort(a).unwrap();
            let raw_idx = rb2.try_claim(19, 4).unwrap();
            assert!(raw_idx >= 0);
            let idx = raw_idx as usize;
            rb2.buffer().put_i32_plain(idx, 16);
            rb2.commit(idx).unwrap();
        });
        b.wait();
        let mut vals = Vec::new();
        while vals.len() < 2 {
            assert!(!failed.load(Ordering::Acquire), "worker panicked");
            if rb.read_fn(|_, buf, off, _| vals.push(buf.get_i32(off)), 2) == 0 {
                thread::yield_now();
            }
        }
        w1.join().unwrap();
        w2.join().unwrap();
        vals.sort_unstable();
        assert_eq!(vals, vec![5, 16]);
    }
}

#[test]
fn jcstress_mpsc_ring_correlation_id() {
    for _ in 0..ITERATIONS {
        let rb = Arc::new(
            ManyToOneRingBuffer::new(AtomicAlignedBuffer::new(
                8 + RingBufferDescriptor::TRAILER_LENGTH,
            ))
            .unwrap(),
        );
        let b = Arc::new(Barrier::new(2));
        let rb1 = Arc::clone(&rb);
        let b1 = Arc::clone(&b);
        let t1 = thread::spawn(move || {
            b1.wait();
            rb1.next_correlation_id()
        });
        b.wait();
        let r2 = rb.next_correlation_id();
        let r1 = t1.join().unwrap();
        let r3 = rb.next_correlation_id();
        assert!(matches!((r1, r2, r3), (0, 1, 2) | (1, 0, 2)));
    }
}

// =============================================================================
// 4. OneToOneRingBufferTests (5 JCStress tests)
// =============================================================================

#[test]
fn jcstress_spsc_ring_write() {
    for _ in 0..ITERATIONS {
        let rb = Arc::new(
            OneToOneRingBuffer::new(AtomicAlignedBuffer::new(
                128 + RingBufferDescriptor::TRAILER_LENGTH,
            ))
            .unwrap(),
        );
        let b = Arc::new(Barrier::new(2));
        let rb1 = Arc::clone(&rb);
        let b1 = Arc::clone(&b);

        let prod = thread::spawn(move || {
            let mut src = [0u8; 12];
            src[..4].copy_from_slice(&42i32.to_ne_bytes());
            src[4..12].copy_from_slice(&(-1i64).to_ne_bytes());
            b1.wait();
            assert!(rb1.write(888, &src).unwrap());
        });
        b.wait();
        let mut out = (0i32, 0i64);
        rb.read_fn(
            |_, buf, off, _| {
                out = (buf.get_i32(off), buf.get_i64(off + 4));
            },
            1,
        );
        prod.join().unwrap();
        assert!(matches!(out, (0, 0) | (42, -1)));
    }
}

#[test]
fn jcstress_spsc_ring_write_full_buffer() {
    for _ in 0..ITERATIONS {
        let rb = Arc::new(
            OneToOneRingBuffer::new(AtomicAlignedBuffer::new(
                32 + RingBufferDescriptor::TRAILER_LENGTH,
            ))
            .unwrap(),
        );
        assert!(rb.write(7, &19i32.to_ne_bytes()).unwrap());
        let b = Arc::new(Barrier::new(2));
        let rb1 = Arc::clone(&rb);
        let b1 = Arc::clone(&b);
        let prod = thread::spawn(move || {
            b1.wait();
            rb1.write(7, &42i32.to_ne_bytes()).unwrap()
        });
        b.wait();
        let mut r2 = 0i32;
        rb.read_fn(|_, buf, off, _| r2 = buf.get_i32(off), 1);
        let r1 = prod.join().unwrap();
        let mut r3 = 0i32;
        rb.read_fn(|_, buf, off, _| r3 = buf.get_i32(off), 1);
        assert!(matches!((r1, r2, r3), (false, 19, 0) | (true, 19, 42)));
    }
}

#[test]
fn jcstress_spsc_ring_try_claim_commit() {
    for _ in 0..ITERATIONS {
        let rb = Arc::new(
            OneToOneRingBuffer::new(AtomicAlignedBuffer::new(
                64 + RingBufferDescriptor::TRAILER_LENGTH,
            ))
            .unwrap(),
        );
        let b = Arc::new(Barrier::new(2));
        let rb1 = Arc::clone(&rb);
        let b1 = Arc::clone(&b);
        let prod = thread::spawn(move || {
            b1.wait();
            let raw_idx = rb1.try_claim(42, 8).unwrap();
            assert!(raw_idx >= 0);
            let idx = raw_idx as usize;
            rb1.buffer().put_i32_plain(idx + 4, 19);
            rb1.commit(idx).unwrap();
        });
        b.wait();
        let mut res = (0usize, 0i32);
        let c = rb.read_fn(|_, buf, off, _| res.1 = buf.get_i32(off + 4), 1);
        res.0 = c;
        prod.join().unwrap();
        assert!(matches!(res, (0, 0) | (1, 19)));
    }
}

#[test]
fn jcstress_spsc_ring_try_claim_abort() {
    for _ in 0..ITERATIONS {
        let rb = Arc::new(
            OneToOneRingBuffer::new(AtomicAlignedBuffer::new(
                64 + RingBufferDescriptor::TRAILER_LENGTH,
            ))
            .unwrap(),
        );
        let b = Arc::new(Barrier::new(2));
        let rb1 = Arc::clone(&rb);
        let b1 = Arc::clone(&b);
        let prod = thread::spawn(move || {
            b1.wait();
            let raw_idx = rb1.try_claim(i32::MAX, 4).unwrap();
            assert!(raw_idx >= 0);
            let idx = raw_idx as usize;
            rb1.buffer().put_i32_plain(idx, 42);
            rb1.abort(idx).unwrap();
            assert!(rb1.write(19, &111i32.to_ne_bytes()).unwrap());
        });
        b.wait();
        let mut res = (0usize, 0i32);
        let c = rb.read_fn(|_, buf, off, _| res.1 = buf.get_i32(off), 1);
        res.0 = c;
        prod.join().unwrap();
        assert!(matches!(res, (0, 0) | (1, 111)));
    }
}

#[test]
fn jcstress_spsc_ring_correlation_id() {
    for _ in 0..ITERATIONS {
        let rb = Arc::new(
            OneToOneRingBuffer::new(AtomicAlignedBuffer::new(
                16 + RingBufferDescriptor::TRAILER_LENGTH,
            ))
            .unwrap(),
        );
        let b = Arc::new(Barrier::new(2));
        let rb1 = Arc::clone(&rb);
        let b1 = Arc::clone(&b);
        let t1 = thread::spawn(move || {
            b1.wait();
            rb1.next_correlation_id()
        });
        b.wait();
        let r2 = rb.next_correlation_id();
        let r1 = t1.join().unwrap();
        let r3 = rb.next_correlation_id();
        assert!(matches!((r1, r2, r3), (0, 1, 2) | (1, 0, 2)));
    }
}

// =============================================================================
// 5. Sustained Multi-Threaded Stress Tests (Queues, Broadcast, Counters, ErrorLog)
// =============================================================================

#[test]
fn stress_all_four_concurrent_queues() {
    const N: usize = 20_000;

    // SPSC
    let spsc = OneToOneConcurrentArrayQueue::new(64);
    let (mut sp, mut sc) = spsc.split();
    let t = thread::spawn(move || {
        for i in 0..N {
            while sp.offer(i).is_err() {
                thread::yield_now();
            }
        }
    });
    let mut sum = 0usize;
    for expected in 0..N {
        loop {
            if let Some(v) = sc.poll() {
                assert_eq!(v, expected);
                sum += v;
                break;
            }
            thread::yield_now();
        }
    }
    t.join().unwrap();
    assert_eq!(sum, (N * (N - 1)) / 2);

    // MPSC array queue (4 producers, 1 consumer)
    let mpsc = ManyToOneConcurrentArrayQueue::new(128);
    let (mp, mut mc) = mpsc.split();
    let failed_mpsc = Arc::new(AtomicBool::new(false));
    let mut handles = Vec::new();
    for p in 0..4 {
        let prod = mp.clone();
        let f = Arc::clone(&failed_mpsc);
        handles.push(thread::spawn(move || {
            let _guard = PanicFlag(&f);
            for i in 0..(N / 4) {
                let val = p * (N / 4) + i;
                while prod.offer(val).is_err() {
                    thread::yield_now();
                }
            }
        }));
    }
    let mut seen = vec![false; N];
    let mut got = 0usize;
    while got < N {
        assert!(
            !failed_mpsc.load(Ordering::Acquire),
            "mpsc producer panicked"
        );
        if let Some(v) = mc.poll() {
            assert!(!seen[v]);
            seen[v] = true;
            got += 1;
        } else {
            thread::yield_now();
        }
    }
    for h in handles {
        h.join().unwrap();
    }

    // MPMC array queue (3 producers, 3 consumers)
    let mpmc = Arc::new(ManyToManyConcurrentArrayQueue::new(64));
    let failed_mpmc = Arc::new(AtomicBool::new(false));
    let total_sum = Arc::new(AtomicUsize::new(0));
    let consumed = Arc::new(AtomicUsize::new(0));
    let mut prods = Vec::new();
    let mut cons = Vec::new();
    for p in 0..3 {
        let q = Arc::clone(&mpmc);
        let f = Arc::clone(&failed_mpmc);
        prods.push(thread::spawn(move || {
            let _guard = PanicFlag(&f);
            for i in 0..5_000 {
                let val = p * 5_000 + i + 1;
                while q.offer(val).is_err() {
                    thread::yield_now();
                }
            }
        }));
    }
    for _ in 0..3 {
        let q = Arc::clone(&mpmc);
        let c = Arc::clone(&consumed);
        let s = Arc::clone(&total_sum);
        let f = Arc::clone(&failed_mpmc);
        cons.push(thread::spawn(move || loop {
            assert!(!f.load(Ordering::Acquire), "mpmc worker panicked");
            if let Some(v) = q.poll() {
                s.fetch_add(v, Ordering::Relaxed);
                c.fetch_add(1, Ordering::Relaxed);
            } else if c.load(Ordering::Acquire) >= 15_000 {
                break;
            } else {
                thread::yield_now();
            }
        }));
    }
    for h in prods {
        h.join().unwrap();
    }
    for h in cons {
        h.join().unwrap();
    }
    assert_eq!(consumed.load(Ordering::SeqCst), 15_000);
    assert_eq!(total_sum.load(Ordering::SeqCst), (15_000 * 15_001) / 2);

    // Linked MPSC (4 producers, 1 consumer)
    let linked = ManyToOneConcurrentLinkedQueue::new();
    let (lp, mut lc) = linked.split();
    let failed_linked = Arc::new(AtomicBool::new(false));
    let mut lhandles = Vec::new();
    for p in 0..4 {
        let prod = lp.clone();
        let f = Arc::clone(&failed_linked);
        lhandles.push(thread::spawn(move || {
            let _guard = PanicFlag(&f);
            for i in 0..5_000 {
                prod.offer(p * 5_000 + i);
            }
        }));
    }
    let mut lseen = vec![false; 20_000];
    let mut lgot = 0usize;
    while lgot < 20_000 {
        assert!(
            !failed_linked.load(Ordering::Acquire),
            "linked mpsc producer panicked"
        );
        if let Some(v) = lc.poll() {
            assert!(!lseen[v]);
            lseen[v] = true;
            lgot += 1;
        } else {
            thread::yield_now();
        }
    }
    for h in lhandles {
        h.join().unwrap();
    }
}

#[test]
fn stress_broadcast_heavy_lapping_never_panics_or_corrupts() {
    let cap = 1024usize;
    let buf = Arc::new(AtomicAlignedBuffer::new(
        cap + BroadcastBufferDescriptor::TRAILER_LENGTH,
    ));
    let rx_buf = Arc::clone(&buf);
    let tx_buf = Arc::clone(&buf);

    let done = Arc::new(AtomicBool::new(false));
    let done_r = Arc::clone(&done);
    let barrier = Arc::new(Barrier::new(2));
    let barrier_r = Arc::clone(&barrier);

    let reader = thread::spawn(move || {
        let rx = BroadcastReceiver::new(rx_buf).unwrap();
        let mut copy_rx = CopyBroadcastReceiver::new(rx);
        let mut valid_msgs = 0usize;
        let mut lapped = 0usize;
        barrier_r.wait();
        loop {
            match copy_rx.receive_fn(|msg_type, b, off, len| {
                assert_eq!(msg_type, 1);
                assert_eq!(len, 16);
                let seq_a = b.get_i64(off);
                let seq_b = b.get_i64(off + 8);
                assert_eq!(seq_a, seq_b, "corrupt broadcast payload!");
                valid_msgs += 1;
            }) {
                Ok(0) if done_r.load(Ordering::Acquire) => break,
                Ok(0) => thread::yield_now(),
                Ok(_) => {}
                Err(e) => {
                    assert!(
                        matches!(&e, AgronaError::InvalidState(msg) if msg.contains("unable to keep up")),
                        "unexpected broadcast error (possible corruption): {e}"
                    );
                    lapped += 1;
                }
            }
        }
        (valid_msgs, lapped)
    });

    let mut tx = BroadcastTransmitter::new(tx_buf).unwrap();
    barrier.wait();
    for seq in 1..=50_000_i64 {
        let mut payload = [0u8; 16];
        payload[..8].copy_from_slice(&seq.to_ne_bytes());
        payload[8..16].copy_from_slice(&seq.to_ne_bytes());
        tx.transmit(1, &payload).unwrap();
    }
    done.store(true, Ordering::Release);
    let (valid_msgs, lapped) = reader.join().unwrap();
    assert!(valid_msgs + lapped > 0);
}

#[test]
fn stress_concurrent_counters_and_error_log() {
    let values = AtomicAlignedBuffer::new(128 * 64);
    let meta = AtomicAlignedBuffer::new(512 * 64);
    let mgr = CountersManager::with_clock(meta, values, CounterCharset::Utf8, ConstClock(100), 0)
        .unwrap();
    let cmgr = Arc::new(ConcurrentCountersManager::new(mgr).unwrap());

    let mut handles = Vec::new();
    for t in 0..4 {
        let c = Arc::clone(&cmgr);
        handles.push(thread::spawn(move || {
            let mut allocated = Vec::new();
            for i in 0..10 {
                let id = c.allocate(&format!("t{t}-{i}")).unwrap();
                let val = (t * 100 + i) as i64;
                c.set_counter_value(id, val).unwrap();
                allocated.push((id, format!("t{t}-{i}"), val));
            }
            allocated
        }));
    }
    let mut all_entries = Vec::new();
    for h in handles {
        all_entries.extend(h.join().unwrap());
    }
    let mut ids: Vec<i32> = all_entries.iter().map(|&(id, _, _)| id).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), 40);
    for (id, expected_label, expected_val) in all_entries {
        assert_eq!(cmgr.reader().get_counter_value(id).unwrap(), expected_val);
        assert_eq!(cmgr.reader().get_counter_label(id).unwrap(), expected_label);
    }

    let log = Arc::new(
        DistinctErrorLog::with_clock(AtomicAlignedBuffer::new(4096), ConstClock(500)).unwrap(),
    );
    let mut log_handles = Vec::new();
    for _ in 0..4 {
        let l = Arc::clone(&log);
        log_handles.push(thread::spawn(move || {
            for _ in 0..250 {
                assert!(l.record_message("shared-error"));
            }
        }));
    }
    for h in log_handles {
        h.join().unwrap();
    }
    let mut total_obs = 0i32;
    let entries = ErrorLogReader::read(log.buffer(), 0, |count, _, _, text| {
        assert_eq!(text, "shared-error");
        total_obs += count;
    });
    assert_eq!(entries, 1);
    assert_eq!(total_obs, 1_000);
}

#[test]
fn stress_mpsc_ring_buffer_wrap_around() {
    const PRODUCERS: usize = 4;
    const PER_PRODUCER: usize = 5_000;
    let rb = Arc::new(
        ManyToOneRingBuffer::new(AtomicAlignedBuffer::new(
            1024 + RingBufferDescriptor::TRAILER_LENGTH,
        ))
        .unwrap(),
    );
    let failed = Arc::new(AtomicBool::new(false));
    let barrier = Arc::new(Barrier::new(PRODUCERS + 1));

    let mut handles = Vec::with_capacity(PRODUCERS);
    for p in 0..PRODUCERS {
        let r = Arc::clone(&rb);
        let f = Arc::clone(&failed);
        let b = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            let _guard = PanicFlag(&f);
            b.wait();
            let mut payload = [0u8; 24];
            for seq in 0..PER_PRODUCER {
                let len = 8 + ((seq % 3) * 8);
                payload[..8].copy_from_slice(&(seq as u64).to_le_bytes());
                for slot in payload[8..len].iter_mut() {
                    *slot = (p as u8).wrapping_add(seq as u8);
                }
                while !r.write((p + 1) as i32, &payload[..len]).unwrap() {
                    thread::yield_now();
                }
            }
        }));
    }

    barrier.wait();
    let mut next_expected = [0u64; PRODUCERS];
    let mut total_read = 0usize;
    while total_read < PRODUCERS * PER_PRODUCER {
        assert!(
            !failed.load(Ordering::Acquire),
            "ring buffer producer panicked"
        );
        let n = rb.read_fn(
            |msg_type_id, buf, idx, len| {
                let p = (msg_type_id - 1) as usize;
                assert!(p < PRODUCERS, "unexpected msg_type_id {msg_type_id}");
                let seq = buf.get_i64(idx) as u64;
                assert_eq!(
                    seq, next_expected[p],
                    "out-of-order message for producer {p}"
                );
                next_expected[p] += 1;
                let expected_len = 8 + ((seq as usize % 3) * 8);
                assert_eq!(len, expected_len);
                let expected_fill = (p as u8).wrapping_add(seq as u8);
                for off in 8..len {
                    assert_eq!(buf.get_u8(idx + off), expected_fill);
                }
                total_read += 1;
            },
            32,
        );
        if n == 0 {
            thread::yield_now();
        }
    }

    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(next_expected, [PER_PRODUCER as u64; PRODUCERS]);
}
