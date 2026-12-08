# agrona

High-performance primitives, buffers, open-addressing collections, concurrent queues, and byte-for-byte wire-compatible off-heap IPC data structures ported from Real Logic [Agrona](https://github.com/real-logic/agrona) (`2.8.0-SNAPSHOT`), with zero external crate dependencies.

## Features

- **Zero external dependencies**: Pure Rust `std` + minimal internal POSIX FFI (`src/sys.rs`), MSRV `1.80`.
- **Wire-compatible IPC**: Exact byte offsets and atomic memory orderings for `OneToOneRingBuffer`, `ManyToOneRingBuffer`, `BroadcastTransmitter`/`BroadcastReceiver`/`CopyBroadcastReceiver`, `CountersReader`/`CountersManager`/`AtomicCounter`/`Position`/`StatusIndicator`, `DistinctErrorLog`/`ErrorLogReader`, `MarkFile`, `SnowflakeIdGenerator`, `Crc32`/`Crc32c`, and `SemanticVersion`.
- **Cache-aware collections**: Open-addressing primitive & object hash maps/sets (`Int2IntHashMap`, `Object2ObjectHashMap` with 1-byte H2 `ctrl` tags, `IntHashSet`, `Int2ObjectCache`, O(1) `IntLruCache`/`LongLruCache`), `BitSet`, `IntArrayList`, and `IntArrayQueue`.
- **Lock-free concurrency**: Cache-line padded (`CachePadded`) SPSC/MPSC/MPMC bounded array queues (`split()` handles), MPSC linked queue, idle strategies, `DeadlineTimerWheel`, `AgentRunner`, `OffsetEpochNanoClock`, and `ShutdownSignalBarrier`.
- **Hardware-accelerated codecs**: `aarch64` CRC / `x86_64` SSE4.2 checksums with slicing-by-8 fallback, plus SWAR ASCII numeric codecs.
- **Optional feature**: `disable-bounds-checks` elides redundant hot-path bounds/alignment checks on `DirectBuffer` / `MutableDirectBuffer` / `AtomicBuffer`.

## Installation

Pin in `Cargo.toml`:

```toml
[dependencies]
agrona = { git = "https://github.com/jstadeusiak/agrona-rust.git", tag = "v2.9.0" }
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

## Workspace Companion Crates

- `agrona-cli` (`agrona-inspect`): Read-only shared-memory inspector (`mark-file`, `error-log`, `counters`, `ring-buffer`, `broadcast`, `hexdump`).
- `agrona-benchmarks`: Single-thread and multi-threaded contention microbenchmarks (`cargo run --release -p agrona-benchmarks -- --quick`).
- `agrona-concurrency-tests`: Multi-threaded stress suite and JCStress ports.
