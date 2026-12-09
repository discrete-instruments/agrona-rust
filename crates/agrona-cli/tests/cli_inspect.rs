use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use agrona::buffer::AtomicBuffer;
use agrona::concurrent::broadcast::{BroadcastBufferDescriptor, BroadcastTransmitter};
use agrona::concurrent::errors::DistinctErrorLog;
use agrona::concurrent::ringbuffer::{OneToOneRingBuffer, RingBuffer, RingBufferDescriptor};
use agrona::concurrent::status::CountersManager;
use agrona::concurrent::{EpochClock, SystemEpochClock};
use agrona::{IoUtil, MarkFile, SemanticVersion};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "agrona_cli_test_{name}_{}_{}",
            std::process::id(),
            id
        ));
        let _ = IoUtil::delete(&dir, true);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = IoUtil::delete(&self.0, true);
    }
}

#[test]
fn cli_inspects_all_shared_memory_formats_and_reports_errors() {
    let tmp = TempDir::new("all");
    let now_ms = SystemEpochClock::INSTANCE.time();

    // 1. mark-file
    let mf_path = tmp.path().join("service.mark");
    {
        let mapped = IoUtil::map_new_file(&mf_path, 64, true).unwrap();
        let mf = MarkFile::from_mapped(mapped, 0, 8).unwrap();
        mf.signal_ready(SemanticVersion::compose(2, 9, 0).unwrap());
        mf.timestamp_release(now_ms);
    }
    let out = agrona_cli::run_args([
        "mark-file",
        mf_path.to_str().unwrap(),
        "--timeout-ms",
        "60000",
    ])
    .unwrap();
    assert!(out.contains("2.9.0"), "{out}");
    assert!(out.contains("status:    ACTIVE"), "{out}");

    // 2. error-log
    let err_path = tmp.path().join("errors.dat");
    {
        let mapped = IoUtil::map_new_file(&err_path, 4096, true).unwrap();
        let log = DistinctErrorLog::new(mapped).unwrap();
        assert!(log.record_message("cli-test-error"));
    }
    let out = agrona_cli::run_args(["error-log", err_path.to_str().unwrap()]).unwrap();
    assert!(out.contains("has_errors=true"), "{out}");
    assert!(out.contains("observations=1"), "{out}");
    assert!(out.contains("cli-test-error"), "{out}");

    // 3. counters
    let meta_path = tmp.path().join("counters-meta.dat");
    let val_path = tmp.path().join("counters-values.dat");
    {
        let meta = IoUtil::map_new_file(&meta_path, 512 * 4, true).unwrap();
        let vals = IoUtil::map_new_file(&val_path, 128 * 4, true).unwrap();
        let mut cm = CountersManager::new(meta, vals).unwrap();
        let id = cm
            .allocate_with_key("rx-frames", 42, |k| {
                k[0] = 0xCA;
                k[1] = 0xFE;
            })
            .unwrap();
        cm.set_counter_value(id, 9876).unwrap();
        cm.set_counter_registration_id(id, 11).unwrap();
    }
    let out = agrona_cli::run_args([
        "counters",
        meta_path.to_str().unwrap(),
        val_path.to_str().unwrap(),
    ])
    .unwrap();
    assert!(out.contains("label=\"rx-frames\""), "{out}");
    assert!(out.contains("value=9876"), "{out}");
    assert!(out.contains("key=0xcafe"), "{out}");

    // 4. ring-buffer
    let rb_path = tmp.path().join("ring.dat");
    {
        let mapped =
            IoUtil::map_new_file(&rb_path, 1024 + RingBufferDescriptor::TRAILER_LENGTH, true)
                .unwrap();
        let rb = OneToOneRingBuffer::new(mapped).unwrap();
        assert!(rb.write(7, b"hello-rb").unwrap());
    }
    let out = agrona_cli::run_args(["ring-buffer", rb_path.to_str().unwrap()]).unwrap();
    assert!(out.contains("data_capacity:       1024"), "{out}");
    assert!(out.contains("buffered_bytes:      16"), "{out}");

    // 5. broadcast
    let bc_path = tmp.path().join("broadcast.dat");
    {
        let mapped = IoUtil::map_new_file(
            &bc_path,
            1024 + BroadcastBufferDescriptor::TRAILER_LENGTH,
            true,
        )
        .unwrap();
        let mut tx = BroadcastTransmitter::new(mapped).unwrap();
        tx.transmit(5, b"hello-bc").unwrap();
    }
    let out = agrona_cli::run_args(["broadcast", bc_path.to_str().unwrap()]).unwrap();
    assert!(out.contains("data_capacity: 1024"), "{out}");
    assert!(out.contains("type_id=5"), "{out}");

    // 6. hexdump
    let hex_path = tmp.path().join("raw.bin");
    {
        let mapped = IoUtil::map_new_file(&hex_path, 64, true).unwrap();
        // SAFETY: `mapped` is exclusively owned in this scope.
        unsafe {
            let slice = core::slice::from_raw_parts_mut(mapped.raw_ptr(), mapped.capacity());
            slice[..b"AgronaHexTest".len()].copy_from_slice(b"AgronaHexTest");
        }
    }
    let out = agrona_cli::run_args([
        "hexdump",
        hex_path.to_str().unwrap(),
        "--offset",
        "0",
        "--length",
        "32",
    ])
    .unwrap();
    assert!(out.contains("AgronaHexTest"), "{out}");

    // Help & error paths
    assert!(agrona_cli::run_args(["--help"]).unwrap().contains("USAGE:"));
    assert!(agrona_cli::run_args::<[&str; 0], &str>([]).is_err());
    assert!(agrona_cli::run_args(["unknown-cmd"]).is_err());
    assert!(agrona_cli::run_args([
        "mark-file",
        tmp.path().join("missing.mark").to_str().unwrap()
    ])
    .is_err());
    assert!(
        agrona_cli::run_args(["hexdump", hex_path.to_str().unwrap(), "--offset", "999"]).is_err()
    );

    // 7. Corrupt / unaligned broadcast header is reported cleanly without panicking.
    let bad_bc_path = tmp.path().join("bad_broadcast.dat");
    {
        let mapped = IoUtil::map_new_file(
            &bad_bc_path,
            1024 + BroadcastBufferDescriptor::TRAILER_LENGTH,
            true,
        )
        .unwrap();
        mapped.put_i64_ordered(1024 + BroadcastBufferDescriptor::TAIL_COUNTER_OFFSET, 16);
        mapped.put_i64_ordered(1024 + BroadcastBufferDescriptor::LATEST_COUNTER_OFFSET, 1);
    }
    let bad_bc_out = agrona_cli::run_args(["broadcast", bad_bc_path.to_str().unwrap()]).unwrap();
    assert!(
        bad_bc_out.contains("corrupt/unaligned header"),
        "{bad_bc_out}"
    );

    // 8. mark-file --timestamp-offset overflow or OOB is rejected cleanly.
    let ovf_off = (usize::MAX - 4).to_string();
    assert!(agrona_cli::run_args([
        "mark-file",
        mf_path.to_str().unwrap(),
        "--timestamp-offset",
        &ovf_off,
    ])
    .is_err());
    assert!(agrona_cli::run_args([
        "mark-file",
        mf_path.to_str().unwrap(),
        "--timestamp-offset",
        "128",
    ])
    .is_err());

    // 9. Truncated files are rejected cleanly across subcommands.
    let tiny_path = tmp.path().join("tiny.dat");
    fs::write(&tiny_path, b"1234").unwrap();
    assert!(agrona_cli::run_args(["ring-buffer", tiny_path.to_str().unwrap()]).is_err());
    assert!(agrona_cli::run_args(["broadcast", tiny_path.to_str().unwrap()]).is_err());
    assert!(agrona_cli::run_args(["mark-file", tiny_path.to_str().unwrap()]).is_err());
    assert!(agrona_cli::run_args(["ring-buffer", tmp.path().to_str().unwrap()]).is_err());

    // 10. `--` end-of-options allows dash-prefixed filenames and subcommand `--help` works.
    let dash_path = tmp.path().join("-dash-hex.bin");
    fs::write(&dash_path, b"DashHex").unwrap();
    let dash_out = agrona_cli::run_args(["hexdump", "--", dash_path.to_str().unwrap()]).unwrap();
    assert!(dash_out.contains("DashHex"), "{dash_out}");
    assert!(agrona_cli::run_args(["hexdump", "--help"])
        .unwrap()
        .ends_with('\n'));

    // 11. Real binary invocation exits 0 with trailing newline.
    let output = Command::new(env!("CARGO_BIN_EXE_agrona-inspect"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        stdout.contains("USAGE:") && stdout.ends_with('\n'),
        "{stdout}"
    );
}
