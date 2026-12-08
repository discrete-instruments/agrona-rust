use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier};

use agrona::buffer::{AlignedBuffer, DirectBuffer};
use agrona::concurrent::broadcast::{
    BroadcastBufferDescriptor, BroadcastReceiver, BroadcastTransmitter, CopyBroadcastReceiver,
};
use agrona::ThreadHints;

fn main() {
    const TOTAL: usize = 2_000;
    let buf = Arc::new(AlignedBuffer::new(
        16_384 + BroadcastBufferDescriptor::TRAILER_LENGTH,
    ));
    let producer_done = Arc::new(AtomicBool::new(false));
    let start_barrier = Arc::new(Barrier::new(3));

    let mut stats = [(0usize, 0i64); 2];
    std::thread::scope(|s| {
        let mut tx = BroadcastTransmitter::new(Arc::clone(&buf)).unwrap();
        let tx_bar = Arc::clone(&start_barrier);
        let done_tx = Arc::clone(&producer_done);
        s.spawn(move || {
            tx_bar.wait();
            for seq in 0..TOTAL {
                let msg = format!("event-{seq}");
                tx.transmit(1, msg.as_bytes()).unwrap();
            }
            done_tx.store(true, Ordering::Release);
        });

        let (left, right) = stats.split_at_mut(1);
        for slot in [&mut left[0], &mut right[0]] {
            let rx = BroadcastReceiver::new(Arc::clone(&buf)).unwrap();
            let mut copy_rx = CopyBroadcastReceiver::new(rx);
            let rx_bar = Arc::clone(&start_barrier);
            let done_rx = Arc::clone(&producer_done);
            s.spawn(move || {
                rx_bar.wait();
                let mut count = 0usize;
                loop {
                    let n = copy_rx
                        .receive_fn(|ty, b, off, len| {
                            assert_eq!(ty, 1);
                            let _ = &b.as_slice()[off..off + len];
                        })
                        .unwrap_or(0);
                    if n > 0 {
                        count += n;
                    } else if done_rx.load(Ordering::Acquire) {
                        break;
                    } else {
                        ThreadHints::on_spin_wait();
                    }
                }
                *slot = (count, copy_rx.receiver().lapped_count());
            });
        }
    });

    println!(
        "broadcast_pubsub: sent={}, sub0=(recv={}, lapped={}), sub1=(recv={}, lapped={})",
        TOTAL, stats[0].0, stats[0].1, stats[1].0, stats[1].1
    );
}
