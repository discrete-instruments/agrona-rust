use std::collections::HashMap;
use std::hint::black_box;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use agrona::buffer::{
    AlignedBuffer, AsciiSequenceView, AtomicAlignedBuffer, DirectBuffer, ExpandableArrayBuffer,
    ExpandableDirectByteBuffer, MutableDirectBuffer,
};
use agrona::collections::{
    Int2IntHashMap, Int2ObjectHashMap, IntArrayList, IntLruCache, Object2IntHashMap,
    Object2ObjectHashMap, ObjectHashSet,
};
use agrona::concurrent::broadcast::{
    BroadcastBufferDescriptor, BroadcastReceiver, BroadcastTransmitter, CopyBroadcastReceiver,
};
use agrona::concurrent::errors::DistinctErrorLog;
use agrona::concurrent::queues::{
    ManyToManyConcurrentArrayQueue, ManyToOneConcurrentArrayQueue, OneToOneConcurrentArrayQueue,
};
use agrona::concurrent::ringbuffer::{
    ManyToOneRingBuffer, OneToOneRingBuffer, RingBuffer, RingBufferDescriptor,
};
use agrona::concurrent::status::{AtomicCounter, CountersManager};
use agrona::concurrent::{
    EpochClock, EpochNanoClock, NanoClock, OffsetEpochNanoClock, SnowflakeIdGenerator,
    SystemEpochClock, SystemEpochNanoClock, SystemNanoClock,
};
use agrona::{Crc32, Crc32c, DeadlineTimerWheel, ThreadHints, TimeUnit};

fn bench_batched<F: FnMut()>(name: &str, iters: u64, ops_per_iter: u64, mut f: F) {
    let iters = iters.max(1);
    let warmup = (iters / 5).max(1);
    for _ in 0..warmup {
        f();
    }
    let start = Instant::now();
    for _ in 0..iters {
        f();
    }
    let elapsed = start.elapsed();
    let total_ops = iters.saturating_mul(ops_per_iter.max(1)).max(1);
    let nanos = elapsed.as_nanos().max(1) as f64;
    let ns_per_op = nanos / total_ops as f64;
    println!("{name:<48} {ns_per_op:>10.2} ns/op  ({iters} iters x {ops_per_iter})");
}

#[inline]
fn bench<F: FnMut()>(name: &str, iters: u64, f: F) {
    bench_batched(name, iters, 1, f);
}

fn report_mt(name: &str, total_ops: u64, elapsed: Duration, detail: &str) {
    let total_ops = total_ops.max(1);
    let secs = elapsed.as_secs_f64().max(1e-9);
    let mops = (total_ops as f64 / 1_000_000.0) / secs;
    let ns_per_op = elapsed.as_nanos().max(1) as f64 / total_ops as f64;
    if detail.is_empty() {
        println!("{name:<48} {ns_per_op:>8.2} ns/op  {mops:>7.2} M ops/s  ({total_ops} ops)");
    } else {
        println!(
            "{name:<48} {ns_per_op:>8.2} ns/op  {mops:>7.2} M ops/s  ({total_ops} ops, {detail})"
        );
    }
}

fn bench_mt<F: FnOnce() -> (Duration, String)>(name: &str, total_ops: u64, f: F) {
    let (elapsed, detail) = f();
    report_mt(name, total_ops, elapsed, &detail);
}

fn main() -> ExitCode {
    let mut quick = false;
    let mut mt_only = false;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--quick" => quick = true,
            "--mt-only" => mt_only = true,
            _ => {
                eprintln!("unknown argument `{arg}` (expected --quick or --mt-only)");
                return ExitCode::from(2);
            }
        }
    }
    let scale = if quick { 1u64 } else { 10u64 };

    println!("=== Agrona Rust Microbenchmarks (quick={quick}, mt_only={mt_only}) ===");

    if !mt_only {
        // 1. IntArrayListBenchmark (size = 16, 1024, 65536)
        for size in [16usize, 1024, 65536] {
            let mut list = IntArrayList::with_capacity(size, i32::MIN);
            let iters = match size {
                16 => 50_000 * scale,
                1024 => 5_000 * scale,
                _ => 200 * scale,
            };
            bench_batched(
                &format!("IntArrayList::add(size={size})"),
                iters,
                size as u64,
                || {
                    list.clear();
                    for i in 0..size as i32 {
                        list.add(black_box(i));
                    }
                    black_box(list.as_slice());
                },
            );
        }

        // 2. ClockBenchmark
        let offset_clock = OffsetEpochNanoClock::new();
        bench("Clock::SystemNanoClock", 100_000 * scale, || {
            black_box(SystemNanoClock::INSTANCE.nano_time());
        });
        bench("Clock::SystemEpochClock", 100_000 * scale, || {
            black_box(SystemEpochClock::INSTANCE.time());
        });
        bench("Clock::SystemEpochNanoClock", 100_000 * scale, || {
            black_box(SystemEpochNanoClock::INSTANCE.nano_time());
        });
        bench("Clock::OffsetEpochNanoClock", 100_000 * scale, || {
            black_box(offset_clock.nano_time());
        });

        // 3. MutableDirectBufferParseIntAsciiBenchmark
        let int_inputs = [
            "-2147483648",
            "-1234567890",
            "0",
            "-9182",
            "27085146",
            "1999999999",
            "2147483647",
        ];
        let mut aligned_16 = AlignedBuffer::new(16);
        let mut exp_arr_16 = ExpandableArrayBuffer::with_capacity(16);
        let mut exp_dir_16 = ExpandableDirectByteBuffer::with_capacity(16);
        for val in int_inputs {
            aligned_16.put_string_without_length_ascii(0, val);
            exp_arr_16.put_string_without_length_ascii(0, val);
            exp_dir_16.put_string_without_length_ascii(0, val);
            let len = val.len();
            bench(
                &format!("ParseIntAscii::AlignedBuffer({val})"),
                50_000 * scale,
                || {
                    black_box(
                        aligned_16
                            .parse_int_ascii(black_box(0), black_box(len))
                            .unwrap(),
                    );
                },
            );
            bench(
                &format!("ParseIntAscii::ExpandableArray({val})"),
                50_000 * scale,
                || {
                    black_box(
                        exp_arr_16
                            .parse_int_ascii(black_box(0), black_box(len))
                            .unwrap(),
                    );
                },
            );
            bench(
                &format!("ParseIntAscii::ExpandableDirect({val})"),
                50_000 * scale,
                || {
                    black_box(
                        exp_dir_16
                            .parse_int_ascii(black_box(0), black_box(len))
                            .unwrap(),
                    );
                },
            );
            bench(
                &format!("ParseIntAscii::std_parse({val})"),
                50_000 * scale,
                || {
                    black_box(black_box(val).parse::<i32>().unwrap());
                },
            );
        }

        // 4. MutableDirectBufferParseLongAsciiBenchmark
        let long_inputs = [
            "-9223372036854775808",
            "-1913372036854775855",
            "0",
            "-9182",
            "27085146",
            "1010101010101010",
            "8999999999999999999",
            "9223372036854775807",
        ];
        let mut aligned_32 = AlignedBuffer::new(32);
        let mut exp_arr_32 = ExpandableArrayBuffer::with_capacity(32);
        let mut exp_dir_32 = ExpandableDirectByteBuffer::with_capacity(32);
        for val in long_inputs {
            aligned_32.put_string_without_length_ascii(0, val);
            exp_arr_32.put_string_without_length_ascii(0, val);
            exp_dir_32.put_string_without_length_ascii(0, val);
            let len = val.len();
            bench(
                &format!("ParseLongAscii::AlignedBuffer({val})"),
                30_000 * scale,
                || {
                    black_box(
                        aligned_32
                            .parse_long_ascii(black_box(0), black_box(len))
                            .unwrap(),
                    );
                },
            );
            bench(
                &format!("ParseLongAscii::ExpandableArray({val})"),
                30_000 * scale,
                || {
                    black_box(
                        exp_arr_32
                            .parse_long_ascii(black_box(0), black_box(len))
                            .unwrap(),
                    );
                },
            );
            bench(
                &format!("ParseLongAscii::ExpandableDirect({val})"),
                30_000 * scale,
                || {
                    black_box(
                        exp_dir_32
                            .parse_long_ascii(black_box(0), black_box(len))
                            .unwrap(),
                    );
                },
            );
            bench(
                &format!("ParseLongAscii::std_parse({val})"),
                30_000 * scale,
                || {
                    black_box(black_box(val).parse::<i64>().unwrap());
                },
            );
        }

        // 5. MutableDirectBufferPutIntAsciiBenchmark
        let int_vals = [
            -2147483648i32,
            -1234567890,
            0,
            -9182,
            27085146,
            1999999999,
            2147483647,
        ];
        for val in int_vals {
            bench(
                &format!("PutIntAscii::AlignedBuffer({val})"),
                50_000 * scale,
                || {
                    let n = aligned_16.put_int_ascii(0, black_box(val));
                    black_box((n, aligned_16.as_slice()));
                },
            );
            bench(
                &format!("PutIntAscii::ExpandableArray({val})"),
                50_000 * scale,
                || {
                    let n = exp_arr_16.put_int_ascii(0, black_box(val));
                    black_box((n, exp_arr_16.as_slice()));
                },
            );
            bench(
                &format!("PutIntAscii::ExpandableDirect({val})"),
                50_000 * scale,
                || {
                    let n = exp_dir_16.put_int_ascii(0, black_box(val));
                    black_box((n, exp_dir_16.as_slice()));
                },
            );
        }

        // 6. MutableDirectBufferPutLongAsciiBenchmark
        let long_vals = [
            i64::MIN,
            -1913372036854775855,
            0,
            -9182,
            27085146,
            1010101010101010,
            8999999999999999999,
            i64::MAX,
        ];
        for val in long_vals {
            bench(
                &format!("PutLongAscii::AlignedBuffer({val})"),
                30_000 * scale,
                || {
                    let n = aligned_32.put_long_ascii(0, black_box(val));
                    black_box((n, aligned_32.as_slice()));
                },
            );
            bench(
                &format!("PutLongAscii::ExpandableArray({val})"),
                30_000 * scale,
                || {
                    let n = exp_arr_32.put_long_ascii(0, black_box(val));
                    black_box((n, exp_arr_32.as_slice()));
                },
            );
            bench(
                &format!("PutLongAscii::ExpandableDirect({val})"),
                30_000 * scale,
                || {
                    let n = exp_dir_32.put_long_ascii(0, black_box(val));
                    black_box((n, exp_dir_32.as_slice()));
                },
            );
        }

        // 7. MutableDirectBufferPutStringAsciiBenchmark
        let cupcake = "Cupcake ipsum dolor sit amet chupa chups sweet jelly topping.";
        let mut aligned_128 = AlignedBuffer::new(128);
        let mut exp_arr_128 = ExpandableArrayBuffer::with_capacity(128);
        let mut exp_dir_128 = ExpandableDirectByteBuffer::with_capacity(128);
        bench("PutStringAscii::AlignedBuffer", 50_000 * scale, || {
            let n = aligned_128.put_string_ascii(0, black_box(cupcake));
            black_box((n, aligned_128.as_slice()));
        });
        bench("PutStringAscii::ExpandableArray", 50_000 * scale, || {
            let n = exp_arr_128.put_string_ascii(0, black_box(cupcake));
            black_box((n, exp_arr_128.as_slice()));
        });
        bench("PutStringAscii::ExpandableDirect", 50_000 * scale, || {
            let n = exp_dir_128.put_string_ascii(0, black_box(cupcake));
            black_box((n, exp_dir_128.as_slice()));
        });

        // 8. SetMemoryBenchmark (fixes upstream Java line 77 bug by preserving unaligned index = 3)
        for index in [0usize, 3] {
            for length in [1usize, 2, 4, 16, 50, 99, 128, 1024] {
                let cap = (index + length).next_power_of_two().max(64);
                let mut ab = AlignedBuffer::new(cap);
                let mut vec_buf = ExpandableArrayBuffer::with_capacity(cap);
                bench(
                    &format!("SetMemory::Aligned(idx={index},len={length})"),
                    30_000 * scale,
                    || {
                        ab.set_memory(index, length, black_box(0xFF));
                        black_box(ab.as_slice());
                    },
                );
                bench(
                    &format!("SetMemory::Array(idx={index},len={length})"),
                    30_000 * scale,
                    || {
                        vec_buf.set_memory(index, length, black_box(0xFF));
                        black_box(vec_buf.as_slice());
                    },
                );
            }
        }

        // 9-12. Extra Rust benchmarks: Crc32/Crc32c hw vs sw, Int2IntHashMap vs std HashMap,
        // OneToOneRingBuffer round-trip, SPSC queue round-trip.
        let crc_data = vec![0xA5u8; 4096];
        bench("Checksum::Crc32(4KiB,hw/auto)", 20_000 * scale, || {
            black_box(Crc32::crc32(black_box(&crc_data)));
        });
        bench("Checksum::Crc32(4KiB,sw)", 20_000 * scale, || {
            black_box(Crc32::compute_sw(black_box(&crc_data)));
        });
        bench("Checksum::Crc32c(4KiB,hw/auto)", 20_000 * scale, || {
            black_box(Crc32c::crc32c(black_box(&crc_data)));
        });
        bench("Checksum::Crc32c(4KiB,sw)", 20_000 * scale, || {
            black_box(Crc32c::compute_sw(black_box(&crc_data)));
        });

        let mut agrona_map = Int2IntHashMap::with_capacity(2048, 0.65, -1).unwrap();
        let mut std_map = HashMap::with_capacity(2048);
        for k in 0..1024i32 {
            agrona_map.put(k * 7, k);
            std_map.insert(k * 7, k);
        }
        bench_batched("Int2IntHashMap::get(1024 keys)", 50_000 * scale, 64, || {
            let mut acc = 0i32;
            for k in 0..64i32 {
                acc = acc.wrapping_add(agrona_map.get_or_missing(black_box(k * 7)));
            }
            black_box(acc);
        });
        bench_batched(
            "std::HashMap<i32,i32>::get(1024 keys)",
            50_000 * scale,
            64,
            || {
                let mut acc = 0i32;
                for k in 0..64i32 {
                    acc = acc.wrapping_add(std_map.get(&black_box(k * 7)).copied().unwrap_or(-1));
                }
                black_box(acc);
            },
        );

        let rb = OneToOneRingBuffer::new(AtomicAlignedBuffer::new(
            4096 + RingBufferDescriptor::TRAILER_LENGTH,
        ))
        .unwrap();
        let msg = [0x42u8; 32];
        bench(
            "OneToOneRingBuffer::write+read(32B)",
            50_000 * scale,
            || {
                rb.write(1, black_box(&msg)).unwrap();
                let mut n = 0usize;
                rb.read_fn(|_, _, _, len| n += len, 1);
                black_box(n);
            },
        );

        let mut spsc = OneToOneConcurrentArrayQueue::new(1024);
        bench(
            "OneToOneConcurrentArrayQueue::offer+poll",
            50_000 * scale,
            || {
                spsc.offer(black_box(42u64)).unwrap();
                black_box(spsc.poll());
            },
        );

        let mut i2o = Int2ObjectHashMap::with_capacity(2048, 0.65).unwrap();
        let mut o2i = Object2IntHashMap::with_capacity(2048, 0.65, -1).unwrap();
        let lookup_keys: Vec<String> = (0..64).map(|k| format!("key-{k:04}")).collect();
        for k in 0..1024i32 {
            i2o.put(k * 7, k as u64);
            o2i.put(format!("key-{k:04}"), k);
        }
        bench_batched(
            "Int2ObjectHashMap::get(1024 keys)",
            50_000 * scale,
            64,
            || {
                let mut acc = 0u64;
                for k in 0..64i32 {
                    acc = acc.wrapping_add(i2o.get(black_box(k * 7)).copied().unwrap_or(0));
                }
                black_box(acc);
            },
        );
        bench_batched(
            "Object2IntHashMap::get(&str, 1024 keys)",
            20_000 * scale,
            64,
            || {
                let mut acc = 0i32;
                for key in &lookup_keys {
                    acc = acc.wrapping_add(o2i.get_value(black_box(key.as_str())));
                }
                black_box(acc);
            },
        );

        let mut mpsc = ManyToOneConcurrentArrayQueue::new(1024);
        bench(
            "ManyToOneConcurrentArrayQueue::offer+poll",
            50_000 * scale,
            || {
                mpsc.offer(black_box(42u64)).unwrap();
                black_box(mpsc.poll());
            },
        );

        let mpmc = ManyToManyConcurrentArrayQueue::new(1024);
        bench(
            "ManyToManyConcurrentArrayQueue::offer+poll",
            50_000 * scale,
            || {
                mpmc.offer(black_box(42u64)).unwrap();
                black_box(mpmc.poll());
            },
        );

        let mut wheel = DeadlineTimerWheel::new(TimeUnit::Milliseconds, 0, 1, 1024).unwrap();
        // Anchor far deadline on spoke 1023 so timer_count > 0 while spokes 0..1022 are empty.
        wheel.schedule_timer(1023);
        let mut tick_now = 1i64;
        bench(
            "DeadlineTimerWheel::poll(empty_spoke)",
            100_000 * scale,
            || {
                let n = wheel.poll(black_box(tick_now), 10, |_, _, _, _| true);
                tick_now += 1;
                if (tick_now & 511) == 0 {
                    wheel.schedule_timer(tick_now + 600);
                }
                black_box(n);
            },
        );

        let mut cm = CountersManager::new(
            AtomicAlignedBuffer::new(512 * 16),
            AtomicAlignedBuffer::new(128 * 16),
        )
        .unwrap();
        for i in 0..16 {
            let _ = cm.allocate(&format!("counter-{i}")).unwrap();
        }
        bench_batched(
            "CountersReader::for_each(16 counters)",
            30_000 * scale,
            16,
            || {
                let mut acc = 0usize;
                cm.reader()
                    .for_each(|id, lbl| acc += id as usize + lbl.len());
                black_box(acc);
            },
        );

        let err_log = DistinctErrorLog::new(AtomicAlignedBuffer::new(4096)).unwrap();
        err_log.record_message("duplicate benchmark error message");
        bench(
            "DistinctErrorLog::record_message(dup)",
            30_000 * scale,
            || {
                black_box(err_log.record_message(black_box("duplicate benchmark error message")));
            },
        );

        // 13-19. Phase 5 expanded benchmarks
        let mut lru = IntLruCache::try_new(64, |k| Some(k * 3), |_| {}).unwrap();
        for k in 0..64 {
            lru.lookup(k);
        }
        let mut lru_k = 0i32;
        bench(
            "PrimLruCache::lookup(cap=64, 128 keys)",
            50_000 * scale,
            || {
                lru_k = (lru_k + 1) & 127;
                black_box(lru.lookup(black_box(lru_k)).copied());
            },
        );

        let mut o2o = Object2ObjectHashMap::with_capacity(2048, 0.65).unwrap();
        let mut oset = ObjectHashSet::with_capacity(2048, 0.65).unwrap();
        for k in 0..1024u64 {
            let s = format!("key-{k:04}");
            o2o.put(s.clone(), k);
            oset.add(s);
        }
        bench_batched(
            "Object2ObjectHashMap::get(&str, 1024)",
            20_000 * scale,
            64,
            || {
                let mut acc = 0u64;
                for key in &lookup_keys {
                    acc = acc.wrapping_add(o2o.get(black_box(key.as_str())).copied().unwrap_or(0));
                }
                black_box(acc);
            },
        );
        bench_batched(
            "ObjectHashSet::contains(&str, 1024)",
            20_000 * scale,
            64,
            || {
                let mut hits = 0usize;
                for key in &lookup_keys {
                    hits += usize::from(oset.contains(black_box(key.as_str())));
                }
                black_box(hits);
            },
        );

        let bc_buf = Arc::new(AtomicAlignedBuffer::new(
            4096 + BroadcastBufferDescriptor::TRAILER_LENGTH,
        ));
        let bc_rx = BroadcastReceiver::new(Arc::clone(&bc_buf)).unwrap();
        let mut bc_tx = BroadcastTransmitter::new(bc_buf).unwrap();
        let mut copy_rx = CopyBroadcastReceiver::new(bc_rx);
        bench(
            "Broadcast::transmit+copy_receive(32B)",
            50_000 * scale,
            || {
                bc_tx.transmit(1, black_box(&msg)).unwrap();
                let mut n = 0usize;
                copy_rx.receive_fn(|_, _, _, len| n += len).unwrap();
                black_box(n);
            },
        );

        let counter = AtomicCounter::new(AtomicAlignedBuffer::new(128), 0).unwrap();
        bench("AtomicCounter::increment", 100_000 * scale, || {
            black_box(counter.increment());
        });

        let mpsc_rb = ManyToOneRingBuffer::new(AtomicAlignedBuffer::new(
            4096 + RingBufferDescriptor::TRAILER_LENGTH,
        ))
        .unwrap();
        bench(
            "ManyToOneRingBuffer::write+read(32B)",
            50_000 * scale,
            || {
                mpsc_rb.write(1, black_box(&msg)).unwrap();
                let mut n = 0usize;
                mpsc_rb.read_fn(|_, _, _, len| n += len, 1);
                black_box(n);
            },
        );

        let mut view_a = AsciiSequenceView::empty();
        let mut aligned_128_b = AlignedBuffer::new(128);
        aligned_128.put_string_without_length_ascii(0, cupcake);
        aligned_128_b.put_string_without_length_ascii(4, cupcake);
        let view_b = AsciiSequenceView::new(&aligned_128_b, 4, cupcake.len());
        bench("AsciiSequenceView::wrap+eq", 50_000 * scale, || {
            view_a.wrap(black_box(&aligned_128), 0, cupcake.len());
            black_box(view_a == view_b);
        });
    } // !mt_only

    run_mt_benchmarks(scale);
    ExitCode::SUCCESS
}

fn run_mt_benchmarks(scale: u64) {
    println!("\n=== Multi-Threaded Contention Benchmarks ===");
    let mt_ops = 200_000 * scale;

    // 1. SPSC queue (1P1C)
    bench_mt("MT::OneToOneConcurrentArrayQueue(1P1C)", mt_ops, || {
        let (mut prod, mut cons) = OneToOneConcurrentArrayQueue::new(1024).split();
        let barrier = Barrier::new(3);
        let elapsed = std::thread::scope(|s| {
            s.spawn(|| {
                barrier.wait();
                for i in 0..mt_ops {
                    while prod.offer(black_box(i)).is_err() {
                        ThreadHints::on_spin_wait();
                    }
                }
            });
            s.spawn(|| {
                barrier.wait();
                let mut count = 0u64;
                let mut acc = 0u64;
                while count < mt_ops {
                    if let Some(v) = cons.poll() {
                        acc = acc.wrapping_add(v);
                        count += 1;
                    } else {
                        ThreadHints::on_spin_wait();
                    }
                }
                black_box(acc);
            });
            barrier.wait();
            Instant::now()
        })
        .elapsed();
        (elapsed, String::new())
    });

    // 2. MPSC queue (2P1C)
    bench_mt("MT::ManyToOneConcurrentArrayQueue(2P1C)", mt_ops, || {
        let (prod, mut cons) = ManyToOneConcurrentArrayQueue::new(1024).split();
        let half = mt_ops / 2;
        let total = half * 2;
        let barrier = Barrier::new(4);
        let elapsed = std::thread::scope(|s| {
            for p in 0..2u64 {
                let ph = prod.clone();
                let bar = &barrier;
                s.spawn(move || {
                    bar.wait();
                    let base = p * half;
                    for i in 0..half {
                        while ph.offer(black_box(base + i)).is_err() {
                            ThreadHints::on_spin_wait();
                        }
                    }
                });
            }
            s.spawn(|| {
                barrier.wait();
                let mut count = 0u64;
                let mut acc = 0u64;
                while count < total {
                    if let Some(v) = cons.poll() {
                        acc = acc.wrapping_add(v);
                        count += 1;
                    } else {
                        ThreadHints::on_spin_wait();
                    }
                }
                black_box(acc);
            });
            barrier.wait();
            Instant::now()
        })
        .elapsed();
        (elapsed, String::new())
    });

    // 3. MPMC queue (2P2C)
    bench_mt("MT::ManyToManyConcurrentArrayQueue(2P2C)", mt_ops, || {
        let q = ManyToManyConcurrentArrayQueue::new(1024);
        let half = mt_ops / 2;
        let barrier = Barrier::new(5);
        let elapsed = std::thread::scope(|s| {
            for p in 0..2u64 {
                let qref = &q;
                let bar = &barrier;
                s.spawn(move || {
                    bar.wait();
                    let base = p * half;
                    for i in 0..half {
                        while qref.offer(black_box(base + i)).is_err() {
                            ThreadHints::on_spin_wait();
                        }
                    }
                });
            }
            for _ in 0..2 {
                let qref = &q;
                let bar = &barrier;
                s.spawn(move || {
                    bar.wait();
                    let mut count = 0u64;
                    let mut acc = 0u64;
                    while count < half {
                        if let Some(v) = qref.poll() {
                            acc = acc.wrapping_add(v);
                            count += 1;
                        } else {
                            ThreadHints::on_spin_wait();
                        }
                    }
                    black_box(acc);
                });
            }
            barrier.wait();
            Instant::now()
        })
        .elapsed();
        (elapsed, String::new())
    });

    // 4. OneToOneRingBuffer (1P1C, 32B)
    bench_mt("MT::OneToOneRingBuffer(1P1C, 32B)", mt_ops, || {
        let rb = OneToOneRingBuffer::new(AtomicAlignedBuffer::new(
            65536 + RingBufferDescriptor::TRAILER_LENGTH,
        ))
        .unwrap();
        let barrier = Barrier::new(3);
        let payload = [0x5Au8; 32];
        let elapsed = std::thread::scope(|s| {
            s.spawn(|| {
                barrier.wait();
                for _ in 0..mt_ops {
                    while !rb.write(1, black_box(&payload)).unwrap() {
                        ThreadHints::on_spin_wait();
                    }
                }
            });
            s.spawn(|| {
                barrier.wait();
                let mut count = 0u64;
                while count < mt_ops {
                    let read = rb.read_fn(
                        |_, _, _, len| {
                            black_box(len);
                        },
                        64,
                    );
                    if read == 0 {
                        ThreadHints::on_spin_wait();
                    } else {
                        count += read as u64;
                    }
                }
            });
            barrier.wait();
            Instant::now()
        })
        .elapsed();
        (elapsed, String::new())
    });

    // 5. ManyToOneRingBuffer (2P1C, 32B)
    bench_mt("MT::ManyToOneRingBuffer(2P1C, 32B)", mt_ops, || {
        let rb = ManyToOneRingBuffer::new(AtomicAlignedBuffer::new(
            65536 + RingBufferDescriptor::TRAILER_LENGTH,
        ))
        .unwrap();
        let half = mt_ops / 2;
        let total = half * 2;
        let barrier = Barrier::new(4);
        let payload = [0x3Cu8; 32];
        let elapsed = std::thread::scope(|s| {
            for _ in 0..2 {
                let rb_ref = &rb;
                let bar = &barrier;
                s.spawn(move || {
                    bar.wait();
                    for _ in 0..half {
                        while !rb_ref.write(1, black_box(&payload)).unwrap() {
                            ThreadHints::on_spin_wait();
                        }
                    }
                });
            }
            s.spawn(|| {
                barrier.wait();
                let mut count = 0u64;
                while count < total {
                    let read = rb.read_fn(
                        |_, _, _, len| {
                            black_box(len);
                        },
                        64,
                    );
                    if read == 0 {
                        ThreadHints::on_spin_wait();
                    } else {
                        count += read as u64;
                    }
                }
            });
            barrier.wait();
            Instant::now()
        })
        .elapsed();
        (elapsed, String::new())
    });

    // 6. Broadcast (1P2C, 32B) - lock-free bounded drain (no deadlock even when receivers lap)
    bench_mt("MT::Broadcast(1P2C, 32B)", mt_ops, || {
        let buf = Arc::new(AtomicAlignedBuffer::new(
            65536 + BroadcastBufferDescriptor::TRAILER_LENGTH,
        ));
        let done = AtomicBool::new(false);
        let barrier = Barrier::new(4);
        let payload = [0x7Eu8; 32];
        let mut rx_stats = [(0u64, 0i64, 0u64); 2];

        let elapsed = std::thread::scope(|s| {
            let mut tx = BroadcastTransmitter::new(Arc::clone(&buf)).unwrap();
            let bar = &barrier;
            let done_ref = &done;
            s.spawn(move || {
                bar.wait();
                for _ in 0..mt_ops {
                    tx.transmit(1, black_box(&payload)).unwrap();
                }
                done_ref.store(true, Ordering::Release);
            });

            let (left, right) = rx_stats.split_at_mut(1);
            for slot in [&mut left[0], &mut right[0]] {
                let rx = BroadcastReceiver::new(Arc::clone(&buf)).unwrap();
                let mut crx = CopyBroadcastReceiver::new(rx);
                let bar = &barrier;
                let done_ref = &done;
                s.spawn(move || {
                    bar.wait();
                    let mut received = 0u64;
                    let mut errs = 0u64;
                    loop {
                        match crx.receive_fn(|_, _, _, len| {
                            black_box(len);
                        }) {
                            Ok(n) if n > 0 => received += n as u64,
                            Ok(_) => {
                                if done_ref.load(Ordering::Acquire) {
                                    // Final drain pass after publisher finished.
                                    while let Ok(n) = crx.receive_fn(|_, _, _, len| {
                                        black_box(len);
                                    }) {
                                        if n == 0 {
                                            break;
                                        }
                                        received += n as u64;
                                    }
                                    break;
                                }
                                ThreadHints::on_spin_wait();
                            }
                            Err(_) => {
                                errs += 1;
                            }
                        }
                    }
                    *slot = (received, crx.receiver().lapped_count(), errs);
                });
            }
            barrier.wait();
            Instant::now()
        })
        .elapsed();

        (
            elapsed,
            format!(
                "rx0={}/lap0={}/err0={}, rx1={}/lap1={}/err1={}",
                rx_stats[0].0,
                rx_stats[0].1,
                rx_stats[0].2,
                rx_stats[1].0,
                rx_stats[1].1,
                rx_stats[1].2
            ),
        )
    });

    // 7. SnowflakeIdGenerator (4T contention)
    bench_mt("MT::SnowflakeIdGenerator(4T)", mt_ops, || {
        let gen = SnowflakeIdGenerator::new(0).unwrap();
        let per_thread = mt_ops / 4;
        let barrier = Barrier::new(5);
        let elapsed = std::thread::scope(|s| {
            for _ in 0..4 {
                let gref = &gen;
                let bar = &barrier;
                s.spawn(move || {
                    bar.wait();
                    let mut last = 0i64;
                    for _ in 0..per_thread {
                        last = gref.next_id();
                    }
                    black_box(last);
                });
            }
            barrier.wait();
            Instant::now()
        })
        .elapsed();
        (elapsed, String::new())
    });
}
