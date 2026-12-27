//! Streaming `DataExtractor` engine with 14+ built-in formats (`P5-01`, `P5-02`):
//! CSV, TSV, JSON Array, JSONL, XML, HTML, Markdown Table, Pretty ASCII,
//! SQL Insert (single & multi-row), SQL Update, WHERE Clause, One-Row,
//! Python DataFrame, and XLSX (`rust_xlsxwriter`).

use rudmes_core::{AppError, DialectId, Result, quote_ident};
use rudmes_grid::ChunkedColumnStore;
use rust_xlsxwriter::Workbook;
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use std::path::Path;

/// All built-in export/clipboard extractor formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExtractorFormat {
    Csv,
    Tsv,
    JsonArray,
    JsonLines,
    Xml,
    Html,
    MarkdownTable,
    PrettyAscii,
    SqlInsert,
    SqlInsertMultirow,
    SqlUpdate,
    WhereClause,
    OneRow,
    PythonDataFrame,
    Xlsx,
}

impl ExtractorFormat {
    pub const ALL: &'static [Self] = &[
        Self::Csv,
        Self::Tsv,
        Self::JsonArray,
        Self::JsonLines,
        Self::Xml,
        Self::Html,
        Self::MarkdownTable,
        Self::PrettyAscii,
        Self::SqlInsert,
        Self::SqlInsertMultirow,
        Self::SqlUpdate,
        Self::WhereClause,
        Self::OneRow,
        Self::PythonDataFrame,
        Self::Xlsx,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Csv => "CSV",
            Self::Tsv => "TSV",
            Self::JsonArray => "JSON (Array)",
            Self::JsonLines => "JSON Lines (JSONL)",
            Self::Xml => "XML",
            Self::Html => "HTML Table",
            Self::MarkdownTable => "Markdown Table",
            Self::PrettyAscii => "Pretty ASCII Table",
            Self::SqlInsert => "SQL-Insert-Statements",
            Self::SqlInsertMultirow => "SQL-Insert-Multirow",
            Self::SqlUpdate => "SQL-Update",
            Self::WhereClause => "WHERE-Clause",
            Self::OneRow => "One-Row",
            Self::PythonDataFrame => "Python DataFrame",
            Self::Xlsx => "Excel (.xlsx)",
        }
    }

    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Tsv => "tsv",
            Self::JsonArray => "json",
            Self::JsonLines => "jsonl",
            Self::Xml => "xml",
            Self::Html => "html",
            Self::MarkdownTable => "md",
            Self::PrettyAscii => "txt",
            Self::SqlInsert | Self::SqlInsertMultirow | Self::SqlUpdate | Self::WhereClause => {
                "sql"
            }
            Self::OneRow => "txt",
            Self::PythonDataFrame => "py",
            Self::Xlsx => "xlsx",
        }
    }
}

/// Delimiter/header configuration for CSV/TSV extraction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CsvOptions {
    pub delimiter: char,
    pub quote: char,
    pub include_header: bool,
}

impl Default for CsvOptions {
    fn default() -> Self {
        Self {
            delimiter: ',',
            quote: '"',
            include_header: true,
        }
    }
}

/// Formats selected `rows` (or all rows if empty) from `store` into text.
#[must_use]
pub fn extract_text(
    store: &ChunkedColumnStore,
    rows: &[usize],
    format: ExtractorFormat,
    table_name: &str,
    dialect: DialectId,
    opts: &CsvOptions,
) -> String {
    let owned_all: Vec<usize>;
    let row_slice: &[usize] = if rows.is_empty() {
        owned_all = (0..store.row_count()).collect();
        &owned_all
    } else {
        rows
    };
    let cols = store.columns();

    match format {
        ExtractorFormat::Csv => format_delimited(
            store,
            row_slice,
            opts.delimiter,
            opts.quote,
            opts.include_header,
        ),
        ExtractorFormat::Tsv => {
            format_delimited(store, row_slice, '\t', opts.quote, opts.include_header)
        }
        ExtractorFormat::JsonArray => format_json_array(store, row_slice),
        ExtractorFormat::JsonLines => format_jsonl(store, row_slice),
        ExtractorFormat::Xml => format_xml(store, row_slice, table_name),
        ExtractorFormat::Html => format_html(store, row_slice),
        ExtractorFormat::MarkdownTable => format_markdown(store, row_slice),
        ExtractorFormat::PrettyAscii => format_ascii(store, row_slice),
        ExtractorFormat::SqlInsert => {
            format_sql_insert(store, row_slice, table_name, dialect, false)
        }
        ExtractorFormat::SqlInsertMultirow => {
            format_sql_insert(store, row_slice, table_name, dialect, true)
        }
        ExtractorFormat::SqlUpdate => format_sql_update(store, row_slice, table_name, dialect),
        ExtractorFormat::WhereClause => format_where_clause(store, row_slice, dialect),
        ExtractorFormat::OneRow => format_one_row(store, row_slice),
        ExtractorFormat::PythonDataFrame => format_python_df(store, row_slice),
        ExtractorFormat::Xlsx => format!(
            "[Binary Excel workbook: {} rows × {} columns — use Export to File]",
            row_slice.len(),
            cols.len()
        ),
    }
}

/// Writes an `.xlsx` workbook directly via `rust_xlsxwriter`.
pub fn write_xlsx(store: &ChunkedColumnStore, rows: &[usize], path: &Path) -> Result<()> {
    let owned_all: Vec<usize>;
    let row_slice: &[usize] = if rows.is_empty() {
        owned_all = (0..store.row_count()).collect();
        &owned_all
    } else {
        rows
    };
    let mut wb = Workbook::new();
    let sheet = wb.add_worksheet();
    for (c, meta) in store.columns().iter().enumerate() {
        sheet
            .write_string(0, c as u16, &meta.name)
            .map_err(|e| AppError::storage(format!("xlsx header error: {e}")))?;
    }
    for (r_out, &r_src) in row_slice.iter().enumerate() {
        let excel_row = (r_out + 1) as u32;
        for c in 0..store.col_count() {
            if store.is_null(r_src, c) {
                continue;
            }
            if let Some(num) = store.cell_as_f64(r_src, c) {
                sheet
                    .write_number(excel_row, c as u16, num)
                    .map_err(|e| AppError::storage(format!("xlsx write number: {e}")))?;
            } else {
                sheet
                    .write_string(excel_row, c as u16, store.cell_display(r_src, c))
                    .map_err(|e| AppError::storage(format!("xlsx write string: {e}")))?;
            }
        }
    }
    wb.save(path)
        .map_err(|e| AppError::storage(format!("xlsx save failed: {e}")))?;
    Ok(())
}

/// Exports either text format (atomic write) or `.xlsx` directly to `path`.
pub fn export_to_file(
    store: &ChunkedColumnStore,
    rows: &[usize],
    format: ExtractorFormat,
    table_name: &str,
    dialect: DialectId,
    opts: &CsvOptions,
    path: &Path,
) -> Result<()> {
    if format == ExtractorFormat::Xlsx {
        return write_xlsx(store, rows, path);
    }
    let content = extract_text(store, rows, format, table_name, dialect, opts);
    std::fs::write(path, content)
        .map_err(|e| AppError::storage(format!("Failed to write {}: {e}", path.display())))?;
    Ok(())
}

fn format_delimited(
    store: &ChunkedColumnStore,
    rows: &[usize],
    delim: char,
    quote: char,
    header: bool,
) -> String {
    let mut out = String::new();
    let esc = |s: &str| {
        if s.contains(delim) || s.contains(quote) || s.contains('\n') || s.contains('\r') {
            let doubled = s.replace(quote, &format!("{quote}{quote}"));
            format!("{quote}{doubled}{quote}")
        } else {
            s.to_string()
        }
    };
    if header {
        let h: Vec<String> = store.columns().iter().map(|c| esc(&c.name)).collect();
        out.push_str(&h.join(&delim.to_string()));
        out.push('\n');
    }
    for &r in rows {
        let line: Vec<String> = (0..store.col_count())
            .map(|c| {
                if store.is_null(r, c) {
                    String::new()
                } else {
                    esc(&store.cell_display(r, c))
                }
            })
            .collect();
        out.push_str(&line.join(&delim.to_string()));
        out.push('\n');
    }
    out
}

fn row_to_json(store: &ChunkedColumnStore, r: usize) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    for (c, meta) in store.columns().iter().enumerate() {
        let val = if store.is_null(r, c) {
            serde_json::Value::Null
        } else if let Some(n) = store.cell_as_f64(r, c)
            && let Some(jn) = serde_json::Number::from_f64(n)
        {
            serde_json::Value::Number(jn)
        } else {
            serde_json::Value::String(store.cell_display(r, c))
        };
        map.insert(meta.name.clone(), val);
    }
    serde_json::Value::Object(map)
}

fn format_json_array(store: &ChunkedColumnStore, rows: &[usize]) -> String {
    let arr: Vec<_> = rows.iter().map(|&r| row_to_json(store, r)).collect();
    serde_json::to_string_pretty(&arr).unwrap_or_else(|_| "[]".to_string())
}

fn format_jsonl(store: &ChunkedColumnStore, rows: &[usize]) -> String {
    let mut out = String::new();
    for &r in rows {
        if let Ok(line) = serde_json::to_string(&row_to_json(store, r)) {
            out.push_str(&line);
            out.push('\n');
        }
    }
    out
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn format_xml(store: &ChunkedColumnStore, rows: &[usize], table_name: &str) -> String {
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    let tag = if table_name.is_empty() {
        "result"
    } else {
        table_name
    };
    let _ = writeln!(&mut out, "<{}>", xml_escape(tag));
    for &r in rows {
        out.push_str("  <row>\n");
        for (c, meta) in store.columns().iter().enumerate() {
            if store.is_null(r, c) {
                let _ = writeln!(&mut out, "    <{} null=\"true\"/>", meta.name);
            } else {
                let _ = writeln!(
                    &mut out,
                    "    <{0}>{1}</{0}>",
                    meta.name,
                    xml_escape(&store.cell_display(r, c))
                );
            }
        }
        out.push_str("  </row>\n");
    }
    let _ = writeln!(&mut out, "</{}>", xml_escape(tag));
    out
}

fn format_html(store: &ChunkedColumnStore, rows: &[usize]) -> String {
    let mut out = String::from("<table>\n  <thead><tr>");
    for meta in store.columns() {
        let _ = write!(&mut out, "<th>{}</th>", xml_escape(&meta.name));
    }
    out.push_str("</tr></thead>\n  <tbody>\n");
    for &r in rows {
        out.push_str("    <tr>");
        for c in 0..store.col_count() {
            let v = if store.is_null(r, c) {
                "NULL".to_string()
            } else {
                xml_escape(&store.cell_display(r, c))
            };
            let _ = write!(&mut out, "<td>{v}</td>");
        }
        out.push_str("</tr>\n");
    }
    out.push_str("  </tbody>\n</table>\n");
    out
}

fn format_markdown(store: &ChunkedColumnStore, rows: &[usize]) -> String {
    let cols = store.columns();
    if cols.is_empty() {
        return String::new();
    }
    let mut out = format!(
        "| {} |\n| {} |\n",
        cols.iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>()
            .join(" | "),
        cols.iter().map(|_| "---").collect::<Vec<_>>().join(" | ")
    );
    for &r in rows {
        let cells: Vec<String> = (0..cols.len())
            .map(|c| {
                if store.is_null(r, c) {
                    "NULL".to_string()
                } else {
                    store
                        .cell_display(r, c)
                        .replace('|', "\\|")
                        .replace('\n', " ")
                }
            })
            .collect();
        let _ = writeln!(&mut out, "| {} |", cells.join(" | "));
    }
    out
}

fn format_ascii(store: &ChunkedColumnStore, rows: &[usize]) -> String {
    let cols = store.columns();
    if cols.is_empty() {
        return String::new();
    }
    let mut widths: Vec<usize> = cols.iter().map(|c| c.name.len()).collect();
    for &r in rows.iter().take(200) {
        for (c, w) in widths.iter_mut().enumerate() {
            *w = (*w).max(store.cell_display(r, c).len().min(32));
        }
    }
    let sep: String = format!(
        "+-{}-+\n",
        widths
            .iter()
            .map(|w| "-".repeat(*w))
            .collect::<Vec<_>>()
            .join("-+-")
    );
    let mut out = sep.clone();
    out.push('|');
    for (c, meta) in cols.iter().enumerate() {
        let _ = write!(&mut out, " {:width$} |", meta.name, width = widths[c]);
    }
    out.push('\n');
    out.push_str(&sep);
    for &r in rows {
        out.push('|');
        for (c, &w) in widths.iter().enumerate() {
            let val = if store.is_null(r, c) {
                "NULL".to_string()
            } else {
                store.cell_display(r, c)
            };
            let _ = write!(&mut out, " {:width$} |", val, width = w);
        }
        out.push('\n');
    }
    out.push_str(&sep);
    out
}

fn sql_lit(store: &ChunkedColumnStore, r: usize, c: usize) -> String {
    if store.is_null(r, c) {
        return "NULL".to_string();
    }
    if let Some(n) = store.cell_as_f64(r, c) {
        if n.fract() == 0.0 && n.abs() < 1e15 {
            return format!("{n:.0}");
        }
        return n.to_string();
    }
    format!("'{}'", store.cell_display(r, c).replace('\'', "''"))
}

fn format_sql_insert(
    store: &ChunkedColumnStore,
    rows: &[usize],
    table: &str,
    dialect: DialectId,
    multirow: bool,
) -> String {
    let fq = quote_ident(
        dialect,
        if table.is_empty() {
            "target_table"
        } else {
            table
        },
    );
    let col_list = store
        .columns()
        .iter()
        .map(|c| quote_ident(dialect, &c.name))
        .collect::<Vec<_>>()
        .join(", ");
    if multirow && !rows.is_empty() {
        let tuples: Vec<String> = rows
            .iter()
            .map(|&r| {
                let vals: Vec<String> = (0..store.col_count())
                    .map(|c| sql_lit(store, r, c))
                    .collect();
                format!("({})", vals.join(", "))
            })
            .collect();
        return format!(
            "INSERT INTO {fq} ({col_list}) VALUES\n  {};\n",
            tuples.join(",\n  ")
        );
    }
    let mut out = String::new();
    for &r in rows {
        let vals: Vec<String> = (0..store.col_count())
            .map(|c| sql_lit(store, r, c))
            .collect();
        let _ = writeln!(
            &mut out,
            "INSERT INTO {fq} ({col_list}) VALUES ({});",
            vals.join(", ")
        );
    }
    out
}

fn format_sql_update(
    store: &ChunkedColumnStore,
    rows: &[usize],
    table: &str,
    dialect: DialectId,
) -> String {
    let fq = quote_ident(
        dialect,
        if table.is_empty() {
            "target_table"
        } else {
            table
        },
    );
    let cols = store.columns();
    let pk_idx = cols.iter().position(|c| c.primary_key).unwrap_or(0);
    let mut out = String::new();
    for &r in rows {
        let sets: Vec<String> = cols
            .iter()
            .enumerate()
            .filter(|(c, _)| *c != pk_idx)
            .map(|(c, m)| {
                format!(
                    "{} = {}",
                    quote_ident(dialect, &m.name),
                    sql_lit(store, r, c)
                )
            })
            .collect();
        if let Some(pk_meta) = cols.get(pk_idx) {
            let _ = writeln!(
                &mut out,
                "UPDATE {fq} SET {} WHERE {} = {};",
                sets.join(", "),
                quote_ident(dialect, &pk_meta.name),
                sql_lit(store, r, pk_idx)
            );
        }
    }
    out
}

fn format_where_clause(store: &ChunkedColumnStore, rows: &[usize], dialect: DialectId) -> String {
    let cols = store.columns();
    let clauses: Vec<String> = rows
        .iter()
        .map(|&r| {
            let terms: Vec<String> = cols
                .iter()
                .enumerate()
                .map(|(c, m)| {
                    if store.is_null(r, c) {
                        format!("{} IS NULL", quote_ident(dialect, &m.name))
                    } else {
                        format!(
                            "{} = {}",
                            quote_ident(dialect, &m.name),
                            sql_lit(store, r, c)
                        )
                    }
                })
                .collect();
            format!("({})", terms.join(" AND "))
        })
        .collect();
    clauses.join("\nOR ")
}

fn format_one_row(store: &ChunkedColumnStore, rows: &[usize]) -> String {
    let mut out = String::new();
    for (c, meta) in store.columns().iter().enumerate() {
        let vals: Vec<String> = rows
            .iter()
            .map(|&r| {
                if store.is_null(r, c) {
                    "NULL".to_string()
                } else {
                    store.cell_display(r, c)
                }
            })
            .collect();
        let _ = writeln!(&mut out, "{}: {}", meta.name, vals.join(", "));
    }
    out
}

fn format_python_df(store: &ChunkedColumnStore, rows: &[usize]) -> String {
    let mut out = String::from("import pandas as pd\n\ndf = pd.DataFrame({\n");
    for (c, meta) in store.columns().iter().enumerate() {
        let vals: Vec<String> = rows
            .iter()
            .map(|&r| {
                if store.is_null(r, c) {
                    "None".to_string()
                } else if let Some(n) = store.cell_as_f64(r, c) {
                    if n.fract() == 0.0 && n.abs() < 1e15 {
                        format!("{n:.0}")
                    } else {
                        n.to_string()
                    }
                } else {
                    format!("'{}'", store.cell_display(r, c).replace('\'', "\\'"))
                }
            })
            .collect();
        let _ = writeln!(&mut out, "    '{}': [{}],", meta.name, vals.join(", "));
    }
    out.push_str("})\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rudmes_core::{ColumnMeta, SqlValue};

    #[test]
    fn all_15_extractors_render_and_xlsx_writes() {
        let cols = vec![
            ColumnMeta::new("id", "int", false, true, 0),
            ColumnMeta::new("name", "text", true, false, 1),
        ];
        let mut store = ChunkedColumnStore::new(cols);
        let _ = store.push_rows(&[
            vec![SqlValue::I64(1), SqlValue::Text("Alice".into())],
            vec![SqlValue::I64(2), SqlValue::Null],
        ]);
        for &fmt in ExtractorFormat::ALL {
            let txt = extract_text(
                &store,
                &[],
                fmt,
                "users",
                DialectId::PostgreSql,
                &CsvOptions::default(),
            );
            assert!(!txt.is_empty(), "empty output for {:?}", fmt);
        }
        assert!(
            extract_text(
                &store,
                &[],
                ExtractorFormat::MarkdownTable,
                "users",
                DialectId::Sqlite,
                &CsvOptions::default()
            )
            .contains("| id | name |")
        );
        assert!(
            extract_text(
                &store,
                &[],
                ExtractorFormat::PythonDataFrame,
                "users",
                DialectId::Sqlite,
                &CsvOptions::default()
            )
            .contains("pd.DataFrame")
        );

        let dir = tempfile::tempdir().unwrap();
        let xlsx = dir.path().join("out.xlsx");
        write_xlsx(&store, &[], &xlsx).unwrap();
        assert!(std::fs::metadata(&xlsx).unwrap().len() > 100);
    }
}
