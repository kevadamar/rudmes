//! `tree-sitter-sequel` incremental syntax analysis and code-folding ranges (`P2-02`).

use tree_sitter::{Node, Parser};

/// A foldable multi-line region detected from the Tree-sitter SQL CST.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FoldRange {
    pub start_line: u32,
    pub end_line: u32,
}

/// Compact summary returned by [`analyze_sql`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SyntaxSummary {
    pub has_errors: bool,
    pub statement_count: usize,
    pub fold_ranges: Vec<FoldRange>,
}

/// Parses `sql` with `tree-sitter-sequel` and extracts folding ranges for
/// multi-line statements, CTEs, subqueries, comments, and `BEGIN..END` blocks.
#[must_use]
pub fn analyze_sql(sql: &str) -> SyntaxSummary {
    let mut parser = Parser::new();
    let lang = tree_sitter_sequel::LANGUAGE.into();
    if parser.set_language(&lang).is_err() {
        return SyntaxSummary::default();
    }
    let Some(tree) = parser.parse(sql, None) else {
        return SyntaxSummary::default();
    };
    let root = tree.root_node();
    let mut fold_ranges = Vec::new();
    let mut statement_count = 0usize;

    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        if child.kind() == "statement" {
            statement_count += 1;
        }
    }
    collect_folds(root, &mut fold_ranges);

    SyntaxSummary {
        has_errors: root.has_error(),
        statement_count,
        fold_ranges,
    }
}

fn collect_folds(node: Node<'_>, out: &mut Vec<FoldRange>) {
    let kind = node.kind();
    let start_line = node.start_position().row as u32 + 1;
    let end_line = node.end_position().row as u32 + 1;

    let foldable = matches!(
        kind,
        "statement"
            | "cte"
            | "subquery"
            | "comment"
            | "marginalia"
            | "block"
            | "case"
            | "column_definitions"
    );
    if foldable && end_line > start_line {
        out.push(FoldRange {
            start_line,
            end_line,
        });
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_folds(child, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cte_and_extracts_fold_ranges() {
        let sql = "WITH active AS (\n  SELECT id, name\n  FROM users\n  WHERE active = true\n)\nSELECT * FROM active;\n";
        let summary = analyze_sql(sql);
        assert!(!summary.has_errors);
        assert_eq!(summary.statement_count, 1);
        assert!(!summary.fold_ranges.is_empty());
    }

    #[test]
    fn detects_syntax_error_node() {
        let summary = analyze_sql("SELECT FROM WHERE ===;");
        assert!(summary.has_errors);
    }
}
