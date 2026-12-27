//! Compact bitset storing null / boolean / truncation flags (1 bit per row).

/// Packed 64-bit word bitmap with popcount helpers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BitSet {
    words: Vec<u64>,
    len: usize,
}

impl BitSet {
    /// Creates an empty bitset.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            words: Vec::new(),
            len: 0,
        }
    }

    /// Creates a bitset with `len` bits initialized to `false`.
    #[must_use]
    pub fn with_len(len: usize) -> Self {
        let word_count = len.div_ceil(64);
        Self {
            words: vec![0; word_count],
            len,
        }
    }

    /// Number of tracked bits.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Whether the bitset is empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Appends a single bit.
    pub fn push(&mut self, value: bool) {
        let idx = self.len;
        let word_idx = idx / 64;
        if word_idx >= self.words.len() {
            self.words.push(0);
        }
        if value && let Some(word) = self.words.get_mut(word_idx) {
            *word |= 1u64 << (idx % 64);
        }
        self.len += 1;
    }

    /// Reads the bit at `idx` (returns `false` if out of bounds).
    #[must_use]
    pub fn get(&self, idx: usize) -> bool {
        if idx >= self.len {
            return false;
        }
        self.words
            .get(idx / 64)
            .is_some_and(|w| (w & (1u64 << (idx % 64))) != 0)
    }

    /// Updates bit `idx` if within bounds.
    pub fn set(&mut self, idx: usize, value: bool) {
        if idx >= self.len {
            return;
        }
        if let Some(word) = self.words.get_mut(idx / 64) {
            let mask = 1u64 << (idx % 64);
            if value {
                *word |= mask;
            } else {
                *word &= !mask;
            }
        }
    }

    /// Counts how many bits are set to `true` via hardware popcount.
    #[must_use]
    pub fn count_ones(&self) -> usize {
        self.words.iter().map(|w| w.count_ones() as usize).sum()
    }

    /// Approximate heap bytes occupied by the backing word vector.
    #[must_use]
    pub fn heap_bytes(&self) -> usize {
        self.words.capacity() * size_of::<u64>()
    }
}
