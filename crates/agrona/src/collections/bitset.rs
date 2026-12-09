use alloc::boxed::Box;
use alloc::vec;
use core::iter::FusedIterator;

/// Compact 1-bit-per-slot occupancy bitset backed by `u64` words.
#[derive(Debug, Clone)]
pub struct BitSet {
    words: Box<[u64]>,
    len: usize,
}

impl BitSet {
    pub fn new(num_bits: usize) -> Self {
        let num_words = num_bits.div_ceil(64);
        Self {
            words: vec![0u64; num_words].into_boxed_slice(),
            len: num_bits,
        }
    }

    #[inline(always)]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline(always)]
    pub fn get(&self, index: usize) -> bool {
        assert!(
            index < self.len,
            "index={index} out of bounds for len={}",
            self.len
        );
        let word = index >> 6;
        let bit = 1u64 << (index & 63);
        (self.words[word] & bit) != 0
    }

    #[inline(always)]
    pub fn set(&mut self, index: usize) {
        assert!(
            index < self.len,
            "index={index} out of bounds for len={}",
            self.len
        );
        let word = index >> 6;
        let bit = 1u64 << (index & 63);
        self.words[word] |= bit;
    }

    #[inline(always)]
    pub fn clear(&mut self, index: usize) {
        assert!(
            index < self.len,
            "index={index} out of bounds for len={}",
            self.len
        );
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

    /// Pops and clears the lowest set bit at or after word `*word_cursor`.
    #[inline]
    pub fn take_next_one(&mut self, word_cursor: &mut usize) -> Option<usize> {
        while *word_cursor < self.words.len() {
            let w = unsafe { *self.words.get_unchecked(*word_cursor) };
            if w != 0 {
                let tz = w.trailing_zeros() as usize;
                let idx = (*word_cursor << 6) + tz;
                let rem = w & (w - 1);
                unsafe { *self.words.get_unchecked_mut(*word_cursor) = rem };
                if rem == 0 {
                    *word_cursor += 1;
                }
                return Some(idx);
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
            let next = self.word_index + 1;
            if next >= self.words.len() {
                return None;
            }
            self.word_index = next;
            // SAFETY: `next < self.words.len()`.
            self.current_word = unsafe { *self.words.get_unchecked(next) };
        }
        let tz = self.current_word.trailing_zeros() as usize;
        self.current_word &= self.current_word - 1;
        Some((self.word_index << 6) + tz)
    }
}

impl FusedIterator for BitSetOnesIter<'_> {}
