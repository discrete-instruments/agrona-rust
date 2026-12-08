# Agrona Rust Port (`agrona` v2.8.0)

Full Rust port of Real Logic Agrona (`2.8.0-SNAPSHOT`), keeping the original Java repository intact alongside the Cargo workspace (`Cargo.toml` + `crates/`).

## Workspace Crates
- `crates/agrona`: Core library (zero external dependencies; POSIX FFI via `src/sys.rs`, optional `disable-bounds-checks` Cargo feature).
- `crates/agrona-concurrency-tests`: Multi-threaded stress suite porting all 20 JCStress tests (`SnowflakeIdGenerator`, `UnsafeBuffer`, `ManyToOneRingBuffer`, `OneToOneRingBuffer`) plus sustained queue, broadcast, counters, and error-log stress tests.
- `crates/agrona-benchmarks`: Microbenchmark runner (`--quick` or full) porting all 8 JMH benchmarks plus hardware CRC, map, ring buffer, and SPSC queue benchmarks.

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
| `org.agrona.concurrent.broadcast.*` | `agrona::concurrent::broadcast::*` | Byte-for-byte wire-compatible; `SeqCst` intent fence + atomic `Relaxed` payload copy |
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
