use core::hash::{Hash, Hasher};

pub const DEFAULT_LOAD_FACTOR: f32 = 0.65;
const FAST_HASH_SEED: u64 = 0x9e37_79b9_7f4a_7c15;
const FAST_HASH_PRIME: u64 = 0x517c_c1b7_2722_0a95;

/// Fast non-cryptographic hasher that feeds into Agrona's SplitMix64 mixer.
struct FastHasher {
    state: u64,
}

impl Default for FastHasher {
    #[inline]
    fn default() -> Self {
        Self {
            state: FAST_HASH_SEED,
        }
    }
}

impl Hasher for FastHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.state
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let len = bytes.len();
        let mut h = (self.state ^ (len as u64))
            .rotate_left(5)
            .wrapping_mul(FAST_HASH_PRIME);
        let ptr = bytes.as_ptr();
        let mut i = 0usize;
        while i + 8 <= len {
            // SAFETY: `i + 8 <= len`.
            let k = u64::from_le(unsafe { core::ptr::read_unaligned(ptr.add(i) as *const u64) });
            h = (h ^ k).rotate_left(17).wrapping_mul(FAST_HASH_PRIME);
            i += 8;
        }
        if i + 4 <= len {
            // SAFETY: `i + 4 <= len`.
            let k =
                u32::from_le(unsafe { core::ptr::read_unaligned(ptr.add(i) as *const u32) }) as u64;
            h = (h ^ k).rotate_left(13).wrapping_mul(FAST_HASH_PRIME);
            i += 4;
        }
        if i + 2 <= len {
            // SAFETY: `i + 2 <= len`.
            let k =
                u16::from_le(unsafe { core::ptr::read_unaligned(ptr.add(i) as *const u16) }) as u64;
            h = (h ^ k).rotate_left(9).wrapping_mul(FAST_HASH_PRIME);
            i += 2;
        }
        if i < len {
            // SAFETY: `i < len`.
            h = (h ^ unsafe { *ptr.add(i) } as u64)
                .rotate_left(5)
                .wrapping_mul(FAST_HASH_PRIME);
        }
        self.state = h;
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.write_u64(i as u64);
    }

    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.write_u64(i as u64);
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.write_u64(i as u64);
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.state = (self.state ^ i)
            .rotate_left(17)
            .wrapping_mul(FAST_HASH_PRIME);
    }

    #[inline]
    fn write_u128(&mut self, i: u128) {
        self.write_u64(i as u64);
        self.write_u64((i >> 64) as u64);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.write_u64(i as u64);
    }

    #[inline]
    fn write_i8(&mut self, i: i8) {
        self.write_u64(i as u64);
    }

    #[inline]
    fn write_i16(&mut self, i: i16) {
        self.write_u64(i as u64);
    }

    #[inline]
    fn write_i32(&mut self, i: i32) {
        self.write_u64(i as u64);
    }

    #[inline]
    fn write_i64(&mut self, i: i64) {
        self.write_u64(i as u64);
    }

    #[inline]
    fn write_i128(&mut self, i: i128) {
        self.write_u128(i as u128);
    }

    #[inline]
    fn write_isize(&mut self, i: isize) {
        self.write_u64(i as u64);
    }
}

/// Hash functions and compound key helpers matching `org.agrona.collections.Hashing`.
pub struct Hashing;

impl Hashing {
    pub const DEFAULT_LOAD_FACTOR: f32 = DEFAULT_LOAD_FACTOR;

    #[inline]
    pub const fn hash_i32(value: i32) -> i32 {
        let mut x = value as u32;
        x = ((x >> 16) ^ x).wrapping_mul(0x119d_e1f3);
        x = ((x >> 16) ^ x).wrapping_mul(0x119d_e1f3);
        x = (x >> 16) ^ x;
        x as i32
    }

    #[inline]
    const fn splitmix64(mut x: u64) -> u64 {
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        x ^ (x >> 31)
    }

    #[inline]
    pub const fn hash_i64(value: i64) -> i32 {
        let x = Self::splitmix64(value as u64);
        (x as i32) ^ ((x >> 32) as i32)
    }

    #[inline]
    pub const fn hash_i32_masked(value: i32, mask: usize) -> usize {
        (Self::hash_i32(value) as u32 as usize) & mask
    }

    #[inline]
    pub const fn hash_i64_masked(value: i64, mask: usize) -> usize {
        (Self::hash_i64(value) as u32 as usize) & mask
    }

    #[inline]
    pub const fn even_hash_i32(value: i32, mask: usize) -> usize {
        let hash = Self::hash_i32(value);
        let even = hash.wrapping_shl(1).wrapping_sub(hash.wrapping_shl(8));
        (even as u32 as usize) & mask
    }

    #[inline]
    pub const fn even_hash_i64(value: i64, mask: usize) -> usize {
        let hash = Self::hash_i64(value);
        let even = hash.wrapping_shl(1).wrapping_sub(hash.wrapping_shl(8));
        (even as u32 as usize) & mask
    }

    #[inline]
    pub fn hash_object<T: Hash + ?Sized>(value: &T) -> i32 {
        let mut hasher = FastHasher::default();
        value.hash(&mut hasher);
        Self::hash_i64(hasher.finish() as i64)
    }

    #[inline]
    pub fn hash_object_masked<T: Hash + ?Sized>(value: &T, mask: usize) -> usize {
        (Self::hash_object(value) as u32 as usize) & mask
    }

    /// Computes a full 64-bit SplitMix64-finalized hash for an object key.
    #[inline]
    pub fn hash_object_u64<T: Hash + ?Sized>(value: &T) -> u64 {
        let mut hasher = FastHasher::default();
        value.hash(&mut hasher);
        Self::splitmix64(hasher.finish())
    }

    /// Extracts primary table slot (`hash & mask`) and non-zero 7-bit control tag
    /// `H2 = ((hash >> 57) as u8) | 0x80` (`0x80..=0xFF`, while `0x00` means empty).
    #[inline(always)]
    pub const fn slot_and_tag_from_u64(hash: u64, mask: usize) -> (usize, u8) {
        let slot = (hash as usize) & mask;
        let tag = ((hash >> 57) as u8) | 0x80;
        (slot, tag)
    }

    /// Computes both the primary masked table slot (`hash & mask`) and a non-zero 7-bit control
    /// tag `H2 = ((hash >> 57) as u8) | 0x80` (`0x80..=0xFF`, while `0x00` means empty).
    #[inline]
    pub fn hash_object_slot_and_tag<T: Hash + ?Sized>(value: &T, mask: usize) -> (usize, u8) {
        Self::slot_and_tag_from_u64(Self::hash_object_u64(value), mask)
    }

    #[inline]
    pub const fn compound_key(key_part_a: i32, key_part_b: i32) -> i64 {
        ((key_part_a as i64) << 32) | ((key_part_b as u32) as i64)
    }

    #[inline]
    pub const fn unpack_key_a(compound: i64) -> i32 {
        (compound >> 32) as i32
    }

    #[inline]
    pub const fn unpack_key_b(compound: i64) -> i32 {
        compound as i32
    }
}
