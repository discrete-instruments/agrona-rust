use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier};

use agrona::buffer::{AtomicAlignedBuffer, DirectBuffer};
use agrona::concurrent::broadcast::{
    BroadcastBufferDescriptor, BroadcastReceiver, BroadcastTransmitter, CopyBroadcastReceiver,
};
use agrona::ThreadHints;

fn main() {
    const TOTAL: usize = 2_000;
    let buf = Arc::new(AtomicAlignedBuffer::new(
        16_384 + BroadcastBufferDescriptor::TRAILER_LENGTH,
    ));
    let producer_done = AtomicBool::new(false);
    let start_barrier = Barrier::new(3);

    let mut stats = [(0usize, 0i64, 0usize); 2];
    std::thread::scope(|s| {
        let mut tx = BroadcastTransmitter::new(Arc::clone(&buf)).unwrap();
        let tx_bar = &start_barrier;
        let done_tx = &producer_done;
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
            let rx_bar = &start_barrier;
            let done_rx = &producer_done;
            s.spawn(move || {
                rx_bar.wait();
                let mut count = 0usize;
                let mut lapped_errs = 0usize;
                loop {
                    match copy_rx.receive_fn(|ty, b, off, len| {
                        assert_eq!(ty, 1);
                        let _ = &b.as_slice()[off..off + len];
                    }) {
                        Ok(n) if n > 0 => count += n,
                        Ok(_) => {
                            if done_rx.load(Ordering::Acquire) {
                                while let Ok(n) = copy_rx.receive_fn(|ty, b, off, len| {
                                    assert_eq!(ty, 1);
                                    let _ = &b.as_slice()[off..off + len];
                                }) {
                                    if n == 0 {
                                        break;
                                    }
                                    count += n;
                                }
                                break;
                            }
                            ThreadHints::on_spin_wait();
                        }
                        Err(_) => {
                            lapped_errs += 1;
                        }
                    }
                }
                *slot = (count, copy_rx.receiver().lapped_count(), lapped_errs);
            });
        }
    });

    println!(
        "broadcast_pubsub: sent={}, sub0=(recv={}, lapped={}, errs={}), sub1=(recv={}, lapped={}, errs={})",
        TOTAL, stats[0].0, stats[0].1, stats[0].2, stats[1].0, stats[1].1, stats[1].2
    );
}
