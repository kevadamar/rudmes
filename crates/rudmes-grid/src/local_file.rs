//! Direct local file loader (`.csv`, `.tsv`, `.json`, `.jsonl`) into
//! [`ChunkedColumnStore`] without creating a database (`P3-19`).

use crate::store::ChunkedColumnStore;
use rudmes_core::{AppError, ColumnMeta, Result, SqlValue};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

/// Opens a local `.csv`, `.tsv`, `.json`, or `.jsonl` file straight into a columnar store.
pub fn load_local_file(path: &Path, max_rows: usize) -> Result<ChunkedColumnStore> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();

    match ext.as_str() {
        "csv" => load_delimited(path, b',', max_rows),
        "tsv" => load_delimited(path, b'\t', max_rows),
        "json" => load_json_array(path, max_rows),
        "jsonl" | "ndjson" => load_jsonl(path, max_rows),
        _ => Err(AppError::config(format!(
            "Unsupported local grid file extension '.{ext}' (expected csv, tsv, json, or jsonl)"
        ))),
    }
}

fn load_delimited(path: &Path, delimiter: u8, max_rows: usize) -> Result<ChunkedColumnStore> {
    let mut reader = csv::ReaderBuilder::new()
        .delimiter(delimiter)
        .flexible(true)
        .from_path(path)
        .map_err(|e| AppError::storage(format!("Failed to open {}: {e}", path.display())))?;

    let headers = reader
        .headers()
        .map_err(|e| AppError::storage(format!("Failed to read header: {e}")))?
        .iter()
        .enumerate()
        .map(|(i, name)| ColumnMeta::new(name, "text", true, false, i as u32))
        .collect::<Vec<_>>();

    let mut store = ChunkedColumnStore::with_row_cap(headers, max_rows);
    for rec in reader.records() {
        let rec = rec.map_err(|e| AppError::storage(format!("Malformed CSV row: {e}")))?;
        let vals: Vec<String> = rec.iter().map(str::to_string).collect();
        if !store.push_string_row(&vals) {
            break;
        }
    }
    Ok(store)
}

fn load_json_array(path: &Path, max_rows: usize) -> Result<ChunkedColumnStore> {
    let file = File::open(path)
        .map_err(|e| AppError::storage(format!("Failed to open {}: {e}", path.display())))?;
    let parsed: serde_json::Value = serde_json::from_reader(BufReader::new(file))
        .map_err(|e| AppError::storage(format!("Invalid JSON: {e}")))?;

    let items = match parsed {
        serde_json::Value::Array(arr) => arr,
        other => vec![other],
    };
    objects_to_store(&items, max_rows)
}

fn load_jsonl(path: &Path, max_rows: usize) -> Result<ChunkedColumnStore> {
    let file = File::open(path)
        .map_err(|e| AppError::storage(format!("Failed to open {}: {e}", path.display())))?;
    let reader = BufReader::new(file);
    let mut items = Vec::new();
    for line in reader.lines() {
        if items.len() >= max_rows {
            break;
        }
        let line = line.map_err(|e| AppError::storage(format!("Read error: {e}")))?;
        if line.trim().is_empty() {
            continue;
        }
        let v: serde_json::Value = serde_json::from_str(&line)
            .map_err(|e| AppError::storage(format!("Invalid JSONL line: {e}")))?;
        items.push(v);
    }
    objects_to_store(&items, max_rows)
}

fn objects_to_store(items: &[serde_json::Value], max_rows: usize) -> Result<ChunkedColumnStore> {
    let mut keys = BTreeSet::new();
    let mut any_object = false;
    for item in items.iter().take(max_rows) {
        if let Some(obj) = item.as_object() {
            any_object = true;
            for k in obj.keys() {
                keys.insert(k.clone());
            }
        }
    }

    if !any_object {
        let cols = vec![ColumnMeta::new("value", "json", true, false, 0)];
        let mut store = ChunkedColumnStore::with_row_cap(cols, max_rows);
        for item in items.iter().take(max_rows) {
            let _ = store.push_rows(&[vec![json_to_sql_value(item)]]);
        }
        return Ok(store);
    }

    let key_vec: Vec<String> = keys.into_iter().collect();
    let cols: Vec<ColumnMeta> = key_vec
        .iter()
        .enumerate()
        .map(|(i, k)| ColumnMeta::new(k, "json", true, false, i as u32))
        .collect();
    let mut store = ChunkedColumnStore::with_row_cap(cols, max_rows);

    for item in items.iter().take(max_rows) {
        let row: Vec<SqlValue> = key_vec
            .iter()
            .map(|k| {
                item.as_object()
                    .and_then(|o| o.get(k))
                    .map_or(SqlValue::Null, json_to_sql_value)
            })
            .collect();
        let _ = store.push_rows(&[row]);
    }
    Ok(store)
}

fn json_to_sql_value(v: &serde_json::Value) -> SqlValue {
    match v {
        serde_json::Value::Null => SqlValue::Null,
        serde_json::Value::Bool(b) => SqlValue::Bool(*b),
        serde_json::Value::Number(n) => n
            .as_i64()
            .map(SqlValue::I64)
            .or_else(|| n.as_f64().map(SqlValue::F64))
            .unwrap_or_else(|| SqlValue::Text(n.to_string())),
        serde_json::Value::String(s) => SqlValue::Text(s.clone()),
        other => SqlValue::Json(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn loads_csv_and_json_directly_into_store() {
        let dir = tempfile::tempdir().unwrap();
        let csv_path = dir.path().join("sample.csv");
        let mut f = File::create(&csv_path).unwrap();
        writeln!(f, "id,name\n1,Alice\n2,Bob").unwrap();
        let store = load_local_file(&csv_path, 100).unwrap();
        assert_eq!(store.row_count(), 2);
        assert_eq!(store.cell_display(1, 1), "Bob");

        let json_path = dir.path().join("sample.json");
        std::fs::write(
            &json_path,
            r#"[{"id":10,"active":true},{"id":20,"active":false}]"#,
        )
        .unwrap();
        let jstore = load_local_file(&json_path, 100).unwrap();
        assert_eq!(jstore.row_count(), 2);
        assert_eq!(jstore.cell_display(0, 1), "10");
    }
}
