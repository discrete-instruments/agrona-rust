use alloc::alloc::{alloc_zeroed, Layout};
use alloc::boxed::Box;

/// Compact 1-bit-per-slot occupancy bitset backed by `u64` words.
#[derive(Debug, Clone)]
pub struct BitSet {
    words: Box<[u64]>,
}

impl BitSet {
    pub fn new(num_bits: usize) -> Self {
        let num_words = num_bits.div_ceil(64);
        if num_words == 0 {
            return Self {
                words: Box::new([]),
            };
        }
        let layout = Layout::array::<u64>(num_words).expect("bitset layout overflow");
        // SAFETY: `num_words > 0` and `u64` zero-initialized is valid.
        let ptr = unsafe { alloc_zeroed(layout) as *mut u64 };
        assert!(!ptr.is_null(), "OOM allocating BitSet");
        let slice = unsafe { Box::from_raw(core::ptr::slice_from_raw_parts_mut(ptr, num_words)) };
        Self { words: slice }
    }

    #[inline(always)]
    pub fn get(&self, index: usize) -> bool {
        let word = index >> 6;
        let bit = 1u64 << (index & 63);
        (self.words[word] & bit) != 0
    }

    #[inline(always)]
    pub fn set(&mut self, index: usize) {
        let word = index >> 6;
        let bit = 1u64 << (index & 63);
        self.words[word] |= bit;
    }

    #[inline(always)]
    pub fn clear(&mut self, index: usize) {
        let word = index >> 6;
        let bit = 1u64 << (index & 63);
        self.words[word] &= !bit;
    }

    /// # Safety
    /// `(index >> 6) < self.words.len()`.
    #[inline(always)]
    pub unsafe fn get_unchecked(&self, index: usize) -> bool {
        let word = index >> 6;
        let bit = 1u64 << (index & 63);
        (*self.words.get_unchecked(word) & bit) != 0
    }

    /// # Safety
    /// `(index >> 6) < self.words.len()`.
    #[inline(always)]
    pub unsafe fn set_unchecked(&mut self, index: usize) {
        let word = index >> 6;
        let bit = 1u64 << (index & 63);
        *self.words.get_unchecked_mut(word) |= bit;
    }

    /// # Safety
    /// `(index >> 6) < self.words.len()`.
    #[inline(always)]
    pub unsafe fn clear_unchecked(&mut self, index: usize) {
        let word = index >> 6;
        let bit = 1u64 << (index & 63);
        *self.words.get_unchecked_mut(word) &= !bit;
    }

    #[inline]
    pub fn clear_all(&mut self) {
        self.words.fill(0);
    }

    #[inline]
    pub fn word_len(&self) -> usize {
        self.words.len()
    }

    #[inline]
    pub fn is_all_clear(&self) -> bool {
        self.words.iter().all(|&w| w == 0)
    }

    #[inline]
    pub fn count_ones(&self) -> usize {
        self.words.iter().map(|w| w.count_ones() as usize).sum()
    }

    /// Pops and clears the lowest set bit at or after word `*word_cursor`.
    #[inline]
    pub fn take_next_one(&mut self, word_cursor: &mut usize) -> Option<usize> {
        while *word_cursor < self.words.len() {
            let w = unsafe { *self.words.get_unchecked(*word_cursor) };
            if w != 0 {
                let tz = w.trailing_zeros() as usize;
                unsafe { *self.words.get_unchecked_mut(*word_cursor) = w & (w - 1) };
                return Some((*word_cursor << 6) + tz);
            }
            *word_cursor += 1;
        }
        None
    }

    #[inline]
    pub fn iter_ones(&self) -> BitSetOnesIter<'_> {
        let current_word = self.words.first().copied().unwrap_or(0);
        BitSetOnesIter {
            words: &self.words,
            word_index: 0,
            current_word,
        }
    }
}

/// Iterates set bit indices in ascending order using `trailing_zeros`.
pub struct BitSetOnesIter<'a> {
    words: &'a [u64],
    word_index: usize,
    current_word: u64,
}

impl Iterator for BitSetOnesIter<'_> {
    type Item = usize;

    #[inline]
    fn next(&mut self) -> Option<usize> {
        while self.current_word == 0 {
            self.word_index += 1;
            if self.word_index >= self.words.len() {
                return None;
            }
            self.current_word = self.words[self.word_index];
        }
        let tz = self.current_word.trailing_zeros() as usize;
        self.current_word &= self.current_word - 1;
        Some((self.word_index << 6) + tz)
    }
}
