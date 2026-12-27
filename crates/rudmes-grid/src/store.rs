//! Compact columnar result buffer (`ChunkedColumnStore`, `P3-01`, `P3-22`).
//!
//! Stores rows in fixed `4,096`-row chunks with contiguous typed vectors,
//! 1-bit null bitmaps, contiguous `StringArena` byte buffers (1 alloc per
//! chunk instead of 1 per cell), and automatic lazy LOB truncation > 4 KiB.

use crate::bitset::BitSet;
use rudmes_core::{ColumnMeta, SqlValue, TruncatedKind};

/// Fixed chunk width (`4,096` rows = SIMD-friendly L1/L2 cache locality).
pub const CHUNK_SIZE: usize = 4_096;
/// Automatic preview byte limit for large text/JSON/binary LOB cells.
pub const LOB_PREVIEW_LIMIT: usize = 4_096;
/// Default runaway query memory guard (`P3-22`).
pub const DEFAULT_MAX_ROW_CAP: usize = 500_000;

/// Contiguous byte arena storing up to `CHUNK_SIZE` variable-length cells.
#[derive(Debug, Clone, Default)]
pub struct StringArena {
    bytes: Vec<u8>,
    /// Cumulative end offsets (`len == cell_count`). Cell `i` spans `offsets[i-1]..offsets[i]`.
    offsets: Vec<u32>,
}

impl StringArena {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            bytes: Vec::new(),
            offsets: Vec::new(),
        }
    }

    /// Appends raw bytes, returning `true` if truncated at `LOB_PREVIEW_LIMIT`.
    pub fn push_bytes(&mut self, data: &[u8]) -> bool {
        let truncated = data.len() > LOB_PREVIEW_LIMIT;
        let slice = if truncated {
            &data[..LOB_PREVIEW_LIMIT]
        } else {
            data
        };
        self.bytes.extend_from_slice(slice);
        let end = u32::try_from(self.bytes.len()).unwrap_or(u32::MAX);
        self.offsets.push(end);
        truncated
    }

    /// Appends UTF-8 text safely truncating at a char boundary if > 4 KiB.
    pub fn push_str(&mut self, text: &str) -> bool {
        if text.len() <= LOB_PREVIEW_LIMIT {
            self.bytes.extend_from_slice(text.as_bytes());
            let end = u32::try_from(self.bytes.len()).unwrap_or(u32::MAX);
            self.offsets.push(end);
            return false;
        }
        let mut end_idx = LOB_PREVIEW_LIMIT;
        while end_idx > 0 && !text.is_char_boundary(end_idx) {
            end_idx -= 1;
        }
        self.bytes.extend_from_slice(&text.as_bytes()[..end_idx]);
        let end = u32::try_from(self.bytes.len()).unwrap_or(u32::MAX);
        self.offsets.push(end);
        true
    }

    #[must_use]
    pub fn get_bytes(&self, idx: usize) -> &[u8] {
        let Some(&end) = self.offsets.get(idx) else {
            return &[];
        };
        let start = if idx == 0 {
            0
        } else {
            self.offsets.get(idx - 1).copied().unwrap_or(0)
        };
        let s = (start as usize).min(self.bytes.len());
        let e = (end as usize).min(self.bytes.len()).max(s);
        &self.bytes[s..e]
    }

    #[must_use]
    pub fn get_str(&self, idx: usize) -> &str {
        std::str::from_utf8(self.get_bytes(idx)).unwrap_or("")
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.offsets.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.offsets.is_empty()
    }

    #[must_use]
    pub fn heap_bytes(&self) -> usize {
        self.bytes.capacity() + self.offsets.capacity() * size_of::<u32>()
    }
}

/// Typed columnar payload for one column inside a single `4,096`-row chunk.
#[derive(Debug, Clone)]
pub enum ColumnChunk {
    /// Column has seen only NULL values so far in this chunk.
    AllNull {
        len: usize,
    },
    Int {
        values: Vec<i64>,
        nulls: BitSet,
    },
    Float {
        values: Vec<f64>,
        nulls: BitSet,
    },
    Bool {
        values: BitSet,
        nulls: BitSet,
    },
    Text {
        arena: StringArena,
        nulls: BitSet,
        truncated: BitSet,
        is_json: bool,
    },
    Bytes {
        arena: StringArena,
        nulls: BitSet,
        truncated: BitSet,
        full_sizes: Vec<u64>,
    },
}

impl Default for ColumnChunk {
    fn default() -> Self {
        Self::AllNull { len: 0 }
    }
}

impl ColumnChunk {
    /// Appends one `SqlValue`, widening cleanly if mixed types appear.
    pub fn push(&mut self, value: &SqlValue) {
        match value {
            SqlValue::Null => self.push_null(),
            SqlValue::I64(n) => match self {
                Self::AllNull { len } => {
                    let prev = *len;
                    let mut values = vec![0; prev];
                    values.push(*n);
                    let mut nulls = BitSet::with_len(prev);
                    for i in 0..prev {
                        nulls.set(i, true);
                    }
                    nulls.push(false);
                    *self = Self::Int { values, nulls };
                }
                Self::Int { values, nulls } => {
                    values.push(*n);
                    nulls.push(false);
                }
                Self::Float { values, nulls } => {
                    values.push(*n as f64);
                    nulls.push(false);
                }
                _ => {
                    self.widen_to_text();
                    self.push_text(&n.to_string(), false);
                }
            },
            SqlValue::F64(f) => match self {
                Self::AllNull { len } => {
                    let prev = *len;
                    let mut values = vec![0.0; prev];
                    values.push(*f);
                    let mut nulls = BitSet::with_len(prev);
                    for i in 0..prev {
                        nulls.set(i, true);
                    }
                    nulls.push(false);
                    *self = Self::Float { values, nulls };
                }
                Self::Float { values, nulls } => {
                    values.push(*f);
                    nulls.push(false);
                }
                Self::Int { values, nulls } => {
                    let mut floats: Vec<f64> = values.iter().map(|&v| v as f64).collect();
                    floats.push(*f);
                    nulls.push(false);
                    *self = Self::Float {
                        values: floats,
                        nulls: std::mem::take(nulls),
                    };
                }
                _ => {
                    self.widen_to_text();
                    self.push_text(&f.to_string(), false);
                }
            },
            SqlValue::Bool(b) => match self {
                Self::AllNull { len } => {
                    let prev = *len;
                    let mut values = BitSet::with_len(prev);
                    values.push(*b);
                    let mut nulls = BitSet::with_len(prev);
                    for i in 0..prev {
                        nulls.set(i, true);
                    }
                    nulls.push(false);
                    *self = Self::Bool { values, nulls };
                }
                Self::Bool { values, nulls } => {
                    values.push(*b);
                    nulls.push(false);
                }
                _ => {
                    self.widen_to_text();
                    self.push_text(if *b { "true" } else { "false" }, false);
                }
            },
            SqlValue::Bytes(bytes) => match self {
                Self::AllNull { len } => {
                    let prev = *len;
                    let mut arena = StringArena::new();
                    let mut nulls = BitSet::with_len(prev);
                    let mut truncated = BitSet::with_len(prev);
                    let mut full_sizes = vec![0; prev];
                    for i in 0..prev {
                        let _ = arena.push_bytes(&[]);
                        nulls.set(i, true);
                    }
                    let was_trunc = arena.push_bytes(bytes);
                    nulls.push(false);
                    truncated.push(was_trunc);
                    full_sizes.push(bytes.len() as u64);
                    *self = Self::Bytes {
                        arena,
                        nulls,
                        truncated,
                        full_sizes,
                    };
                }
                Self::Bytes {
                    arena,
                    nulls,
                    truncated,
                    full_sizes,
                } => {
                    let was_trunc = arena.push_bytes(bytes);
                    nulls.push(false);
                    truncated.push(was_trunc);
                    full_sizes.push(bytes.len() as u64);
                }
                _ => {
                    self.widen_to_text();
                    self.push_text(&format!("<{} bytes>", bytes.len()), false);
                }
            },
            SqlValue::TruncatedPreview {
                kind,
                preview,
                total_bytes,
            } => {
                let text = format!("{preview}… ({total_bytes} B)");
                let is_json = *kind == TruncatedKind::Json;
                if matches!(self, Self::AllNull { .. }) {
                    self.init_text(is_json);
                } else if !matches!(self, Self::Text { .. }) {
                    self.widen_to_text();
                }
                self.push_text(&text, true);
            }
            other => {
                let is_json = matches!(other, SqlValue::Json(_));
                if matches!(self, Self::AllNull { .. }) {
                    self.init_text(is_json);
                } else if !matches!(self, Self::Text { .. }) {
                    self.widen_to_text();
                }
                let text = other.to_display_string();
                self.push_text(&text, false);
            }
        }
    }

    fn init_text(&mut self, is_json: bool) {
        let prev = match self {
            Self::AllNull { len } => *len,
            _ => 0,
        };
        let mut arena = StringArena::new();
        let mut nulls = BitSet::with_len(prev);
        let truncated = BitSet::with_len(prev);
        for i in 0..prev {
            let _ = arena.push_str("");
            nulls.set(i, true);
        }
        *self = Self::Text {
            arena,
            nulls,
            truncated,
            is_json,
        };
    }

    fn push_null(&mut self) {
        match self {
            Self::AllNull { len } => *len += 1,
            Self::Int { values, nulls } => {
                values.push(0);
                nulls.push(true);
            }
            Self::Float { values, nulls } => {
                values.push(0.0);
                nulls.push(true);
            }
            Self::Bool { values, nulls } => {
                values.push(false);
                nulls.push(true);
            }
            Self::Text {
                arena,
                nulls,
                truncated,
                ..
            } => {
                let _ = arena.push_str("");
                nulls.push(true);
                truncated.push(false);
            }
            Self::Bytes {
                arena,
                nulls,
                truncated,
                full_sizes,
            } => {
                let _ = arena.push_bytes(&[]);
                nulls.push(true);
                truncated.push(false);
                full_sizes.push(0);
            }
        }
    }

    fn push_text(&mut self, text: &str, force_truncated: bool) {
        if let Self::Text {
            arena,
            nulls,
            truncated,
            ..
        } = self
        {
            let was_trunc = arena.push_str(text) || force_truncated;
            nulls.push(false);
            truncated.push(was_trunc);
        }
    }

    fn widen_to_text(&mut self) {
        if matches!(self, Self::Text { .. }) {
            return;
        }
        let mut arena = StringArena::new();
        let mut new_nulls = BitSet::new();
        let mut new_trunc = BitSet::new();
        match self {
            Self::AllNull { len } => {
                for _ in 0..*len {
                    let _ = arena.push_str("");
                    new_nulls.push(true);
                    new_trunc.push(false);
                }
            }
            Self::Int { values, nulls } => {
                for (i, v) in values.iter().enumerate() {
                    if nulls.get(i) {
                        let _ = arena.push_str("");
                        new_nulls.push(true);
                        new_trunc.push(false);
                    } else {
                        let was = arena.push_str(&v.to_string());
                        new_nulls.push(false);
                        new_trunc.push(was);
                    }
                }
            }
            Self::Float { values, nulls } => {
                for (i, v) in values.iter().enumerate() {
                    if nulls.get(i) {
                        let _ = arena.push_str("");
                        new_nulls.push(true);
                        new_trunc.push(false);
                    } else {
                        let was = arena.push_str(&v.to_string());
                        new_nulls.push(false);
                        new_trunc.push(was);
                    }
                }
            }
            Self::Bool { values, nulls } => {
                for i in 0..values.len() {
                    if nulls.get(i) {
                        let _ = arena.push_str("");
                        new_nulls.push(true);
                        new_trunc.push(false);
                    } else {
                        let _ = arena.push_str(if values.get(i) { "true" } else { "false" });
                        new_nulls.push(false);
                        new_trunc.push(false);
                    }
                }
            }
            Self::Bytes {
                nulls, full_sizes, ..
            } => {
                for (i, sz) in full_sizes.iter().enumerate() {
                    if nulls.get(i) {
                        let _ = arena.push_str("");
                        new_nulls.push(true);
                        new_trunc.push(false);
                    } else {
                        let _ = arena.push_str(&format!("<{sz} bytes>"));
                        new_nulls.push(false);
                        new_trunc.push(false);
                    }
                }
            }
            Self::Text { .. } => return,
        }
        *self = Self::Text {
            arena,
            nulls: new_nulls,
            truncated: new_trunc,
            is_json: false,
        };
    }

    #[must_use]
    pub fn is_null(&self, idx: usize) -> bool {
        match self {
            Self::AllNull { .. } => true,
            Self::Int { nulls, .. }
            | Self::Float { nulls, .. }
            | Self::Bool { nulls, .. }
            | Self::Text { nulls, .. }
            | Self::Bytes { nulls, .. } => nulls.get(idx),
        }
    }

    #[must_use]
    pub fn is_truncated(&self, idx: usize) -> bool {
        match self {
            Self::Text { truncated, .. } | Self::Bytes { truncated, .. } => truncated.get(idx),
            _ => false,
        }
    }

    #[must_use]
    pub fn as_f64(&self, idx: usize) -> Option<f64> {
        if self.is_null(idx) {
            return None;
        }
        match self {
            Self::Int { values, .. } => values.get(idx).map(|&v| v as f64),
            Self::Float { values, .. } => values.get(idx).copied().filter(|x| x.is_finite()),
            Self::Text { arena, .. } => {
                let s = arena.get_str(idx);
                let leading_zero = s.len() > 1 && s.starts_with('0') && !s.starts_with("0.");
                let leading_neg_zero = s.len() > 2 && s.starts_with("-0") && !s.starts_with("-0.");
                if s.starts_with('+') || leading_zero || leading_neg_zero {
                    None
                } else {
                    s.parse::<f64>().ok().filter(|x| x.is_finite())
                }
            }
            _ => None,
        }
    }

    #[must_use]
    pub fn display(&self, idx: usize) -> String {
        if self.is_null(idx) {
            return "NULL".to_string();
        }
        match self {
            Self::AllNull { .. } => "NULL".to_string(),
            Self::Int { values, .. } => values.get(idx).map_or_else(String::new, i64::to_string),
            Self::Float { values, .. } => values.get(idx).map_or_else(String::new, f64::to_string),
            Self::Bool { values, .. } => {
                if values.get(idx) {
                    "true".to_string()
                } else {
                    "false".to_string()
                }
            }
            Self::Text { arena, .. } => arena.get_str(idx).to_string(),
            Self::Bytes {
                full_sizes,
                truncated,
                ..
            } => {
                let sz = full_sizes.get(idx).copied().unwrap_or(0);
                if truncated.get(idx) {
                    format!("<{sz} bytes, truncated>")
                } else {
                    format!("<{sz} bytes>")
                }
            }
        }
    }

    #[must_use]
    pub fn to_sql_value(&self, idx: usize) -> SqlValue {
        if self.is_null(idx) {
            return SqlValue::Null;
        }
        match self {
            Self::AllNull { .. } => SqlValue::Null,
            Self::Int { values, .. } => values
                .get(idx)
                .copied()
                .map_or(SqlValue::Null, SqlValue::I64),
            Self::Float { values, .. } => values
                .get(idx)
                .copied()
                .map_or(SqlValue::Null, SqlValue::F64),
            Self::Bool { values, .. } => SqlValue::Bool(values.get(idx)),
            Self::Text {
                arena,
                truncated,
                is_json,
                ..
            } => {
                let s = arena.get_str(idx).to_string();
                if truncated.get(idx) {
                    SqlValue::TruncatedPreview {
                        kind: if *is_json {
                            TruncatedKind::Json
                        } else {
                            TruncatedKind::Text
                        },
                        preview: s,
                        total_bytes: LOB_PREVIEW_LIMIT as u64,
                    }
                } else if *is_json {
                    SqlValue::Json(s)
                } else {
                    SqlValue::Text(s)
                }
            }
            Self::Bytes { arena, .. } => SqlValue::Bytes(arena.get_bytes(idx).to_vec()),
        }
    }

    #[must_use]
    pub fn heap_bytes(&self) -> usize {
        match self {
            Self::AllNull { .. } => 0,
            Self::Int { values, nulls } => {
                values.capacity() * size_of::<i64>() + nulls.heap_bytes()
            }
            Self::Float { values, nulls } => {
                values.capacity() * size_of::<f64>() + nulls.heap_bytes()
            }
            Self::Bool { values, nulls } => values.heap_bytes() + nulls.heap_bytes(),
            Self::Text {
                arena,
                nulls,
                truncated,
                ..
            } => arena.heap_bytes() + nulls.heap_bytes() + truncated.heap_bytes(),
            Self::Bytes {
                arena,
                nulls,
                truncated,
                full_sizes,
            } => {
                arena.heap_bytes()
                    + nulls.heap_bytes()
                    + truncated.heap_bytes()
                    + full_sizes.capacity() * size_of::<u64>()
            }
        }
    }
}

/// Chunked columnar table store supporting 100k+ rows in < 40 MB RAM.
#[derive(Debug, Clone)]
pub struct ChunkedColumnStore {
    columns: Vec<ColumnMeta>,
    chunks: Vec<Vec<ColumnChunk>>,
    row_count: usize,
    max_row_cap: usize,
    truncated_by_cap: bool,
}

impl ChunkedColumnStore {
    /// Creates an empty store with `DEFAULT_MAX_ROW_CAP` safety limit.
    #[must_use]
    pub fn new(columns: Vec<ColumnMeta>) -> Self {
        Self::with_row_cap(columns, DEFAULT_MAX_ROW_CAP)
    }

    /// Creates an empty store with a custom maximum in-memory row cap (`P3-22`).
    #[must_use]
    pub fn with_row_cap(columns: Vec<ColumnMeta>, max_row_cap: usize) -> Self {
        Self {
            columns,
            chunks: Vec::new(),
            row_count: 0,
            max_row_cap: max_row_cap.max(1),
            truncated_by_cap: false,
        }
    }

    /// Replaces column metadata (e.g., once primary key info arrives from catalog).
    pub fn set_columns(&mut self, columns: Vec<ColumnMeta>) {
        self.columns = columns;
    }

    #[must_use]
    pub fn columns(&self) -> &[ColumnMeta] {
        &self.columns
    }

    #[must_use]
    pub const fn row_count(&self) -> usize {
        self.row_count
    }

    #[must_use]
    pub const fn col_count(&self) -> usize {
        self.columns.len()
    }

    #[must_use]
    pub const fn max_row_cap(&self) -> usize {
        self.max_row_cap
    }

    #[must_use]
    pub const fn was_truncated_by_cap(&self) -> bool {
        self.truncated_by_cap
    }

    /// Appends rows into `CHUNK_SIZE` blocks, stopping safely at `max_row_cap`.
    /// Returns the exact number of rows ingested.
    pub fn push_rows(&mut self, rows: &[Vec<SqlValue>]) -> usize {
        let col_count = self.columns.len();
        if col_count == 0 {
            return 0;
        }
        let mut added = 0;
        for row in rows {
            if self.row_count >= self.max_row_cap {
                self.truncated_by_cap = true;
                break;
            }
            let chunk_idx = self.row_count / CHUNK_SIZE;
            if chunk_idx >= self.chunks.len() {
                self.chunks
                    .push((0..col_count).map(|_| ColumnChunk::default()).collect());
            }
            if let Some(chunk_cols) = self.chunks.get_mut(chunk_idx) {
                for (c, col_chunk) in chunk_cols.iter_mut().enumerate() {
                    let val = row.get(c).unwrap_or(&SqlValue::Null);
                    col_chunk.push(val);
                }
            }
            self.row_count += 1;
            added += 1;
        }
        added
    }

    /// Appends a single row of pre-formatted string cells (convenience for local CSV/TSV).
    pub fn push_string_row(&mut self, row: &[String]) -> bool {
        if self.row_count >= self.max_row_cap {
            self.truncated_by_cap = true;
            return false;
        }
        let col_count = self.columns.len();
        let chunk_idx = self.row_count / CHUNK_SIZE;
        if chunk_idx >= self.chunks.len() {
            self.chunks
                .push((0..col_count).map(|_| ColumnChunk::default()).collect());
        }
        if let Some(chunk_cols) = self.chunks.get_mut(chunk_idx) {
            for (c, col_chunk) in chunk_cols.iter_mut().enumerate() {
                match row.get(c) {
                    Some(s) => col_chunk.push(&SqlValue::Text(s.clone())),
                    None => col_chunk.push(&SqlValue::Null),
                }
            }
        }
        self.row_count += 1;
        true
    }

    /// Fast display lookup for cell `(row, col)`.
    #[must_use]
    pub fn cell_display(&self, row: usize, col: usize) -> String {
        self.chunk_cell(row, col)
            .map_or_else(String::new, |(ch, off)| ch.display(off))
    }

    /// Typed value lookup for cell `(row, col)`.
    #[must_use]
    pub fn cell_value(&self, row: usize, col: usize) -> SqlValue {
        self.chunk_cell(row, col)
            .map_or(SqlValue::Null, |(ch, off)| ch.to_sql_value(off))
    }

    /// Numeric lookup for heatmap / stats / aggregators without string formatting.
    #[must_use]
    pub fn cell_as_f64(&self, row: usize, col: usize) -> Option<f64> {
        self.chunk_cell(row, col)
            .and_then(|(ch, off)| ch.as_f64(off))
    }

    /// Raw bytes for Binary/Hex/Image previewer (`P3-16`).
    #[must_use]
    pub fn cell_raw_bytes(&self, row: usize, col: usize) -> Option<Vec<u8>> {
        let (ch, off) = self.chunk_cell(row, col)?;
        match ch {
            ColumnChunk::Bytes { arena, nulls, .. } if !nulls.get(off) => {
                Some(arena.get_bytes(off).to_vec())
            }
            ColumnChunk::Text { arena, nulls, .. } if !nulls.get(off) => {
                Some(arena.get_bytes(off).to_vec())
            }
            _ => None,
        }
    }

    #[must_use]
    pub fn is_null(&self, row: usize, col: usize) -> bool {
        self.chunk_cell(row, col)
            .is_none_or(|(ch, off)| ch.is_null(off))
    }

    #[must_use]
    pub fn is_lob_truncated(&self, row: usize, col: usize) -> bool {
        self.chunk_cell(row, col)
            .is_some_and(|(ch, off)| ch.is_truncated(off))
    }

    /// Accounted heap memory consumed by all chunks (benchmark target: < 40 MB for 100k×20).
    #[must_use]
    pub fn approx_heap_bytes(&self) -> usize {
        let chunks_bytes: usize = self
            .chunks
            .iter()
            .map(|cols| cols.iter().map(ColumnChunk::heap_bytes).sum::<usize>())
            .sum();
        chunks_bytes
            + self.chunks.capacity() * size_of::<Vec<ColumnChunk>>()
            + self.columns.capacity() * size_of::<ColumnMeta>()
    }

    fn chunk_cell(&self, row: usize, col: usize) -> Option<(&ColumnChunk, usize)> {
        if row >= self.row_count {
            return None;
        }
        let chunk = self.chunks.get(row / CHUNK_SIZE)?;
        let col_chunk = chunk.get(col)?;
        Some((col_chunk, row % CHUNK_SIZE))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stores_100k_by_20_well_under_40mb() {
        let cols: Vec<ColumnMeta> = (0..20)
            .map(|i| ColumnMeta::new(format!("c{i}"), "text", true, i == 0, i as u32))
            .collect();
        let mut store = ChunkedColumnStore::new(cols);

        let batch: Vec<Vec<SqlValue>> = (0..1_000)
            .map(|r| {
                (0..20)
                    .map(|c| match c % 4 {
                        0 => SqlValue::I64(r as i64),
                        1 => SqlValue::F64(r as f64 * 0.25),
                        2 => SqlValue::Bool(r % 2 == 0),
                        _ => SqlValue::Text(format!("row_{r}_{c}")),
                    })
                    .collect()
            })
            .collect();

        for _ in 0..100 {
            let _ = store.push_rows(&batch);
        }

        assert_eq!(store.row_count(), 100_000);
        let mb = store.approx_heap_bytes() as f64 / (1024.0 * 1024.0);
        assert!(
            mb < 40.0,
            "100k×20 ChunkedColumnStore used {mb:.2} MB, expected < 40 MB"
        );
        assert_eq!(store.cell_display(99_999, 0), "999");
        assert_eq!(store.cell_display(0, 2), "true");
    }

    #[test]
    fn truncates_lobs_over_4kib_and_enforces_row_cap() {
        let cols = vec![ColumnMeta::new("body", "text", true, false, 0)];
        let mut store = ChunkedColumnStore::with_row_cap(cols, 2);
        let huge = "a".repeat(10_000);
        let added = store.push_rows(&[
            vec![SqlValue::Text(huge)],
            vec![SqlValue::Text("ok".into())],
            vec![SqlValue::Text("dropped".into())],
        ]);
        assert_eq!(added, 2);
        assert!(store.was_truncated_by_cap());
        assert!(store.is_lob_truncated(0, 0));
        assert!(!store.is_lob_truncated(1, 0));
        assert_eq!(store.cell_display(0, 0).len(), LOB_PREVIEW_LIMIT);
    }
}
