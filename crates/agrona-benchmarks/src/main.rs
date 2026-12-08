use std::collections::HashMap;
use std::hint::black_box;
use std::sync::Arc;
use std::time::Instant;

use agrona::buffer::{
    AlignedBuffer, AsciiSequenceView, DirectBuffer, ExpandableArrayBuffer,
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
    EpochClock, EpochNanoClock, NanoClock, OffsetEpochNanoClock, SystemEpochClock,
    SystemEpochNanoClock, SystemNanoClock,
};
use agrona::{Crc32, Crc32c, DeadlineTimerWheel, TimeUnit};

fn bench<F: FnMut()>(name: &str, iters: u64, mut f: F) {
    let warmup = (iters / 5).max(1);
    for _ in 0..warmup {
        f();
    }
    let start = Instant::now();
    for _ in 0..iters {
        f();
    }
    let elapsed = start.elapsed();
    let ns_per_op = elapsed.as_nanos() as f64 / iters as f64;
    println!("{name:<48} {ns_per_op:>10.2} ns/op  ({iters} iters)");
}

fn main() {
    let quick = std::env::args().any(|a| a == "--quick");
    let scale = if quick { 1u64 } else { 10u64 };

    println!("=== Agrona Rust Microbenchmarks (quick={quick}) ===");

    // 1. IntArrayListBenchmark (size = 16, 1024, 65536)
    for size in [16usize, 1024, 65536] {
        let mut list = IntArrayList::with_capacity(size, i32::MIN);
        let iters = match size {
            16 => 50_000 * scale,
            1024 => 5_000 * scale,
            _ => 200 * scale,
        };
        bench(&format!("IntArrayList::add(size={size})"), iters, || {
            list.clear();
            for i in 0..size as i32 {
                list.add(i);
            }
            black_box(list.len());
        });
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
                black_box(aligned_16.parse_int_ascii(0, len).unwrap());
            },
        );
        bench(
            &format!("ParseIntAscii::ExpandableArray({val})"),
            50_000 * scale,
            || {
                black_box(exp_arr_16.parse_int_ascii(0, len).unwrap());
            },
        );
        bench(
            &format!("ParseIntAscii::ExpandableDirect({val})"),
            50_000 * scale,
            || {
                black_box(exp_dir_16.parse_int_ascii(0, len).unwrap());
            },
        );
        bench(&format!("ParseIntAscii::std_parse({val})"), 50_000 * scale, || {
            black_box(val.parse::<i32>().unwrap());
        });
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
                black_box(aligned_32.parse_long_ascii(0, len).unwrap());
            },
        );
        bench(
            &format!("ParseLongAscii::std_parse({val})"),
            30_000 * scale,
            || {
                black_box(val.parse::<i64>().unwrap());
            },
        );
    }

    // 5. MutableDirectBufferPutIntAsciiBenchmark
    let int_vals = [-2147483648i32, -1234567890, 0, -9182, 27085146, 1999999999, 2147483647];
    for val in int_vals {
        bench(&format!("PutIntAscii::AlignedBuffer({val})"), 50_000 * scale, || {
            black_box(aligned_16.put_int_ascii(0, val));
        });
        bench(
            &format!("PutIntAscii::ExpandableArray({val})"),
            50_000 * scale,
            || {
                black_box(exp_arr_16.put_int_ascii(0, val));
            },
        );
        bench(
            &format!("PutIntAscii::ExpandableDirect({val})"),
            50_000 * scale,
            || {
                black_box(exp_dir_16.put_int_ascii(0, val));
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
        bench(&format!("PutLongAscii::AlignedBuffer({val})"), 30_000 * scale, || {
            black_box(aligned_32.put_long_ascii(0, val));
        });
        bench(
            &format!("PutLongAscii::ExpandableArray({val})"),
            30_000 * scale,
            || {
                black_box(exp_arr_32.put_long_ascii(0, val));
            },
        );
        bench(
            &format!("PutLongAscii::ExpandableDirect({val})"),
            30_000 * scale,
            || {
                black_box(exp_dir_32.put_long_ascii(0, val));
            },
        );
    }

    // 7. MutableDirectBufferPutStringAsciiBenchmark
    let cupcake = "Cupcake ipsum dolor sit amet chupa chups sweet jelly topping.";
    let mut aligned_128 = AlignedBuffer::new(128);
    let mut exp_arr_128 = ExpandableArrayBuffer::with_capacity(128);
    let mut exp_dir_128 = ExpandableDirectByteBuffer::with_capacity(128);
    bench("PutStringAscii::AlignedBuffer", 50_000 * scale, || {
        black_box(aligned_128.put_string_ascii(0, cupcake));
    });
    bench("PutStringAscii::ExpandableArray", 50_000 * scale, || {
        black_box(exp_arr_128.put_string_ascii(0, cupcake));
    });
    bench("PutStringAscii::ExpandableDirect", 50_000 * scale, || {
        black_box(exp_dir_128.put_string_ascii(0, cupcake));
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
                    ab.set_memory(index, length, 0xFF);
                    black_box(ab.get_u8(index));
                },
            );
            bench(
                &format!("SetMemory::Array(idx={index},len={length})"),
                30_000 * scale,
                || {
                    vec_buf.set_memory(index, length, 0xFF);
                    black_box(vec_buf.get_u8(index));
                },
            );
        }
    }

    // 9-12. Extra Rust benchmarks: Crc32/Crc32c hw vs sw, Int2IntHashMap vs std HashMap,
    // OneToOneRingBuffer round-trip, SPSC queue round-trip.
    let crc_data = vec![0xA5u8; 4096];
    bench("Checksum::Crc32(4KiB,hw/auto)", 20_000 * scale, || {
        black_box(Crc32::crc32(&crc_data));
    });
    bench("Checksum::Crc32(4KiB,sw)", 20_000 * scale, || {
        black_box(Crc32::compute_sw(&crc_data));
    });
    bench("Checksum::Crc32c(4KiB,hw/auto)", 20_000 * scale, || {
        black_box(Crc32c::crc32c(&crc_data));
    });
    bench("Checksum::Crc32c(4KiB,sw)", 20_000 * scale, || {
        black_box(Crc32c::compute_sw(&crc_data));
    });

    let mut agrona_map = Int2IntHashMap::with_capacity(2048, 0.65, -1).unwrap();
    let mut std_map = HashMap::with_capacity(2048);
    for k in 0..1024i32 {
        agrona_map.put(k * 7, k);
        std_map.insert(k * 7, k);
    }
    bench("Int2IntHashMap::get(1024 keys)", 50_000 * scale, || {
        let mut acc = 0i32;
        for k in 0..64i32 {
            acc = acc.wrapping_add(agrona_map.get_or_missing(k * 7));
        }
        black_box(acc);
    });
    bench("std::HashMap<i32,i32>::get(1024 keys)", 50_000 * scale, || {
        let mut acc = 0i32;
        for k in 0..64i32 {
            acc = acc.wrapping_add(std_map.get(&(k * 7)).copied().unwrap_or(-1));
        }
        black_box(acc);
    });

    let rb = OneToOneRingBuffer::new(AlignedBuffer::new(4096 + RingBufferDescriptor::TRAILER_LENGTH))
        .unwrap();
    let msg = [0x42u8; 32];
    bench("OneToOneRingBuffer::write+read(32B)", 50_000 * scale, || {
        rb.write(1, &msg).unwrap();
        let mut n = 0usize;
        rb.read_fn(|_, _, _, len| n += len, 1);
        black_box(n);
    });

    let mut spsc = OneToOneConcurrentArrayQueue::new(1024);
    bench("OneToOneConcurrentArrayQueue::offer+poll", 50_000 * scale, || {
        spsc.offer(42u64).unwrap();
        black_box(spsc.poll());
    });

    let mut i2o = Int2ObjectHashMap::with_capacity(2048, 0.65).unwrap();
    let mut o2i = Object2IntHashMap::with_capacity(2048, 0.65, -1).unwrap();
    let lookup_keys: Vec<String> = (0..64).map(|k| format!("key-{k:04}")).collect();
    for k in 0..1024i32 {
        i2o.put(k * 7, k as u64);
        o2i.put(format!("key-{k:04}"), k);
    }
    bench("Int2ObjectHashMap::get(1024 keys)", 50_000 * scale, || {
        let mut acc = 0u64;
        for k in 0..64i32 {
            acc = acc.wrapping_add(i2o.get(k * 7).copied().unwrap_or(0));
        }
        black_box(acc);
    });
    bench("Object2IntHashMap::get(&str, 1024 keys)", 20_000 * scale, || {
        let mut acc = 0i32;
        for key in &lookup_keys {
            acc = acc.wrapping_add(o2i.get_value(key.as_str()));
        }
        black_box(acc);
    });

    let mut mpsc = ManyToOneConcurrentArrayQueue::new(1024);
    bench("ManyToOneConcurrentArrayQueue::offer+poll", 50_000 * scale, || {
        mpsc.offer(42u64).unwrap();
        black_box(mpsc.poll());
    });

    let mpmc = ManyToManyConcurrentArrayQueue::new(1024);
    bench("ManyToManyConcurrentArrayQueue::offer+poll", 50_000 * scale, || {
        mpmc.offer(42u64).unwrap();
        black_box(mpmc.poll());
    });

    let mut wheel = DeadlineTimerWheel::new(TimeUnit::Milliseconds, 0, 1, 1024).unwrap();
    // Anchor far deadline on spoke 1023 so timer_count > 0 while spokes 0..1022 are empty.
    wheel.schedule_timer(1023);
    let mut tick_now = 1i64;
    bench("DeadlineTimerWheel::poll(empty_spoke)", 100_000 * scale, || {
        let n = wheel.poll(tick_now, 10, |_, _, _, _| true);
        tick_now += 1;
        if (tick_now & 511) == 0 {
            wheel.schedule_timer(tick_now + 500);
        }
        black_box(n);
    });

    let mut cm = CountersManager::new(
        AlignedBuffer::new(512 * 16),
        AlignedBuffer::new(128 * 16),
    )
    .unwrap();
    for i in 0..16 {
        let _ = cm.allocate(&format!("counter-{i}")).unwrap();
    }
    bench("CountersReader::for_each(16 counters)", 30_000 * scale, || {
        let mut acc = 0usize;
        cm.reader().for_each(|id, lbl| acc += id as usize + lbl.len());
        black_box(acc);
    });

    let err_log = DistinctErrorLog::new(AlignedBuffer::new(4096)).unwrap();
    err_log.record_message("duplicate benchmark error message");
    bench("DistinctErrorLog::record_message(dup)", 30_000 * scale, || {
        black_box(err_log.record_message("duplicate benchmark error message"));
    });

    // 13-19. Phase 5 expanded benchmarks
    let mut lru = IntLruCache::try_new(64, |k| Some(k * 3), |_| {}).unwrap();
    for k in 0..64 {
        lru.lookup(k);
    }
    let mut lru_k = 0i32;
    bench("PrimLruCache::lookup(cap=64, 128 keys)", 50_000 * scale, || {
        lru_k = (lru_k + 1) & 127;
        black_box(lru.lookup(lru_k).copied());
    });

    let mut o2o = Object2ObjectHashMap::with_capacity(2048, 0.65).unwrap();
    let mut oset = ObjectHashSet::with_capacity(2048, 0.65).unwrap();
    for k in 0..1024u64 {
        let s = format!("key-{k:04}");
        o2o.put(s.clone(), k);
        oset.add(s);
    }
    bench("Object2ObjectHashMap::get(&str, 1024)", 20_000 * scale, || {
        let mut acc = 0u64;
        for key in &lookup_keys {
            acc = acc.wrapping_add(o2o.get(key.as_str()).copied().unwrap_or(0));
        }
        black_box(acc);
    });
    bench("ObjectHashSet::contains(&str, 1024)", 20_000 * scale, || {
        let mut hits = 0usize;
        for key in &lookup_keys {
            hits += usize::from(oset.contains(key.as_str()));
        }
        black_box(hits);
    });

    let bc_buf = Arc::new(AlignedBuffer::new(
        4096 + BroadcastBufferDescriptor::TRAILER_LENGTH,
    ));
    let bc_rx = BroadcastReceiver::new(Arc::clone(&bc_buf)).unwrap();
    let mut bc_tx = BroadcastTransmitter::new(bc_buf).unwrap();
    let mut copy_rx = CopyBroadcastReceiver::new(bc_rx);
    bench("Broadcast::transmit+copy_receive(32B)", 50_000 * scale, || {
        bc_tx.transmit(1, &msg).unwrap();
        let mut n = 0usize;
        copy_rx
            .receive_fn(|_, _, _, len| n += len)
            .unwrap();
        black_box(n);
    });

    let counter = AtomicCounter::new(AlignedBuffer::new(128), 0).unwrap();
    bench("AtomicCounter::increment", 100_000 * scale, || {
        black_box(counter.increment());
    });

    let mpsc_rb = ManyToOneRingBuffer::new(AlignedBuffer::new(
        4096 + RingBufferDescriptor::TRAILER_LENGTH,
    ))
    .unwrap();
    bench("ManyToOneRingBuffer::write+read(32B)", 50_000 * scale, || {
        mpsc_rb.write(1, &msg).unwrap();
        let mut n = 0usize;
        mpsc_rb.read_fn(|_, _, _, len| n += len, 1);
        black_box(n);
    });

    let mut view_a = AsciiSequenceView::empty();
    let view_b = AsciiSequenceView::new(&aligned_128, 0, cupcake.len());
    bench("AsciiSequenceView::wrap+eq", 50_000 * scale, || {
        view_a.wrap(&aligned_128, 0, cupcake.len());
        black_box(view_a == view_b);
    });
}
