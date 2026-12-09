# Agrona Rust Port (`agrona` v2.11.0)

Full Rust port of Real Logic Agrona (`2.8.0-SNAPSHOT`), keeping the original Java repository intact alongside the Cargo workspace (`Cargo.toml` + `crates/`).

## Workspace Crates & Tooling
- `crates/agrona`: Core library (zero external dependencies; Unix POSIX + Windows Win32 FFI via `src/sys.rs`; `std`, `alloc`, `--no-default-features` pure `core`, and `disable-bounds-checks` Cargo features; crate `README.md`, runnable doc-tests, and `examples/`).
- `crates/agrona-cli` (`agrona-inspect`): Read-only shared-memory and off-heap IPC inspector (`mark-file`, `error-log`, `counters`, `ring-buffer`, `broadcast`, `hexdump`).
- `crates/agrona-concurrency-tests`: Multi-threaded stress suite porting all 20 JCStress tests (`SnowflakeIdGenerator`, `UnsafeBuffer`, `ManyToOneRingBuffer`, `OneToOneRingBuffer`) plus sustained queue, broadcast, counters, and error-log stress tests.
- `crates/agrona-benchmarks`: Microbenchmark runner (`--quick`, `--mt-only`, or full) porting all 8 JMH benchmarks, hardware CRC, collection, ring-buffer, and 7 multi-threaded contention benchmarks.
- `.github/workflows/rust-ci.yml`: Linux, macOS, and Windows Rust CI, `no_std` feature matrix, Miri verification, and MSRV (`1.80.0`) checks.

## Java-to-Rust Module Mapping
| Java Package / Class | Rust Module / Type | Notes |
|---|---|---|
| `org.agrona.BitUtil`, `Verify`, `Strings`, `SemanticVersion`, `ManagedResource`, `CloseHelper`, `ErrorHandler`, `DelegatingErrorHandler` | `agrona::{bit_util, verify, strings, semantic_version, managed_resource, error}` | Pure Rust equivalents |
| `org.agrona.AsciiEncoding`, `AsciiNumberFormatException`, `AsciiSequenceView`, `PrintBufferUtil` | `agrona::{ascii_encoding, error::AsciiNumberFormatError, buffer::{AsciiSequenceView, PrintBufferUtil}}` | Willets/Lemire `const` tables + SWAR 4/8-digit codecs |
| `org.agrona.DirectBuffer`, `MutableDirectBuffer`, `AbstractMutableDirectBuffer`, `ExpandableArrayBuffer`, `ExpandableDirectByteBuffer`, `ExpandableRingBuffer` | `agrona::buffer::{DirectBuffer, MutableDirectBuffer, AlignedBuffer, ExpandableArrayBuffer, ExpandableDirectByteBuffer, ExpandableRingBuffer}` | `AlignedBuffer` allocates exact size at 64B alignment without padding waste |
| `org.agrona.DeadlineTimerWheel` | `agrona::deadline_timer_wheel::DeadlineTimerWheel` | Includes commit #414 re-arming during expired tick poll |
| `org.agrona.IoUtil`, `SystemUtil`, `MarkFile`, `PropertyAction` | `agrona::{io_util, system_util, mark_file}` | RAII `MappedFile` POSIX `mmap`/`munmap`/`msync`; symlink-safe recursive delete |
| `org.agrona.checksum.{Checksum, Crc32, Crc32c}` | `agrona::checksum::{Checksum, Crc32, Crc32c}` | Hardware `aarch64` CRC / `x86_64` SSE4.2 + `const` slicing-by-8 fallback |
| `org.agrona.collections.*` + 20 `Long*` generated classes | `agrona::collections::*` | Monomorphized over sealed `PrimitiveInt` (`i32`/`i64`/`u32`/`u64`) with `Int*`/`Long*` aliases; `BitSet` + `MaybeUninit<V>` inline storage; `Option<V>` eliminates `NullReference` |
| `org.agrona.concurrent.{AtomicBuffer, UnsafeBuffer}` | `agrona::buffer::{AtomicBuffer, UnsafeBuffer, UnsafeBufferRef, UnsafeBufferMut}` | Alignment-checked atomic loads/stores/CAS/RMW + seqlock `Relaxed` bulk copy |
| `org.agrona.concurrent.{OneToOne,ManyToOne,ManyToMany}ConcurrentArrayQueue`, `ManyToOneConcurrentLinkedQueue` | `agrona::concurrent::queues::*` | Inline `MaybeUninit<T>`, `CachePadded` (128B on `aarch64`, 64B elsewhere), compile-time `split()` handles |
| `org.agrona.concurrent.{clocks, IdleStrategy, Agent*, ShutdownSignalBarrier, SnowflakeIdGenerator, CountedErrorHandler, NoOpLock}` | `agrona::concurrent::{clocks, idle_strategy, agent, shutdown_barrier, snowflake, CountedErrorHandler, NoOpLock}` | Lock-free seqlock `OffsetEpochNanoClock`; async-signal-safe self-pipe hook |
| `org.agrona.concurrent.affinity.ThreadAffinity` | `agrona::concurrent::affinity::ThreadAffinity` | Linux `sched_setaffinity`/`sched_getaffinity`; returns `Unsupported` elsewhere |
| `org.agrona.concurrent.ringbuffer.*` | `agrona::concurrent::ringbuffer::*` | Byte-for-byte wire-compatible with Java Agrona/Aeron |
| `org.agrona.concurrent.broadcast.*` | `agrona::concurrent::broadcast::*` | Byte-for-byte wire-compatible; `Release` intent fence + `Acquire` validate fence + atomic `Relaxed` payload copy |
| `org.agrona.concurrent.errors.*` | `agrona::concurrent::errors::*` | Byte-for-byte wire-compatible `DistinctErrorLog` + `ErrorLogReader` |
| `org.agrona.concurrent.status.*` | `agrona::concurrent::status::*` | Byte-for-byte wire-compatible `CountersReader`, `CountersManager`, `ConcurrentCountersManager`, `AtomicCounter`, `Position`, `StatusIndicator` |
| `org.agrona.io.*`, `org.agrona.sbe.*`, `org.agrona.console.ContinueBarrier`, `org.agrona.hints.ThreadHints` | `agrona::{io, sbe, console, hints}` | `Read`/`Write`/`Seek` stream adapters and SBE flyweight traits |
| `org.agrona.generation.{OutputManager, DynamicPackageOutputManager, PackageOutputManager, StringWriterOutputManager, SpecialisationGenerator}` | `agrona::generation::*` | Textual output managers and `int -> long` specialization generator |

### Omitted JVM-Only Components
- `UnsafeApi`, `LangUtil`, `References`, `SharedLibraryLoader`, `buildSrc` bytecode/source generators, `nio::TransportPoller` (`java.nio.channels.Selector`), and `javax.tools` compiler wrappers (`CompilerUtil`, `CharSequenceJavaFileObject`, `JavaClassObject`, `ClassFileManager`, `DoNotSub`).

## Wire Compatibility & Upstream Fixes
- All off-heap IPC layouts (`RingBuffer`, `Broadcast`, `DistinctErrorLog`, `CountersReader`/`CountersManager`, `MarkFile`, `SnowflakeIdGenerator`, `SemanticVersion`) match Java Agrona's byte offsets, endianness (native order), alignment rules, and atomic memory orderings.
- Applied upstream fixes and hardened edge cases:
  - Fixed `ReleaseAcquireInt` JCStress expectation to forbid `(1, 0)`.
  - Preserved unaligned `index = 3` in `SetMemoryBenchmark` (fixing Java line 77 clobbering).
  - Fixed `Object2PrimCounterMap` key drop on return to `initial_value` and resize overflow check.
  - Fixed `Long2ObjectCache` capacity multiplication overflow check and single-shift overwrite in `Prim2ObjectCache::put`.
  - Fixed `BackoffIdleStrategy` park-period doubling overflow (`saturating_mul(2)`).
  - Fixed `OffsetEpochNanoClock` signed midpoint overflow and zero-interval recursion.
  - Fixed `DeadlineTimerWheel` negative ID bounds check and `NULL_DEADLINE` rejection.
  - Fixed `CopyBroadcastReceiver` lap-safe bounds validation before scratch copy.
  - Fixed `ManyToOne`/`OneToOneRingBuffer::controlled_read` `max_block_length` update on `Action::Commit`.

### Parity & Performance Optimization Highlights
- **Buffers & Utilities**:
  - `AlignedBuffer::as_unsafe_buffer()` and `MappedFile::as_unsafe_buffer()` are `unsafe fn` requiring callers to uphold buffer lifetime guarantees; `AtomicBuffer` write methods enforce `assert_writable()`.
  - `BitUtil::from_hex` and `BitUtil::from_hex_bytes` reject odd lengths and non-ASCII/non-hex bytes via a 256-entry sentinel table; `AsciiEncoding::write_natural_int_ascii_from_end` validates non-negative inputs and destination bounds; `Crc32`/`Crc32c` use 8-byte alignment prologues and 3x256B stripes when hardware instructions are active.
  - `DeadlineTimerWheel` supports `TimeUnit::{Minutes, Hours, Days}`, `Clone`, `free_hints` slot scan acceleration, `now == i64::MAX` (`NULL_DEADLINE`) expiry, and re-entrant `schedule_timer` during `poll()` without slot stealing.
- **Collections**:
  - `PrimLruCache` uses O(1) flat intrusive doubly-linked lists plus a pre-sized `Prim2PrimHashMap<K, u32>` index and panic-safe closer eviction.
  - `Object2ObjectHashMap`, `ObjectHashSet`, and `Object2PrimHashMap` use 1-byte H2 metadata tags (`ctrl: Box<[u8]>`) to filter probe collisions before key equality checks.
  - All `MaybeUninit` collections implement panic-safe `Drop` guards (`unlink`/`clear` before element drop and `RehashGuard` rollback), exact `compact()` capacity thresholds, `reserve`, `Index`, `FromIterator`, `Extend`, and `IntoIterator`.
- **Concurrent Queues & Runtime**:
  - `OneToOneConcurrentArrayQueue` and `ManyToOneConcurrentArrayQueue` batch consumer `head` `Release` updates via unwind-safe `HeadGuard` and harden wrap-around / stale-cache handling in `drain_unchecked` and `offer_unchecked`.
  - `ManyToManyConcurrentArrayQueue` uses strided slot permutations (`capacity >= 16`) to cut false sharing and adds `peek` / `*_shared` batch drains.
  - `SnowflakeIdGenerator` packs sequence/node/timestamp into a single `AtomicU64` CAS loop; `OffsetEpochNanoClock` uses lock-free `CachePadded<SeqlockSnapshot>` reads; `AgentRunner` exposes `start_with_builder`, `thread()`, and `unpark()`, with an unwind-safe `OnCloseGuard`.
- **Off-Heap IPC**:
  - `RingBuffer` adds `write_buffer`, `read_all`, and `controlled_read_all` alongside raw aligned trailer helpers.
  - `BroadcastTransmitter` / `BroadcastReceiver` use `Release`/`Acquire` intent-validation fences, torn-header detection, `transmit_buffer`, and `CopyBroadcastReceiver::with_scratch_length`.
  - `DistinctErrorLog` uses `RwLock<LogState>` double-checked locking, collision-checked `message_offsets`, zero-copy `ErrorLogReader::read` + `read_with_consumer`, and `ErrorCharset`.
  - `CountersReader::for_each_metadata` passes zero-copy key views directly into `meta_data_buffer`; `CountersManager` / `ConcurrentCountersManager` add `allocate_with_key_buffer`, `new_counter*`, and unwind-safe rollback; `AtomicCounter`, `UnsafeBufferPosition`, and `UnsafeBufferStatusIndicator` verify alignment/bounds in `new()` and auto-derive `Send`/`Sync` from the backing `AtomicBuffer`.
- **Windows Native FFI & `no_std` + `alloc` Support**:
  - `crates/agrona/src/sys.rs`, `io_util.rs`, `mark_file.rs`, `concurrent/affinity.rs`, and `concurrent/shutdown_barrier.rs` now support native Windows Win32 APIs (`CreateFileMappingW`/`MapViewOfFile`, `SetThreadAffinityMask`/`GetProcessAffinityMask`, `SetConsoleCtrlHandler`) without external dependencies.
  - `Cargo.toml` splits `default = ["std"]` and `std = ["alloc"]`, enabling pure `core` builds (`--no-default-features` for `checksum`, `concurrent::clocks` traits + `Cached*Clock`/`FnClock`, `CachePadded`, `NoOpLock`, `hints`, `managed_resource`, core `semantic_version`) and `no_std + alloc` builds (`--no-default-features --features alloc` for `buffer`, `collections`, `concurrent::{ringbuffer, broadcast, queues}`, `deadline_timer_wheel`, `ascii_encoding`, `bit_util`, `sbe`, `verify`, `strings`, and `error`), replacing `f64::ceil` with pure `core` `ceil_nonneg_usize`.
- **Aeron Shared-Memory & RAII Ergonomics**:
  - Added `BufferSlice<B>` for partitioning owned shared mappings (`Arc<MappedFile>`) across independent IPC handles without `unsafe`.
  - Added `AtomicBuffer::{set_memory_relaxed, put_buffer_relaxed}` plus little-endian atomic helpers (`get_i{32,64}_{opaque,acquire}_le`, `put_i{32,64}_{opaque,release}_le`).
  - Added RAII `RingBufferClaim` (`try_claim_guard`, auto-abort on `Drop`) and `BroadcastTransmitter::transmit_with`.
  - Added `IoUtil::page_size()` and `MappedFile::{pre_touch, pre_touch_write, advise, lock_memory, unlock_memory}` (`madvise`/`mlock` on Unix, `VirtualLock` on Windows).
  - Added `CountersReader::{for_each_with_type_id, find_by_type_id_and_key}`, `CountersManager::new_position*`, and `ConcurrentCountersManager::{new_counter*, new_position*}`.
