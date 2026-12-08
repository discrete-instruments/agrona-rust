use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use agrona::buffer::{AtomicBuffer, DirectBuffer};
use agrona::concurrent::errors::{DistinctErrorLog, ErrorLogReader};
use agrona::concurrent::ringbuffer::{OneToOneRingBuffer, RingBuffer, RingBufferDescriptor};
use agrona::concurrent::status::{AtomicCounter, CountersManager};
use agrona::concurrent::{EpochClock, SystemEpochClock};
use agrona::{IoUtil, MapMode, MarkFile, SemanticVersion, ThreadHints};

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = IoUtil::delete(&self.0, true);
    }
}

fn main() {
    let dir = std::env::temp_dir().join(format!("agrona_example_ipc_{}", std::process::id()));
    let _ = IoUtil::delete(&dir, true);
    fs::create_dir_all(&dir).unwrap();
    let _guard = TempDir(dir.clone());

    // 1. Mark file liveness + semantic version
    let mf_path = dir.join("service.mark");
    let mf = MarkFile::from_mapped(IoUtil::map_new_file(&mf_path, 64, true).unwrap(), 0, 8).unwrap();
    mf.signal_ready(SemanticVersion::compose(2, 9, 0).unwrap());
    mf.timestamp_release(SystemEpochClock::INSTANCE.time());

    // 2. Shared mmap-backed OneToOneRingBuffer across producer & consumer threads
    let rb_path = dir.join("ring.dat");
    let rb_len = 4096 + RingBufferDescriptor::TRAILER_LENGTH;
    let _creator = IoUtil::map_new_file(&rb_path, rb_len, true).unwrap();
    let rb_prod = OneToOneRingBuffer::new(
        IoUtil::map_existing_file(&rb_path, MapMode::ReadWrite).unwrap(),
    )
    .unwrap();
    let rb_cons = OneToOneRingBuffer::new(
        IoUtil::map_existing_file(&rb_path, MapMode::ReadWrite).unwrap(),
    )
    .unwrap();

    // 3. Counters + DistinctErrorLog
    let meta = IoUtil::map_new_file(&dir.join("meta.dat"), 512 * 4, true).unwrap();
    let vals = IoUtil::map_new_file(&dir.join("vals.dat"), 128 * 4, true).unwrap();
    let mut mgr = CountersManager::new(meta, vals).unwrap();
    let cid = mgr.allocate("ipc-messages").unwrap();
    let vals_view = Arc::new(
        IoUtil::map_existing_file(&dir.join("vals.dat"), MapMode::ReadWrite).unwrap(),
    );
    let msg_counter = AtomicCounter::new(Arc::clone(&vals_view), cid).unwrap();

    const COUNT: usize = 1000;
    std::thread::scope(|s| {
        s.spawn(|| {
            for i in 0..COUNT {
                let msg = format!("msg-{i:04}");
                while !rb_prod.write(1, msg.as_bytes()).unwrap() {
                    ThreadHints::on_spin_wait();
                }
            }
        });
        s.spawn(|| {
            let mut seen = 0usize;
            while seen < COUNT {
                let n = rb_cons.read_fn(
                    |_, buf, idx, len| {
                        let _ = &buf.as_slice()[idx..idx + len];
                        seen += 1;
                        msg_counter.increment();
                    },
                    64,
                );
                if n == 0 {
                    ThreadHints::on_spin_wait();
                }
            }
        });
    });

    let err_log = DistinctErrorLog::new(
        IoUtil::map_new_file(&dir.join("errors.dat"), 4096, true).unwrap(),
    )
    .unwrap();
    err_log.record_message("example warning");
    let entries = ErrorLogReader::read(err_log.buffer(), 0, |count, _, _, text| {
        println!("error_log entry: count={count} text={}", text.trim_end());
    });

    println!(
        "ipc_ringbuffer: version={}, counter={}, error_entries={}, raw_ptr={:?}",
        SemanticVersion::format(mf.version_volatile()),
        msg_counter.get(),
        entries,
        vals_view.raw_ptr()
    );
}
