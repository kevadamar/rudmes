//! Streaming I/O, 14+ Extractors, 10 Aggregators, Importers (CSV/JSON/XLSX),
//! Cross-DB Copy Table, Safe CLI Dump/Restore, and DDL Folder Exporter (`rudmes-io`).

#![forbid(unsafe_code)]

pub mod aggregators;
pub mod copy_table;
pub mod datagrip_import;
pub mod dump;
pub mod extractors;
pub mod importer;
pub mod script_extractor;
pub mod sql_dump;

pub use aggregators::{AggregatorKind, compute_all_aggregators};
pub use copy_table::{
    CopyTableOptions, CopyTableReport, build_copy_insert_batch, build_copy_setup_sql,
    stream_copy_table,
};
pub use datagrip_import::{DataGripImportReport, import_datagrip_xml};
pub use dump::{
    DumpContentMode, DumpEngine, DumpProgress, PreparedCliCommand, SqlDumpOptions, cli_tool_name,
    detect_cli_binary, dump_catalog_to_sql_folder, prepare_dump_command,
    prepare_dump_command_with_options, run_cli_dump,
};
pub use extractors::{CsvOptions, ExtractorFormat, export_to_file, extract_text, write_xlsx};
pub use importer::{
    ImportDataset, build_batch_inserts, detect_delimiter, generate_create_table_ddl,
    infer_sql_type, read_import_file,
};
pub use script_extractor::{
    ScriptExtractor, ScriptLimits, run_script_aggregator, run_script_extractor,
};
pub use sql_dump::{format_sql_literal, run_builtin_sql_dump};
