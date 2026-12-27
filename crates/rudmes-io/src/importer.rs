//! Streaming Importer for CSV/TSV, JSON/JSONL, and Excel `.xls`/`.xlsx` (`calamine`),
//! with delimiter auto-detection, SQL type inference, column mapping, and
//! cross-datasource `CopyTable` SQL batch builder (`P5-04`, `P5-05`, `P5-06`).

use calamine::{Data, Reader, open_workbook_auto};
use rudmes_core::{AppError, ColumnMeta, DialectId, Result, quote_ident};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

/// Preview and inferred column schema extracted from an import file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportDataset {
    pub detected_delimiter: Option<char>,
    pub has_header: bool,
    pub columns: Vec<ColumnMeta>,
    pub rows: Vec<Vec<String>>,
    pub error_rows: Vec<(usize, String)>,
}

/// Auto-detects delimiter (`,`, `;`, `\t`, `|`) from a sample header line.
#[must_use]
pub fn detect_delimiter(sample_line: &str) -> char {
    let candidates = [',', '\t', ';', '|'];
    candidates
        .into_iter()
        .max_by_key(|&d| sample_line.chars().filter(|&c| c == d).count())
        .unwrap_or(',')
}

/// Infers SQL column type (`BIGINT`, `DOUBLE PRECISION`, `BOOLEAN`, `TEXT`) from sample strings.
#[must_use]
pub fn infer_sql_type(samples: &[&str]) -> &'static str {
    let non_empty: Vec<&str> = samples
        .iter()
        .copied()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("null"))
        .collect();
    if non_empty.is_empty() {
        return "TEXT";
    }
    if non_empty
        .iter()
        .all(|s| matches!(s.to_ascii_lowercase().as_str(), "true" | "false"))
    {
        return "BOOLEAN";
    }
    if non_empty.iter().all(|s| s.parse::<i64>().is_ok()) {
        return "BIGINT";
    }
    if non_empty.iter().all(|s| s.parse::<f64>().is_ok()) {
        return "DOUBLE PRECISION";
    }
    "TEXT"
}

/// Reads CSV/TSV, JSON/JSONL, or `.xls`/`.xlsx` into an [`ImportDataset`] with type inference.
pub fn read_import_file(path: &Path, max_rows: usize) -> Result<ImportDataset> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();

    match ext.as_str() {
        "csv" | "tsv" | "txt" => read_delimited(path, ext == "tsv", max_rows),
        "json" | "jsonl" | "ndjson" => read_json(path, ext != "json", max_rows),
        "xls" | "xlsx" | "ods" => read_excel(path, max_rows),
        _ => Err(AppError::config(format!(
            "Unsupported import format '.{ext}'"
        ))),
    }
}

fn read_delimited(path: &Path, force_tsv: bool, max_rows: usize) -> Result<ImportDataset> {
    let first_line = BufReader::new(
        File::open(path).map_err(|e| AppError::storage(format!("open import file: {e}")))?,
    )
    .lines()
    .next()
    .transpose()
    .map_err(|e| AppError::storage(format!("read sample line: {e}")))?
    .unwrap_or_default();
    let delim = if force_tsv {
        '\t'
    } else {
        detect_delimiter(&first_line)
    };
    let mut reader = csv::ReaderBuilder::new()
        .delimiter(delim as u8)
        .flexible(true)
        .from_path(path)
        .map_err(|e| AppError::storage(format!("csv reader failed: {e}")))?;

    let raw_headers: Vec<String> = reader
        .headers()
        .map_err(|e| AppError::storage(format!("csv headers: {e}")))?
        .iter()
        .map(str::to_string)
        .collect();
    let mut rows = Vec::new();
    let mut error_rows = Vec::new();
    for (idx, rec) in reader.records().enumerate() {
        if rows.len() >= max_rows {
            break;
        }
        match rec {
            Ok(r) => rows.push(r.iter().map(str::to_string).collect()),
            Err(e) => error_rows.push((idx + 2, e.to_string())),
        }
    }
    let columns = infer_columns(&raw_headers, &rows);
    Ok(ImportDataset {
        detected_delimiter: Some(delim),
        has_header: true,
        columns,
        rows,
        error_rows,
    })
}

fn read_json(path: &Path, lines: bool, max_rows: usize) -> Result<ImportDataset> {
    let file = File::open(path).map_err(|e| AppError::storage(format!("open json: {e}")))?;
    let mut items = Vec::new();
    if lines {
        for line in BufReader::new(file).lines() {
            if items.len() >= max_rows {
                break;
            }
            let l = line.map_err(|e| AppError::storage(format!("read jsonl: {e}")))?;
            if l.trim().is_empty() {
                continue;
            }
            let v: serde_json::Value = serde_json::from_str(&l)
                .map_err(|e| AppError::storage(format!("invalid jsonl: {e}")))?;
            items.push(v);
        }
    } else {
        let parsed: serde_json::Value = serde_json::from_reader(BufReader::new(file))
            .map_err(|e| AppError::storage(format!("invalid json: {e}")))?;
        items = match parsed {
            serde_json::Value::Array(arr) => arr.into_iter().take(max_rows).collect(),
            other => vec![other],
        };
    }
    let mut key_set = BTreeSet::new();
    for item in &items {
        if let Some(obj) = item.as_object() {
            for k in obj.keys() {
                key_set.insert(k.clone());
            }
        }
    }
    let headers: Vec<String> = key_set.into_iter().collect();
    let rows: Vec<Vec<String>> = items
        .into_iter()
        .map(|item| {
            headers
                .iter()
                .map(|k| match item.as_object().and_then(|o| o.get(k)) {
                    None | Some(serde_json::Value::Null) => String::new(),
                    Some(serde_json::Value::String(s)) => s.clone(),
                    Some(other) => other.to_string(),
                })
                .collect()
        })
        .collect();
    let columns = infer_columns(&headers, &rows);
    Ok(ImportDataset {
        detected_delimiter: None,
        has_header: true,
        columns,
        rows,
        error_rows: Vec::new(),
    })
}

fn read_excel(path: &Path, max_rows: usize) -> Result<ImportDataset> {
    let mut wb = open_workbook_auto(path)
        .map_err(|e| AppError::storage(format!("open excel workbook failed: {e}")))?;
    let sheet_name = wb
        .sheet_names()
        .first()
        .cloned()
        .ok_or_else(|| AppError::storage("Workbook contains no sheets"))?;
    let range = wb
        .worksheet_range(&sheet_name)
        .map_err(|e| AppError::storage(format!("read worksheet '{sheet_name}': {e}")))?;

    let mut iter = range.rows();
    let headers: Vec<String> = iter
        .next()
        .map(|r| r.iter().map(cell_to_string).collect())
        .unwrap_or_default();
    let rows: Vec<Vec<String>> = iter
        .take(max_rows)
        .map(|r| r.iter().map(cell_to_string).collect())
        .collect();
    let columns = infer_columns(&headers, &rows);
    Ok(ImportDataset {
        detected_delimiter: None,
        has_header: true,
        columns,
        rows,
        error_rows: Vec::new(),
    })
}

fn cell_to_string(c: &Data) -> String {
    match c {
        Data::Empty => String::new(),
        other => other.to_string(),
    }
}

fn infer_columns(headers: &[String], rows: &[Vec<String>]) -> Vec<ColumnMeta> {
    headers
        .iter()
        .enumerate()
        .map(|(idx, name)| {
            let samples: Vec<&str> = rows
                .iter()
                .take(200)
                .filter_map(|r| r.get(idx).map(String::as_str))
                .collect();
            let ty = infer_sql_type(&samples);
            ColumnMeta::new(name, ty, true, false, idx as u32)
        })
        .collect()
}

/// Generates dialect-aware `CREATE TABLE` DDL from inferred import columns.
#[must_use]
pub fn generate_create_table_ddl(
    dialect: DialectId,
    table_name: &str,
    columns: &[ColumnMeta],
) -> String {
    let fq = quote_ident(dialect, table_name);
    let defs: Vec<String> = columns
        .iter()
        .map(|c| format!("    {} {}", quote_ident(dialect, &c.name), c.data_type))
        .collect();
    format!("CREATE TABLE {fq} (\n{}\n);", defs.join(",\n"))
}

/// Builds transactional batched `INSERT` statements for Import & cross-DB `CopyTable` (`P5-05`, `P5-06`).
#[must_use]
pub fn build_batch_inserts(
    dialect: DialectId,
    table_name: &str,
    target_columns: &[String],
    rows: &[Vec<String>],
    batch_size: usize,
) -> Vec<String> {
    if rows.is_empty() || target_columns.is_empty() {
        return Vec::new();
    }
    let fq = quote_ident(dialect, table_name);
    let col_list = target_columns
        .iter()
        .map(|c| quote_ident(dialect, c))
        .collect::<Vec<_>>()
        .join(", ");
    let step = batch_size.max(1);
    let mut out = Vec::new();

    for chunk in rows.chunks(step) {
        let tuples: Vec<String> = chunk
            .iter()
            .map(|r| {
                let vals: Vec<String> = (0..target_columns.len())
                    .map(|c| match r.get(c).map(String::as_str) {
                        None | Some("") => "NULL".to_string(),
                        Some(v) if v.eq_ignore_ascii_case("null") => "NULL".to_string(),
                        Some(v) if v.parse::<f64>().is_ok() && !v.starts_with('0') => v.to_string(),
                        Some(v) => format!("'{}'", v.replace('\'', "''")),
                    })
                    .collect();
                format!("({})", vals.join(", "))
            })
            .collect();
        out.push(format!(
            "INSERT INTO {fq} ({col_list}) VALUES {};",
            tuples.join(", ")
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn detects_delimiter_infers_types_and_builds_copy_batches() {
        assert_eq!(detect_delimiter("a;b;c"), ';');
        assert_eq!(infer_sql_type(&["1", "42", ""]), "BIGINT");
        assert_eq!(infer_sql_type(&["1.5", "2.0"]), "DOUBLE PRECISION");
        assert_eq!(infer_sql_type(&["true", "false"]), "BOOLEAN");

        let dir = tempfile::tempdir().unwrap();
        let csv = dir.path().join("users.csv");
        let mut f = File::create(&csv).unwrap();
        writeln!(f, "id,score,active\n1,9.5,true\n2,8.0,false").unwrap();
        let ds = read_import_file(&csv, 100).unwrap();
        assert_eq!(ds.columns[0].data_type, "BIGINT");
        assert_eq!(ds.columns[1].data_type, "DOUBLE PRECISION");
        assert_eq!(ds.columns[2].data_type, "BOOLEAN");

        let batches = build_batch_inserts(
            DialectId::PostgreSql,
            "users_copy",
            &["id".into(), "name".into()],
            &[vec!["1".into(), "O'Brien".into()]],
            50,
        );
        assert_eq!(
            batches,
            vec!["INSERT INTO \"users_copy\" (\"id\", \"name\") VALUES (1, 'O''Brien');"]
        );
    }
}
