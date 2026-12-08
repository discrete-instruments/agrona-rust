use core::sync::atomic::{AtomicBool, AtomicI64, Ordering};

use crate::concurrent::clocks::{EpochClock, SystemEpochClock};
use crate::concurrent::CachePadded;
use crate::error::AgronaError;
use crate::hints::ThreadHints;

/// Lock-free unique ID generator interface matching `org.agrona.concurrent.IdGenerator`.
pub trait IdGenerator: Send + Sync {
    fn next_id(&self) -> i64;
}

/// Lock-less Twitter Snowflake ID generator matching `org.agrona.concurrent.SnowflakeIdGenerator`
/// bit-for-bit: `[63: sign=0][62..(N+S): rel_timestamp_ms][..(S): node_id][S-1..0: sequence]`.
pub struct SnowflakeIdGenerator<C: EpochClock = SystemEpochClock> {
    timestamp_sequence: CachePadded<AtomicI64>,
    node_id_and_sequence_bits: u32,
    sequence_bits: u32,
    max_node_id: i64,
    max_sequence: i64,
    node_bits: i64,
    timestamp_offset_ms: i64,
    clock: C,
}

impl SnowflakeIdGenerator<SystemEpochClock> {
    pub const UNUSED_BITS: u32 = 1;
    pub const EPOCH_BITS: u32 = 41;
    pub const MAX_NODE_ID_AND_SEQUENCE_BITS: u32 = 22;
    pub const NODE_ID_BITS_DEFAULT: u32 = 10;
    pub const SEQUENCE_BITS_DEFAULT: u32 = 12;

    pub fn new(node_id: i64) -> Result<Self, AgronaError> {
        Self::with_clock(
            Self::NODE_ID_BITS_DEFAULT,
            Self::SEQUENCE_BITS_DEFAULT,
            node_id,
            0,
            SystemEpochClock::INSTANCE,
        )
    }
}

impl<C: EpochClock> SnowflakeIdGenerator<C> {
    pub fn with_clock(
        node_id_bits: u32,
        sequence_bits: u32,
        node_id: i64,
        timestamp_offset_ms: i64,
        clock: C,
    ) -> Result<Self, AgronaError> {
        let node_id_and_sequence_bits = node_id_bits
            .checked_add(sequence_bits)
            .filter(|&sum| sum <= SnowflakeIdGenerator::<SystemEpochClock>::MAX_NODE_ID_AND_SEQUENCE_BITS)
            .ok_or_else(|| {
                AgronaError::InvalidArgument(format!(
                    "too many bits used: node_id_bits={node_id_bits} + sequence_bits={sequence_bits} > {}",
                    SnowflakeIdGenerator::<SystemEpochClock>::MAX_NODE_ID_AND_SEQUENCE_BITS
                ))
            })?;

        let max_node_id = (1i64 << node_id_bits) - 1;
        if node_id < 0 || node_id > max_node_id {
            return Err(AgronaError::InvalidArgument(format!(
                "must be >= 0 && <= {max_node_id}: node_id={node_id}"
            )));
        }

        if timestamp_offset_ms < 0 {
            return Err(AgronaError::InvalidArgument(format!(
                "must be >= 0: timestamp_offset_ms={timestamp_offset_ms}"
            )));
        }

        let now_ms = clock.time();
        if timestamp_offset_ms > now_ms {
            return Err(AgronaError::InvalidArgument(format!(
                "timestamp_offset_ms={timestamp_offset_ms} > now_ms={now_ms}"
            )));
        }

        let max_sequence = (1i64 << sequence_bits) - 1;
        let node_bits = node_id << sequence_bits;

        Ok(Self {
            timestamp_sequence: CachePadded::new(AtomicI64::new(0)),
            node_id_and_sequence_bits,
            sequence_bits,
            max_node_id,
            max_sequence,
            node_bits,
            timestamp_offset_ms,
            clock,
        })
    }

    #[inline]
    pub fn node_id(&self) -> i64 {
        self.node_bits >> self.sequence_bits
    }

    #[inline]
    pub fn timestamp_offset_ms(&self) -> i64 {
        self.timestamp_offset_ms
    }

    #[inline]
    pub fn max_node_id(&self) -> i64 {
        self.max_node_id
    }

    #[inline]
    pub fn max_sequence(&self) -> i64 {
        self.max_sequence
    }

    #[inline]
    pub fn extract_timestamp(&self, id: i64) -> i64 {
        ((id as u64) >> self.node_id_and_sequence_bits) as i64
    }

    #[inline]
    pub fn extract_node_id(&self, id: i64) -> i64 {
        (((id as u64) >> self.sequence_bits) as i64) & self.max_node_id
    }

    #[inline]
    pub fn extract_sequence(&self, id: i64) -> i64 {
        id & self.max_sequence
    }

    /// Generates the next unique ID, spinning if sequence overflows within a millisecond or
    /// if the clock steps backward past sequence capacity, matching Java Agrona's protocol.
    #[inline]
    pub fn next_id(&self) -> i64 {
        loop {
            let old_ts_seq = self.timestamp_sequence.load(Ordering::SeqCst);
            let ts = self.clock.time() - self.timestamp_offset_ms;
            let old_ts = ((old_ts_seq as u64) >> self.node_id_and_sequence_bits) as i64;

            if ts > old_ts {
                let new_ts_seq = ts << self.node_id_and_sequence_bits;
                if self
                    .timestamp_sequence
                    .compare_exchange(old_ts_seq, new_ts_seq, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
                {
                    return new_ts_seq | self.node_bits;
                }
            } else {
                let old_seq = old_ts_seq & self.max_sequence;
                if old_seq < self.max_sequence {
                    let new_ts_seq = old_ts_seq + 1;
                    if self
                        .timestamp_sequence
                        .compare_exchange(
                            old_ts_seq,
                            new_ts_seq,
                            Ordering::SeqCst,
                            Ordering::SeqCst,
                        )
                        .is_ok()
                    {
                        return new_ts_seq | self.node_bits;
                    }
                }
            }

            ThreadHints::on_spin_wait();
        }
    }

    /// Cancellable variant of [`Self::next_id`] that returns `Err` if `cancel` becomes `true`.
    pub fn next_id_cancellable(&self, cancel: &AtomicBool) -> Result<i64, AgronaError> {
        loop {
            let old_ts_seq = self.timestamp_sequence.load(Ordering::SeqCst);
            let ts = self.clock.time() - self.timestamp_offset_ms;
            let old_ts = ((old_ts_seq as u64) >> self.node_id_and_sequence_bits) as i64;

            if ts > old_ts {
                let new_ts_seq = ts << self.node_id_and_sequence_bits;
                if self
                    .timestamp_sequence
                    .compare_exchange(old_ts_seq, new_ts_seq, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
                {
                    return Ok(new_ts_seq | self.node_bits);
                }
            } else {
                let old_seq = old_ts_seq & self.max_sequence;
                if old_seq < self.max_sequence {
                    let new_ts_seq = old_ts_seq + 1;
                    if self
                        .timestamp_sequence
                        .compare_exchange(
                            old_ts_seq,
                            new_ts_seq,
                            Ordering::SeqCst,
                            Ordering::SeqCst,
                        )
                        .is_ok()
                    {
                        return Ok(new_ts_seq | self.node_bits);
                    }
                }
            }

            if cancel.load(Ordering::Acquire) {
                return Err(AgronaError::InvalidState(
                    "SnowflakeIdGenerator cancelled while spinning".to_string(),
                ));
            }
            ThreadHints::on_spin_wait();
        }
    }
}

impl<C: EpochClock> IdGenerator for SnowflakeIdGenerator<C> {
    #[inline]
    fn next_id(&self) -> i64 {
        SnowflakeIdGenerator::next_id(self)
    }
}
