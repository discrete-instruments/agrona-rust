# agrona

High-performance primitives, buffers, open-addressing collections, concurrent queues, and byte-for-byte wire-compatible off-heap IPC data structures ported from Real Logic [Agrona](https://github.com/real-logic/agrona) (`2.8.0-SNAPSHOT`), with zero external crate dependencies.

## Features & Platform Support

- **Zero external dependencies**: Pure Rust with internal platform FFI ([src/sys.rs](src/sys.rs)), MSRV `1.80`.
- **Cross-platform native FFI**:
  - **Unix / Linux / macOS / BSD**: POSIX `mmap`/`munmap`/`msync`, `clock_gettime`, `ShutdownSignalBarrier` non-blocking self-pipe `sigaction` hooks, and Linux `sched_setaffinity`/`sched_getaffinity`.
  - **Windows**: Win32 `CreateFileMappingW`/`MapViewOfFile`/`FlushViewOfFile`/`UnmapViewOfFile`, `SetThreadAffinityMask`/`GetProcessAffinityMask`, and `SetConsoleCtrlHandler` for `ShutdownSignalBarrier`.
- **`no_std` + `alloc` support**:
  - `--no-default-features` (pure `core`): `checksum` (`Crc32`, `Crc32c`), `concurrent::{clocks, CachePadded, NoOpLock}` (`EpochClock`, `EpochMicroClock`, `EpochNanoClock`, `NanoClock`, `CachedEpochClock`, `CachedNanoClock`, `FnClock`), `hints`, `managed_resource`, core `semantic_version`.
  - `--no-default-features --features alloc`: `buffer` (including `BufferSlice`), `collections`, `concurrent::{ringbuffer, broadcast, queues}` (including `RingBufferClaim`), `deadline_timer_wheel`, `ascii_encoding`, `bit_util`, `sbe`, `verify`, `strings`, `error`.
  - `default = ["std"]`: Full OS/threading stack (`io_util` with `MemoryAdvice`/`pre_touch`/`lock_memory`, `mark_file`, `system_util`, `agent`, `OffsetEpochNanoClock`, `HighResolutionTimer`, `errors`, `status`, `affinity`, `shutdown_barrier`).
  - `disable-bounds-checks`: Elides hot-path bounds/alignment checks on `DirectBuffer` / `MutableDirectBuffer` / `AtomicBuffer`.

## Installation

Pin in `Cargo.toml`:

```toml
[dependencies]
agrona = { git = "https://github.com/jstadeusiak/agrona-rust.git", tag = "v2.11.0" }
```

For `no_std + alloc` targets (using buffers, collections, and ring/broadcast/queue primitives without OS std):

```toml
[dependencies]
agrona = { git = "https://github.com/jstadeusiak/agrona-rust.git", tag = "v2.11.0", default-features = false, features = ["alloc"] }
```

## Quickstart

```rust
use agrona::buffer::{AlignedBuffer, DirectBuffer};
use agrona::concurrent::ringbuffer::{OneToOneRingBuffer, RingBuffer, RingBufferDescriptor};

let buf = AlignedBuffer::new(1024 + RingBufferDescriptor::TRAILER_LENGTH);
let rb = OneToOneRingBuffer::new(buf).unwrap();

assert!(rb.write(1, b"hello agrona").unwrap());
let count = rb.read_fn(|msg_type_id, buffer, index, length| {
    assert_eq!(msg_type_id, 1);
    assert_eq!(&buffer.as_slice()[index..index + length], b"hello agrona");
}, 1);
assert_eq!(count, 1);
```

## Runnable Examples

```sh
cargo run -p agrona --example ipc_ringbuffer
cargo run -p agrona --example agent_pipeline
cargo run -p agrona --example broadcast_pubsub
cargo run -p agrona --example counters_and_shutdown
```

## Workspace Companion Crates

- `agrona-cli` (`agrona-inspect`): Read-only shared-memory inspector (`mark-file`, `error-log`, `counters`, `ring-buffer`, `broadcast`, `hexdump`).
- `agrona-benchmarks`: Single-thread and multi-threaded contention microbenchmarks (`cargo run --release -p agrona-benchmarks -- --quick`).
- `agrona-concurrency-tests`: Multi-threaded stress suite and JCStress ports.
