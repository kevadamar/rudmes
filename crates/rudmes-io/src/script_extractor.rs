//! Sandboxed Custom Scriptable Extractors & Aggregators (`P7-02`, `#![forbid(unsafe_code)]`).
//!
//! Zero-dependency deterministic template/expression engine with:
//! - Hard **CPU-step limit** (`max_steps`)
//! - Hard **output memory cap** (`max_output_bytes`)
//! - **Zero** filesystem, network, process-exec, or unsafe access
//!
//! Supported placeholders inside row/header/footer templates:
//! - `{{col_name}}` — raw cell display value
//! - `{{col_name | upper}}`, `{{col_name | lower}}`, `{{col_name | trim}}`
//! - `{{col_name | quote}}` — SQL single-quoted literal
//! - `{{col_name | json}}` — JSON-escaped string literal
//! - `{{col_name | csv}}` — RFC 4180 CSV-escaped field
//! - `{{col_name | len}}` — UTF-8 character count
//! - `{{_row}}` — 1-based row number
//! - `{{_count}}` — total row count (header/footer)

#![forbid(unsafe_code)]

use rudmes_core::{AppError, ColumnMeta, ErrorCode, Result, SqlValue};

/// Hard resource limits enforced on every user script execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScriptLimits {
    pub max_steps: usize,
    pub max_output_bytes: usize,
}

impl Default for ScriptLimits {
    fn default() -> Self {
        Self {
            max_steps: 250_000,
            max_output_bytes: 4 * 1024 * 1024, // 4 MiB cap
        }
    }
}

/// Declarative sandboxed extractor definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptExtractor {
    pub name: String,
    pub header: String,
    pub row_template: String,
    pub row_separator: String,
    pub footer: String,
}

impl ScriptExtractor {
    #[must_use]
    pub fn new(name: impl Into<String>, row_template: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            header: String::new(),
            row_template: row_template.into(),
            row_separator: "\n".to_string(),
            footer: String::new(),
        }
    }
}

fn push_capped(out: &mut String, piece: &str, max_bytes: usize) -> Result<()> {
    if out.len().saturating_add(piece.len()) > max_bytes {
        return Err(AppError::new(
            ErrorCode::Config,
            format!("Script extractor output exceeded memory cap of {max_bytes} bytes"),
        ));
    }
    out.push_str(piece);
    Ok(())
}

fn apply_filter(value: &str, filter: &str) -> Result<String> {
    match filter.trim() {
        "" => Ok(value.to_string()),
        "upper" => Ok(value.to_uppercase()),
        "lower" => Ok(value.to_lowercase()),
        "trim" => Ok(value.trim().to_string()),
        "quote" => Ok(format!("'{}'", value.replace('\'', "''"))),
        "json" => serde_json::to_string(value)
            .map_err(|e| AppError::new(ErrorCode::Internal, format!("JSON encode error: {e}"))),
        "csv" => {
            if value.contains([',', '"', '\n', '\r']) {
                Ok(format!("\"{}\"", value.replace('"', "\"\"")))
            } else {
                Ok(value.to_string())
            }
        }
        "len" => Ok(value.chars().count().to_string()),
        other => Err(AppError::new(
            ErrorCode::QuerySyntax,
            format!("Unknown sandboxed script filter '{other}'"),
        )),
    }
}

fn render_template(
    template: &str,
    columns: &[ColumnMeta],
    row: Option<&[SqlValue]>,
    row_index: usize,
    total_rows: usize,
    steps: &mut usize,
    limits: ScriptLimits,
) -> Result<String> {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;

    while let Some(open) = rest.find("{{") {
        *steps = steps.saturating_add(1);
        if *steps > limits.max_steps {
            return Err(AppError::new(
                ErrorCode::QueryTimeout,
                format!(
                    "Script extractor exceeded CPU step cap ({})",
                    limits.max_steps
                ),
            ));
        }
        push_capped(&mut out, &rest[..open], limits.max_output_bytes)?;
        let after_open = &rest[open + 2..];
        let Some(close) = after_open.find("}}") else {
            return Err(AppError::new(
                ErrorCode::QuerySyntax,
                "Unterminated `{{` placeholder in script extractor template",
            ));
        };
        let expr = after_open[..close].trim();
        let mut parts = expr.split('|');
        let var_name = parts.next().unwrap_or("").trim();

        let mut value = match var_name {
            "_row" => (row_index + 1).to_string(),
            "_count" => total_rows.to_string(),
            name => {
                if let Some(r) = row
                    && let Some(pos) = columns.iter().position(|c| c.name == name)
                {
                    r.get(pos)
                        .map_or_else(|| "NULL".to_string(), SqlValue::to_display_string)
                } else {
                    return Err(AppError::new(
                        ErrorCode::QuerySyntax,
                        format!("Unknown column placeholder '{name}' in script extractor"),
                    ));
                }
            }
        };

        for filter in parts {
            *steps = steps.saturating_add(1);
            if *steps > limits.max_steps {
                return Err(AppError::new(
                    ErrorCode::QueryTimeout,
                    format!(
                        "Script extractor exceeded CPU step cap ({})",
                        limits.max_steps
                    ),
                ));
            }
            value = apply_filter(&value, filter)?;
        }

        push_capped(&mut out, &value, limits.max_output_bytes)?;
        rest = &after_open[close + 2..];
    }

    push_capped(&mut out, rest, limits.max_output_bytes)?;
    Ok(out)
}

/// Runs a sandboxed [`ScriptExtractor`] with strict step & byte caps.
pub fn run_script_extractor(
    script: &ScriptExtractor,
    columns: &[ColumnMeta],
    rows: &[Vec<SqlValue>],
    limits: ScriptLimits,
) -> Result<String> {
    let mut steps = 0usize;
    let mut out = String::new();
    let total = rows.len();

    if !script.header.is_empty() {
        let hdr = render_template(&script.header, columns, None, 0, total, &mut steps, limits)?;
        push_capped(&mut out, &hdr, limits.max_output_bytes)?;
    }

    for (idx, row) in rows.iter().enumerate() {
        if idx > 0 {
            push_capped(&mut out, &script.row_separator, limits.max_output_bytes)?;
        }
        let line = render_template(
            &script.row_template,
            columns,
            Some(row),
            idx,
            total,
            &mut steps,
            limits,
        )?;
        push_capped(&mut out, &line, limits.max_output_bytes)?;
    }

    if !script.footer.is_empty() {
        let ftr = render_template(
            &script.footer,
            columns,
            None,
            total,
            total,
            &mut steps,
            limits,
        )?;
        push_capped(&mut out, &ftr, limits.max_output_bytes)?;
    }

    Ok(out)
}

/// Evaluates a sandboxed numeric aggregator script (`sum`, `avg`, `min`, `max`, `count`).
pub fn run_script_aggregator(op: &str, values: &[SqlValue]) -> Result<f64> {
    let nums: Vec<f64> = values
        .iter()
        .filter_map(|v| match v {
            SqlValue::I64(n) => Some(*n as f64),
            SqlValue::F64(x) if x.is_finite() => Some(*x),
            SqlValue::Decimal(d) | SqlValue::Text(d) => {
                d.trim().parse::<f64>().ok().filter(|x| x.is_finite())
            }
            _ => None,
        })
        .collect();
    match op.trim().to_ascii_lowercase().as_str() {
        "count" => Ok(nums.len() as f64),
        "sum" => Ok(nums.iter().sum()),
        "avg" => {
            if nums.is_empty() {
                Ok(0.0)
            } else {
                Ok(nums.iter().sum::<f64>() / nums.len() as f64)
            }
        }
        "min" => Ok(nums.into_iter().fold(f64::INFINITY, f64::min)),
        "max" => Ok(nums.into_iter().fold(f64::NEG_INFINITY, f64::max)),
        other => Err(AppError::new(
            ErrorCode::QuerySyntax,
            format!("Unknown sandboxed aggregator '{other}'"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_custom_extractor_and_enforces_limits() {
        let cols = vec![
            ColumnMeta::new("id", "int", false, true, 0),
            ColumnMeta::new("name", "text", false, false, 1),
        ];
        let rows = vec![
            vec![SqlValue::I64(1), SqlValue::Text("  ayu  ".into())],
            vec![SqlValue::I64(2), SqlValue::Text("budi".into())],
        ];
        let script = ScriptExtractor {
            name: "KV".into(),
            header: "# total={{_count}}\n".into(),
            row_template: "{{_row}}:{{id}}={{name | trim | upper | json}}".into(),
            row_separator: "\n".into(),
            footer: "\n# end".into(),
        };
        let rendered = run_script_extractor(&script, &cols, &rows, ScriptLimits::default()).ok();
        assert_eq!(
            rendered.as_deref(),
            Some("# total=2\n1:1=\"AYU\"\n2:2=\"BUDI\"\n# end")
        );

        let tiny_bytes = ScriptLimits {
            max_steps: 100,
            max_output_bytes: 8,
        };
        assert!(run_script_extractor(&script, &cols, &rows, tiny_bytes).is_err());

        let tiny_steps = ScriptLimits {
            max_steps: 2,
            max_output_bytes: 1024,
        };
        assert!(run_script_extractor(&script, &cols, &rows, tiny_steps).is_err());
        assert_eq!(
            run_script_aggregator("avg", &[SqlValue::I64(10), SqlValue::I64(20)]).ok(),
            Some(15.0)
        );
    }
}
