//! Side-by-side text & JSON cell comparison backed by `similar` (`P3-09`).

use similar::{ChangeTag, TextDiff};

/// Tag for one line inside a [`DiffLine`] comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffKind {
    Equal,
    Removed,
    Added,
}

/// One unified diff entry produced by [`compare_cells`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: DiffKind,
    pub left_line: Option<usize>,
    pub right_line: Option<usize>,
    pub content: String,
}

/// Formats JSON strings cleanly with 2-space indentation if valid JSON.
#[must_use]
pub fn pretty_format_value(raw: &str) -> String {
    let trimmed = raw.trim();
    if ((trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']')))
        && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(trimmed)
        && let Ok(pretty) = serde_json::to_string_pretty(&parsed)
    {
        return pretty;
    }
    raw.to_string()
}

/// Computes a line-oriented diff between two cell values (auto-pretty-prints JSON).
#[must_use]
pub fn compare_cells(left: &str, right: &str) -> Vec<DiffLine> {
    let left_fmt = pretty_format_value(left);
    let right_fmt = pretty_format_value(right);
    let diff = TextDiff::from_lines(&left_fmt, &right_fmt);

    diff.iter_all_changes()
        .map(|change| {
            let kind = match change.tag() {
                ChangeTag::Equal => DiffKind::Equal,
                ChangeTag::Delete => DiffKind::Removed,
                ChangeTag::Insert => DiffKind::Added,
            };
            DiffLine {
                kind,
                left_line: change.old_index().map(|i| i + 1),
                right_line: change.new_index().map(|i| i + 1),
                content: change.value().trim_end_matches('\n').to_string(),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_json_cells_structurally() {
        let lines = compare_cells(r#"{"a":1,"b":2}"#, r#"{"a":1,"b":3}"#);
        assert!(
            lines
                .iter()
                .any(|l| l.kind == DiffKind::Removed && l.content.contains('2'))
        );
        assert!(
            lines
                .iter()
                .any(|l| l.kind == DiffKind::Added && l.content.contains('3'))
        );
    }
}
