//! Headless Data Grid engine: compact `ChunkedColumnStore`, pagination,
//! `WHERE`/`ORDER BY` builder, local filter & multi-column sort, column layout,
//! statistics, heatmaps, 10 aggregators, staged inline editing with Undo/Redo,
//! dialect-aware DML preview, FK navigation, cell diff, LOB/Hex inspection,
//! and direct CSV/TSV/JSON/JSONL file loading.

#![forbid(unsafe_code)]

pub mod bitset;
pub mod content_diff;
pub mod diff;
pub mod fk;
pub mod lob;
pub mod local_file;
pub mod mutations;
pub mod query_builder;
pub mod stats;
pub mod store;
pub mod view;

pub use bitset::BitSet;
pub use content_diff::{
    ContentDiffKind, ContentDiffRow, diff_table_contents, generate_content_sync_sql,
};
pub use diff::{DiffKind, DiffLine, compare_cells, pretty_format_value};
pub use fk::{FkDirection, FkJumpTarget, resolve_referenced_jumps, resolve_referencing_jumps};
pub use lob::{LobKind, detect_lob_kind, format_hex_dump};
pub use local_file::load_local_file;
pub use mutations::{CellPatch, RowStatus, StagedMutationTracker, parse_tsv_paste};
pub use query_builder::{DataQuerySpec, PAGE_SIZE_PRESETS, PageState};
pub use stats::{
    ColumnStats, HeatmapMode, SelectionAggregates, aggregate_selection, compute_column_stats,
    heatmap_intensity,
};
pub use store::{
    CHUNK_SIZE, ChunkedColumnStore, ColumnChunk, DEFAULT_MAX_ROW_CAP, LOB_PREVIEW_LIMIT,
    StringArena,
};
pub use view::{ColumnLayout, GridViewMode, LocalFilter, SortDir, SortSpec, project_rows};

/// Generates a random UUIDv4 string for the `InsertRandomUUID` grid quick action.
#[must_use]
pub fn random_uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}
