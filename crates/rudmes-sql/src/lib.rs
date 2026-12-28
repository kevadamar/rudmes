//! SQL intelligence engine (`rudmes-sql`, `#![forbid(unsafe_code)]`):
//! - Statement splitting (`P2-03`) & parameter extraction (`P2-05`)
//! - `tree-sitter-sequel` incremental syntax & folding (`P2-02`)
//! - Error-tolerant scope resolver, Go-to-Definition, Find Usages, Rename, Structure outline (`P4-01`, `P4-03`, `P4-04`, `P4-15`)
//! - Schema-aware autocomplete + smart FK `JOIN ... ON` (`P4-02`)
//! - 26 safety, semantic & quality inspections (`P4-05`, `P4-06`, `P4-07`)
//! - Quick-fix & structural intentions (`P4-09`, `P4-10`)
//! - Dialect-aware formatter (`P4-11`) & 14 live templates (`P4-12`)

#![forbid(unsafe_code)]

pub mod completion;
pub mod formatter;
pub mod inspections;
pub mod intentions;
pub mod params;
pub mod scope;
pub mod splitter;
pub mod syntax;
pub mod templates;
pub mod translate;

pub use completion::{CompletionItem, CompletionKind, complete_sql};
pub use formatter::{FormatOptions, format_sql};
pub use inspections::{InspectionSeverity, SqlDiagnostic, inspect_sql, is_dangerous_mutation};
pub use intentions::{
    convert_between_to_comparison, convert_equality_to_in, convert_in_to_equality,
    expand_column_list, extract_cte, flip_expression, preview_dml_as_select, quote_identifier_fix,
    replace_distinct_with_group_by, unquote_identifier_fix,
};
pub use params::{ParamKind, SqlParam, bind_parameters, extract_parameters};
pub use scope::{
    OutlineItem, SqlScope, TableBinding, extract_outline, find_usages, goto_definition,
    rename_symbol, resolve_scope,
};
pub use splitter::{
    ExecutionCandidate, StatementSpan, execution_candidates_at_offset, split_statements,
    statement_at_offset,
};
pub use syntax::{FoldRange, SyntaxSummary, analyze_sql};
pub use templates::{LiveTemplate, builtin_templates, expand_template};
pub use translate::translate_sql_dialect;
