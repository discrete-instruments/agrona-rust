use core::hash::{Hash, Hasher};

pub const DEFAULT_LOAD_FACTOR: f32 = 0.65;

/// Fast non-cryptographic hasher that feeds into Agrona's SplitMix64 mixer.
#[derive(Default)]
struct FastHasher {
    state: u64,
}

impl Hasher for FastHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.state
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.state;
        let len = bytes.len();
        let ptr = bytes.as_ptr();
        let mut i = 0usize;
        while i + 8 <= len {
            // SAFETY: `i + 8 <= len`.
            let k = u64::from_le(unsafe { core::ptr::read_unaligned(ptr.add(i) as *const u64) });
            h = (h ^ k).wrapping_mul(0x517c_c1b7_2722_0a95);
            i += 8;
        }
        if i + 4 <= len {
            // SAFETY: `i + 4 <= len`.
            let k = u32::from_le(unsafe { core::ptr::read_unaligned(ptr.add(i) as *const u32) }) as u64;
            h = (h ^ k).wrapping_mul(0x517c_c1b7_2722_0a95);
            i += 4;
        }
        while i < len {
            // SAFETY: `i < len`.
            h = (h ^ unsafe { *ptr.add(i) } as u64).wrapping_mul(0x517c_c1b7_2722_0a95);
            i += 1;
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
        self.state = (self.state ^ i).wrapping_mul(0x517c_c1b7_2722_0a95);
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
    pub const fn hash_i64(value: i64) -> i32 {
        let mut x = value as u64;
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        x ^= x >> 31;
        (x as i32) ^ ((x >> 32) as i32)
    }

    #[inline]
    pub const fn hash_i32_masked(value: i32, mask: usize) -> usize {
        (Self::hash_i32(value) as usize) & mask
    }

    #[inline]
    pub const fn hash_i64_masked(value: i64, mask: usize) -> usize {
        (Self::hash_i64(value) as usize) & mask
    }

    #[inline]
    pub const fn even_hash_i32(value: i32, mask: usize) -> usize {
        let hash = Self::hash_i32(value);
        let even = hash.wrapping_shl(1).wrapping_sub(hash.wrapping_shl(8));
        (even as usize) & mask
    }

    #[inline]
    pub const fn even_hash_i64(value: i64, mask: usize) -> usize {
        let hash = Self::hash_i64(value);
        let even = hash.wrapping_shl(1).wrapping_sub(hash.wrapping_shl(8));
        (even as usize) & mask
    }

    #[inline]
    pub fn hash_object_masked<T: Hash + ?Sized>(value: &T, mask: usize) -> usize {
        let mut hasher = FastHasher::default();
        value.hash(&mut hasher);
        Self::hash_i64_masked(hasher.finish() as i64, mask)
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
