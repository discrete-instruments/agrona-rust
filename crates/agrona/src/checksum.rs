#[cfg(feature = "alloc")]
use crate::buffer::{maybe_check_bounds, DirectBuffer};

const fn build_crc_tables(poly: u32) -> [[u32; 256]; 8] {
    let mut tables = [[0u32; 256]; 8];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut k = 0usize;
        while k < 8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ poly;
            } else {
                crc >>= 1;
            }
            k += 1;
        }
        tables[0][i] = crc;
        i += 1;
    }
    let mut t = 1usize;
    while t < 8 {
        let mut i = 0usize;
        while i < 256 {
            let prev = tables[t - 1][i];
            tables[t][i] = (prev >> 8) ^ tables[0][(prev & 0xFF) as usize];
            i += 1;
        }
        t += 1;
    }
    tables
}

const CRC32_TABLES: [[u32; 256]; 8] = build_crc_tables(0xEDB8_8320);
const CRC32C_TABLES: [[u32; 256]; 8] = build_crc_tables(0x82F6_3B78);

const STRIPE_BYTES: usize = 256;

const fn gf2_matrix_times(mat: &[u32; 32], mut vec: u32) -> u32 {
    let mut sum = 0u32;
    let mut i = 0usize;
    while vec != 0 {
        if (vec & 1) != 0 {
            sum ^= mat[i];
        }
        vec >>= 1;
        i += 1;
    }
    sum
}

const fn gf2_matrix_square(mat: &[u32; 32]) -> [u32; 32] {
    let mut out = [0u32; 32];
    let mut i = 0usize;
    while i < 32 {
        out[i] = gf2_matrix_times(mat, mat[i]);
        i += 1;
    }
    out
}

const fn build_shift_matrix(poly: u32, doublings: usize) -> [u32; 32] {
    // Basis for advancing the reflected CRC accumulator by 1 zero byte (8 bits).
    let mut mat = [0u32; 32];
    let mut i = 0usize;
    while i < 32 {
        let mut crc = 1u32 << i;
        let mut k = 0usize;
        while k < 8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ poly;
            } else {
                crc >>= 1;
            }
            k += 1;
        }
        mat[i] = crc;
        i += 1;
    }
    let mut d = 0usize;
    while d < doublings {
        mat = gf2_matrix_square(&mat);
        d += 1;
    }
    mat
}

const fn build_shift_table(poly: u32, doublings: usize) -> [[u32; 256]; 4] {
    let mat = build_shift_matrix(poly, doublings);
    let mut table = [[0u32; 256]; 4];
    let mut b = 0usize;
    while b < 4 {
        let shift = b * 8;
        let mut v = 0usize;
        while v < 256 {
            table[b][v] = gf2_matrix_times(&mat, (v as u32) << shift);
            v += 1;
        }
        b += 1;
    }
    table
}

#[inline(always)]
fn apply_shift_table(table: &[[u32; 256]; 4], crc: u32) -> u32 {
    table[0][(crc & 0xFF) as usize]
        ^ table[1][((crc >> 8) & 0xFF) as usize]
        ^ table[2][((crc >> 16) & 0xFF) as usize]
        ^ table[3][((crc >> 24) & 0xFF) as usize]
}

// 2^8 = 256 zero bytes; 2^9 = 512 zero bytes.
const CRC32_SHIFT256: [[u32; 256]; 4] = build_shift_table(0xEDB8_8320, 8);
const CRC32_SHIFT512: [[u32; 256]; 4] = build_shift_table(0xEDB8_8320, 9);
const CRC32C_SHIFT256: [[u32; 256]; 4] = build_shift_table(0x82F6_3B78, 8);
const CRC32C_SHIFT512: [[u32; 256]; 4] = build_shift_table(0x82F6_3B78, 9);

#[inline]
fn crc_slicing_by_8(tables: &[[u32; 256]; 8], data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    let mut i = 0usize;
    let len = data.len();

    while i + 8 <= len {
        // SAFETY: i + 8 <= len verified above.
        let lo = u32::from_le(unsafe {
            core::ptr::read_unaligned(data.as_ptr().add(i) as *const u32)
        }) ^ crc;
        let hi = u32::from_le(unsafe {
            core::ptr::read_unaligned(data.as_ptr().add(i + 4) as *const u32)
        });
        crc = tables[7][(lo & 0xFF) as usize]
            ^ tables[6][((lo >> 8) & 0xFF) as usize]
            ^ tables[5][((lo >> 16) & 0xFF) as usize]
            ^ tables[4][((lo >> 24) & 0xFF) as usize]
            ^ tables[3][(hi & 0xFF) as usize]
            ^ tables[2][((hi >> 8) & 0xFF) as usize]
            ^ tables[1][((hi >> 16) & 0xFF) as usize]
            ^ tables[0][((hi >> 24) & 0xFF) as usize];
        i += 8;
    }

    for &b in &data[i..] {
        crc = tables[0][((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }

    !crc
}

/// Stateless, thread-safe checksum calculator matching `org.agrona.checksum.Checksum`.
pub trait Checksum: Send + Sync {
    fn compute(&self, data: &[u8]) -> i32;

    #[inline]
    fn compute_u32(&self, data: &[u8]) -> u32 {
        self.compute(data) as u32
    }

    #[cfg(feature = "alloc")]
    #[inline]
    fn compute_buffer(&self, buf: &dyn DirectBuffer, offset: usize, length: usize) -> i32 {
        maybe_check_bounds(offset, length, buf.capacity());
        let slice = if length == 0 {
            &[]
        } else {
            // SAFETY: bounds checked above against `buf.capacity()`.
            unsafe { core::slice::from_raw_parts(buf.as_ptr().add(offset), length) }
        };
        self.compute(slice)
    }

    /// Computes checksum over a raw buffer address range.
    ///
    /// # Safety
    /// `addr.add(offset)` must be valid for reads of `length` bytes.
    #[inline]
    unsafe fn compute_raw(&self, addr: *const u8, offset: usize, length: usize) -> i32 {
        let slice = if length == 0 {
            &[]
        } else {
            core::slice::from_raw_parts(addr.add(offset), length)
        };
        self.compute(slice)
    }
}

/// IEEE 802.3 CRC-32 checksum implementation matching `org.agrona.checksum.Crc32`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Crc32;

impl Crc32 {
    pub const INSTANCE: Self = Self;

    #[inline]
    pub fn compute_sw(data: &[u8]) -> u32 {
        crc_slicing_by_8(&CRC32_TABLES, data)
    }

    #[cfg(target_arch = "aarch64")]
    #[target_feature(enable = "crc")]
    unsafe fn compute_aarch64(data: &[u8]) -> u32 {
        use core::arch::aarch64::{__crc32b, __crc32d, __crc32h, __crc32w};

        let mut crc = 0xFFFF_FFFF_u32;
        let mut ptr = data.as_ptr();
        let mut remaining = data.len();

        if remaining >= STRIPE_BYTES * 3 + 8 {
            let misalign = (ptr as usize) & 7;
            if misalign != 0 {
                let prefix = 8 - misalign;
                if (prefix & 1) != 0 {
                    crc = __crc32b(crc, *ptr);
                    ptr = ptr.add(1);
                }
                if (prefix & 2) != 0 {
                    crc = __crc32h(crc, core::ptr::read_unaligned(ptr as *const u16).to_le());
                    ptr = ptr.add(2);
                }
                if (prefix & 4) != 0 {
                    crc = __crc32w(crc, core::ptr::read_unaligned(ptr as *const u32).to_le());
                    ptr = ptr.add(4);
                }
                remaining -= prefix;
            }
        }

        while remaining >= STRIPE_BYTES * 3 {
            let mut c0 = crc;
            let mut c1 = 0u32;
            let mut c2 = 0u32;
            let p0 = ptr;
            let p1 = ptr.add(STRIPE_BYTES);
            let p2 = ptr.add(STRIPE_BYTES * 2);
            let mut k = 0usize;
            while k < STRIPE_BYTES {
                let v0 = core::ptr::read_unaligned(p0.add(k) as *const u64).to_le();
                let v1 = core::ptr::read_unaligned(p1.add(k) as *const u64).to_le();
                let v2 = core::ptr::read_unaligned(p2.add(k) as *const u64).to_le();
                c0 = __crc32d(c0, v0);
                c1 = __crc32d(c1, v1);
                c2 = __crc32d(c2, v2);
                k += 8;
            }
            crc = apply_shift_table(&CRC32_SHIFT512, c0)
                ^ apply_shift_table(&CRC32_SHIFT256, c1)
                ^ c2;
            ptr = ptr.add(STRIPE_BYTES * 3);
            remaining -= STRIPE_BYTES * 3;
        }

        while remaining >= 8 {
            let v = core::ptr::read_unaligned(ptr as *const u64).to_le();
            crc = __crc32d(crc, v);
            ptr = ptr.add(8);
            remaining -= 8;
        }
        if remaining >= 4 {
            let v = core::ptr::read_unaligned(ptr as *const u32).to_le();
            crc = __crc32w(crc, v);
            ptr = ptr.add(4);
            remaining -= 4;
        }
        if remaining >= 2 {
            let v = core::ptr::read_unaligned(ptr as *const u16).to_le();
            crc = __crc32h(crc, v);
            ptr = ptr.add(2);
            remaining -= 2;
        }
        if remaining == 1 {
            crc = __crc32b(crc, *ptr);
        }
        !crc
    }

    #[inline]
    pub fn crc32(data: &[u8]) -> u32 {
        #[cfg(all(target_arch = "aarch64", target_feature = "crc"))]
        {
            // SAFETY: compile-time `crc` feature is enabled.
            unsafe { Self::compute_aarch64(data) }
        }
        #[cfg(not(all(target_arch = "aarch64", target_feature = "crc")))]
        {
            #[cfg(all(feature = "std", target_arch = "aarch64", not(target_feature = "crc")))]
            {
                if std::arch::is_aarch64_feature_detected!("crc") {
                    // SAFETY: feature detected above.
                    return unsafe { Self::compute_aarch64(data) };
                }
            }
            Self::compute_sw(data)
        }
    }
}

impl Checksum for Crc32 {
    #[inline]
    fn compute(&self, data: &[u8]) -> i32 {
        Self::crc32(data) as i32
    }
}

/// Castagnoli (RFC 3720) CRC-32C checksum implementation matching `org.agrona.checksum.Crc32c`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Crc32c;

impl Crc32c {
    pub const INSTANCE: Self = Self;

    #[inline]
    pub fn compute_sw(data: &[u8]) -> u32 {
        crc_slicing_by_8(&CRC32C_TABLES, data)
    }

    #[cfg(target_arch = "aarch64")]
    #[target_feature(enable = "crc")]
    unsafe fn compute_aarch64(data: &[u8]) -> u32 {
        use core::arch::aarch64::{__crc32cb, __crc32cd, __crc32ch, __crc32cw};

        let mut crc = 0xFFFF_FFFF_u32;
        let mut ptr = data.as_ptr();
        let mut remaining = data.len();

        if remaining >= STRIPE_BYTES * 3 + 8 {
            let misalign = (ptr as usize) & 7;
            if misalign != 0 {
                let prefix = 8 - misalign;
                if (prefix & 1) != 0 {
                    crc = __crc32cb(crc, *ptr);
                    ptr = ptr.add(1);
                }
                if (prefix & 2) != 0 {
                    crc = __crc32ch(crc, core::ptr::read_unaligned(ptr as *const u16).to_le());
                    ptr = ptr.add(2);
                }
                if (prefix & 4) != 0 {
                    crc = __crc32cw(crc, core::ptr::read_unaligned(ptr as *const u32).to_le());
                    ptr = ptr.add(4);
                }
                remaining -= prefix;
            }
        }

        while remaining >= STRIPE_BYTES * 3 {
            let mut c0 = crc;
            let mut c1 = 0u32;
            let mut c2 = 0u32;
            let p0 = ptr;
            let p1 = ptr.add(STRIPE_BYTES);
            let p2 = ptr.add(STRIPE_BYTES * 2);
            let mut k = 0usize;
            while k < STRIPE_BYTES {
                let v0 = core::ptr::read_unaligned(p0.add(k) as *const u64).to_le();
                let v1 = core::ptr::read_unaligned(p1.add(k) as *const u64).to_le();
                let v2 = core::ptr::read_unaligned(p2.add(k) as *const u64).to_le();
                c0 = __crc32cd(c0, v0);
                c1 = __crc32cd(c1, v1);
                c2 = __crc32cd(c2, v2);
                k += 8;
            }
            crc = apply_shift_table(&CRC32C_SHIFT512, c0)
                ^ apply_shift_table(&CRC32C_SHIFT256, c1)
                ^ c2;
            ptr = ptr.add(STRIPE_BYTES * 3);
            remaining -= STRIPE_BYTES * 3;
        }

        while remaining >= 8 {
            let v = core::ptr::read_unaligned(ptr as *const u64).to_le();
            crc = __crc32cd(crc, v);
            ptr = ptr.add(8);
            remaining -= 8;
        }
        if remaining >= 4 {
            let v = core::ptr::read_unaligned(ptr as *const u32).to_le();
            crc = __crc32cw(crc, v);
            ptr = ptr.add(4);
            remaining -= 4;
        }
        if remaining >= 2 {
            let v = core::ptr::read_unaligned(ptr as *const u16).to_le();
            crc = __crc32ch(crc, v);
            ptr = ptr.add(2);
            remaining -= 2;
        }
        if remaining == 1 {
            crc = __crc32cb(crc, *ptr);
        }
        !crc
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "sse4.2")]
    unsafe fn compute_x86_64(data: &[u8]) -> u32 {
        use core::arch::x86_64::{
            _mm_crc32_u16, _mm_crc32_u32, _mm_crc32_u64, _mm_crc32_u8,
        };

        let mut crc = 0xFFFF_FFFF_u32;
        let mut ptr = data.as_ptr();
        let mut remaining = data.len();

        if remaining >= STRIPE_BYTES * 3 + 8 {
            let misalign = (ptr as usize) & 7;
            if misalign != 0 {
                let prefix = 8 - misalign;
                if (prefix & 1) != 0 {
                    crc = _mm_crc32_u8(crc, *ptr);
                    ptr = ptr.add(1);
                }
                if (prefix & 2) != 0 {
                    crc = _mm_crc32_u16(crc, core::ptr::read_unaligned(ptr as *const u16).to_le());
                    ptr = ptr.add(2);
                }
                if (prefix & 4) != 0 {
                    crc = _mm_crc32_u32(crc, core::ptr::read_unaligned(ptr as *const u32).to_le());
                    ptr = ptr.add(4);
                }
                remaining -= prefix;
            }
        }

        while remaining >= STRIPE_BYTES * 3 {
            let mut c0 = crc;
            let mut c1 = 0u32;
            let mut c2 = 0u32;
            let p0 = ptr;
            let p1 = ptr.add(STRIPE_BYTES);
            let p2 = ptr.add(STRIPE_BYTES * 2);
            let mut k = 0usize;
            while k < STRIPE_BYTES {
                let v0 = core::ptr::read_unaligned(p0.add(k) as *const u64).to_le();
                let v1 = core::ptr::read_unaligned(p1.add(k) as *const u64).to_le();
                let v2 = core::ptr::read_unaligned(p2.add(k) as *const u64).to_le();
                c0 = _mm_crc32_u64(c0 as u64, v0) as u32;
                c1 = _mm_crc32_u64(c1 as u64, v1) as u32;
                c2 = _mm_crc32_u64(c2 as u64, v2) as u32;
                k += 8;
            }
            crc = apply_shift_table(&CRC32C_SHIFT512, c0)
                ^ apply_shift_table(&CRC32C_SHIFT256, c1)
                ^ c2;
            ptr = ptr.add(STRIPE_BYTES * 3);
            remaining -= STRIPE_BYTES * 3;
        }

        while remaining >= 8 {
            let v = core::ptr::read_unaligned(ptr as *const u64).to_le();
            crc = _mm_crc32_u64(crc as u64, v) as u32;
            ptr = ptr.add(8);
            remaining -= 8;
        }
        if remaining >= 4 {
            let v = core::ptr::read_unaligned(ptr as *const u32).to_le();
            crc = _mm_crc32_u32(crc, v);
            ptr = ptr.add(4);
            remaining -= 4;
        }
        if remaining >= 2 {
            let v = core::ptr::read_unaligned(ptr as *const u16).to_le();
            crc = _mm_crc32_u16(crc, v);
            ptr = ptr.add(2);
            remaining -= 2;
        }
        if remaining == 1 {
            crc = _mm_crc32_u8(crc, *ptr);
        }
        !crc
    }

    #[inline]
    pub fn crc32c(data: &[u8]) -> u32 {
        #[cfg(any(
            all(target_arch = "aarch64", target_feature = "crc"),
            all(target_arch = "x86_64", target_feature = "sse4.2")
        ))]
        {
            #[cfg(all(target_arch = "aarch64", target_feature = "crc"))]
            {
                // SAFETY: compile-time `crc` feature is enabled.
                unsafe { Self::compute_aarch64(data) }
            }
            #[cfg(all(target_arch = "x86_64", target_feature = "sse4.2"))]
            {
                // SAFETY: compile-time `sse4.2` feature is enabled.
                unsafe { Self::compute_x86_64(data) }
            }
        }
        #[cfg(not(any(
            all(target_arch = "aarch64", target_feature = "crc"),
            all(target_arch = "x86_64", target_feature = "sse4.2")
        )))]
        {
            #[cfg(all(feature = "std", target_arch = "aarch64", not(target_feature = "crc")))]
            {
                if std::arch::is_aarch64_feature_detected!("crc") {
                    // SAFETY: feature detected above.
                    return unsafe { Self::compute_aarch64(data) };
                }
            }
            #[cfg(all(feature = "std", target_arch = "x86_64", not(target_feature = "sse4.2")))]
            {
                if std::arch::is_x86_feature_detected!("sse4.2") {
                    // SAFETY: feature detected above.
                    return unsafe { Self::compute_x86_64(data) };
                }
            }
            Self::compute_sw(data)
        }
    }
}

impl Checksum for Crc32c {
    #[inline]
    fn compute(&self, data: &[u8]) -> i32 {
        Self::crc32c(data) as i32
    }
}
