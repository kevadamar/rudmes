//! 26 Safety, Semantic & Code-Quality SQL Inspections (`P4-05`, `P4-06`, `P4-07`)
//! powered by `sqlparser` AST + disk-backed `CatalogStore` metadata checks.

use crate::scope::{byte_to_line, resolve_scope};
use crate::splitter::split_statements;
use rudmes_core::{DataSourceId, DialectId};
use rudmes_storage::CatalogStore;
use serde::{Deserialize, Serialize};
use sqlparser::ast::{
    AlterTableOperation, Expr, GroupByExpr, JoinConstraint, JoinOperator, Query, SelectItem,
    SetExpr, Statement, TableFactor, Value,
};
use sqlparser::dialect::{
    GenericDialect, MsSqlDialect, MySqlDialect, PostgreSqlDialect, SQLiteDialect,
};
use sqlparser::parser::Parser;
use std::collections::{HashMap, HashSet};

/// Severity levels mapped directly to inline squigglies & `Problems` panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum InspectionSeverity {
    Error,
    Warning,
    Hint,
}

/// One actionable inspection diagnostic.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SqlDiagnostic {
    pub code: &'static str,
    pub severity: InspectionSeverity,
    pub message: String,
    pub line: u32,
    pub column: u32,
    pub quick_fix_hint: Option<String>,
}

/// Returns `true` if `sql` contains an unguarded `DELETE` / `UPDATE` without `WHERE`
/// (`P4-05` hard confirmation modal trigger before execution!).
#[must_use]
pub fn is_dangerous_mutation(sql: &str, dialect: DialectId) -> Option<&'static str> {
    let diags = inspect_sql(sql, dialect, None, None, false);
    if diags.iter().any(|d| d.code == "SqlWithoutWhere") {
        Some("SqlWithoutWhere")
    } else {
        None
    }
}

/// Runs 26 safety, semantic/resolve, and code-quality inspections on `sql`.
#[must_use]
pub fn inspect_sql(
    sql: &str,
    dialect: DialectId,
    catalog: Option<&CatalogStore>,
    ds_id: Option<DataSourceId>,
    read_only_connection: bool,
) -> Vec<SqlDiagnostic> {
    let mut out = Vec::new();
    let parsed_dialect = to_sqlparser_dialect(dialect);

    for stmt_span in split_statements(sql, dialect) {
        let base_line = byte_to_line(sql, stmt_span.start_byte);
        let stmt_sql = &stmt_span.sql;
        let upper = stmt_sql.to_ascii_uppercase();

        // Lexical checks covering incomplete SQL as well.
        if upper.contains("SELECT *") {
            push(
                &mut out,
                "SqlSelectStar",
                InspectionSeverity::Hint,
                "Avoid SELECT * in production queries; expand columns explicitly.",
                base_line,
                Some("Use ExpandColumnList intention"),
            );
        }
        if stmt_sql.contains("!=") {
            push(
                &mut out,
                "SqlNotEqualStyle",
                InspectionSeverity::Hint,
                "Consider standard SQL '<>' instead of '!=' for portability.",
                base_line,
                None,
            );
        }
        if upper.contains("LIKE '%") {
            push(
                &mut out,
                "SqlLeadingWildcardLike",
                InspectionSeverity::Hint,
                "Leading wildcard in LIKE prevents B-tree index lookup.",
                base_line,
                None,
            );
        }
        if upper.contains("1 = 1") || upper.contains("1=1") || upper.contains("1 = 0") {
            push(
                &mut out,
                "SqlConstantExpression",
                InspectionSeverity::Warning,
                "Constant tautology/contradiction detected in predicate.",
                base_line,
                None,
            );
        }
        if upper.contains("ELSE NULL") {
            push(
                &mut out,
                "SqlRedundantElseNull",
                InspectionSeverity::Hint,
                "Redundant 'ELSE NULL' in CASE expression (NULL is implicit).",
                base_line,
                None,
            );
        }
        if upper.contains("CASE WHEN") && upper.contains("IS NULL THEN") {
            push(
                &mut out,
                "SqlCaseVsCoalesce",
                InspectionSeverity::Hint,
                "Consider simplifying CASE WHEN x IS NULL THEN y ELSE x END to COALESCE(x, y).",
                base_line,
                None,
            );
        }
        if upper.matches(" LIMIT ").count() > 1 {
            push(
                &mut out,
                "SqlMultipleLimitClauses",
                InspectionSeverity::Error,
                "Multiple LIMIT clauses detected in statement.",
                base_line,
                None,
            );
        }
        if upper.contains("LIMIT 0") {
            push(
                &mut out,
                "SqlRedundantLimit",
                InspectionSeverity::Warning,
                "LIMIT 0 returns zero rows.",
                base_line,
                None,
            );
        }

        let ast_result = Parser::parse_sql(parsed_dialect.as_ref(), stmt_sql);
        let Ok(stmts) = ast_result else {
            // Lexical fallback for unguarded DELETE/UPDATE even if SQL has syntax tail.
            if (upper.starts_with("DELETE ") || upper.starts_with("UPDATE "))
                && !upper.contains(" WHERE ")
            {
                push(
                    &mut out,
                    "SqlWithoutWhere",
                    InspectionSeverity::Error,
                    "DELETE/UPDATE without WHERE clause will affect every row!",
                    base_line,
                    Some("Preview as SELECT or add a WHERE clause"),
                );
            }
            continue;
        };

        for ast in stmts {
            inspect_statement(
                &ast,
                stmt_sql,
                base_line,
                catalog,
                ds_id,
                read_only_connection,
                &mut out,
            );
        }
    }

    out.sort_by(|a, b| {
        a.severity
            .cmp(&b.severity)
            .then_with(|| a.line.cmp(&b.line))
    });
    out
}

fn inspect_statement(
    stmt: &Statement,
    stmt_sql: &str,
    line: u32,
    catalog: Option<&CatalogStore>,
    ds_id: Option<DataSourceId>,
    read_only: bool,
    out: &mut Vec<SqlDiagnostic>,
) {
    // 1. Read-Only Side Effects (P4-05)
    let is_mutation = matches!(
        stmt,
        Statement::Insert { .. }
            | Statement::Update { .. }
            | Statement::Delete { .. }
            | Statement::Drop { .. }
            | Statement::Truncate { .. }
            | Statement::AlterTable { .. }
    );
    if read_only && is_mutation {
        push(
            out,
            "SqlSideEffects",
            InspectionSeverity::Error,
            "Mutating statement is blocked on a Read-Only connection.",
            line,
            None,
        );
    }

    match stmt {
        Statement::Delete(del) => {
            if del.selection.is_none() {
                push(
                    out,
                    "SqlWithoutWhere",
                    InspectionSeverity::Error,
                    "DELETE without WHERE clause will delete every row in the table!",
                    line,
                    Some("Preview as SELECT or add a WHERE clause"),
                );
            }
        }
        Statement::Update(upd) => {
            if upd.selection.is_none() {
                push(
                    out,
                    "SqlWithoutWhere",
                    InspectionSeverity::Error,
                    "UPDATE without WHERE clause will update every row in the table!",
                    line,
                    Some("Preview as SELECT or add a WHERE clause"),
                );
            }
        }
        Statement::Insert(ins) => {
            let target_name = ins.table.to_string();
            let col_count = ins.columns.len();
            if let Some(source) = &ins.source
                && let SetExpr::Values(values) = source.body.as_ref()
            {
                for row in &values.rows {
                    if col_count > 0 && row.len() != col_count {
                        push(
                            out,
                            "SqlInsertValuesCount",
                            InspectionSeverity::Error,
                            format!(
                                "INSERT column count ({col_count}) does not match VALUES count ({}).",
                                row.len()
                            ),
                            line,
                            None,
                        );
                    }
                    if let (Some(cat), Some(id)) = (catalog, ds_id)
                        && let Some(detail) = find_table_detail(cat, id, &target_name)
                    {
                        for (idx, col_ident) in ins.columns.iter().enumerate() {
                            if let Some(meta) = detail
                                .columns
                                .iter()
                                .find(|c| c.name.eq_ignore_ascii_case(&col_ident.to_string()))
                            {
                                if meta.is_generated {
                                    push(
                                        out,
                                        "SqlInsertIntoGeneratedColumn",
                                        InspectionSeverity::Error,
                                        format!(
                                            "Cannot INSERT into generated column '{}'.",
                                            meta.name
                                        ),
                                        line,
                                        None,
                                    );
                                }
                                if !meta.nullable
                                    && meta.default_expr.is_none()
                                    && let Some(Expr::Value(vw)) = row.get(idx)
                                    && matches!(vw.value, Value::Null)
                                {
                                    push(
                                        out,
                                        "SqlInsertNullIntoNotNull",
                                        InspectionSeverity::Error,
                                        format!(
                                            "Inserting NULL into NOT NULL column '{}' without default.",
                                            meta.name
                                        ),
                                        line,
                                        None,
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
        Statement::AlterTable(alter) => {
            let table_name = alter.name.to_string();
            let detail = match (catalog, ds_id) {
                (Some(cat), Some(id)) => find_table_detail(cat, id, &table_name),
                _ => None,
            };
            for op in &alter.operations {
                match op {
                    AlterTableOperation::DropColumn { column_names, .. } => {
                        if let Some(det) = &detail {
                            for cn in column_names {
                                let indexed = det.indexes.iter().any(|idx| {
                                    idx.columns
                                        .iter()
                                        .any(|c| c.eq_ignore_ascii_case(&cn.to_string()))
                                });
                                if indexed {
                                    push(
                                        out,
                                        "SqlDropIndexedColumn",
                                        InspectionSeverity::Warning,
                                        format!(
                                            "Dropping indexed column '{}' may degrade queries or drop indexes.",
                                            cn.value
                                        ),
                                        line,
                                        None,
                                    );
                                }
                            }
                        }
                    }
                    AlterTableOperation::AddColumn { column_def, .. } => {
                        let s = column_def.to_string().to_ascii_uppercase();
                        if s.contains("NOT NULL") && !s.contains("DEFAULT") {
                            push(
                                out,
                                "SqlAddNotNullColumnWithoutDefault",
                                InspectionSeverity::Warning,
                                format!(
                                    "Adding NOT NULL column '{}' without DEFAULT fails on non-empty tables.",
                                    column_def.name.value
                                ),
                                line,
                                None,
                            );
                        }
                    }
                    _ => {}
                }
            }
        }
        Statement::Query(query) => {
            inspect_query(query, stmt_sql, line, catalog, ds_id, out);
        }
        _ => {}
    }
}

fn inspect_query(
    query: &Query,
    stmt_sql: &str,
    line: u32,
    catalog: Option<&CatalogStore>,
    ds_id: Option<DataSourceId>,
    out: &mut Vec<SqlDiagnostic>,
) {
    // Check unused CTEs (`SqlUnusedCte`).
    if let Some(with) = &query.with {
        let body_lower = query.body.to_string().to_ascii_lowercase();
        for cte in &with.cte_tables {
            let name = cte.alias.name.value.to_ascii_lowercase();
            if !body_lower.contains(&name) {
                push(
                    out,
                    "SqlUnusedCte",
                    InspectionSeverity::Warning,
                    format!(
                        "CTE '{}' is defined but never referenced.",
                        cte.alias.name.value
                    ),
                    line,
                    None,
                );
            }
        }
    }

    // Check explicit ASC (`SqlRedundantOrderingDirection`) & numeric ORDER BY (`SqlOrderByNumericPos`).
    if let Some(order_by) = &query.order_by {
        let order_str = order_by.to_string();
        if order_str.to_ascii_uppercase().contains(" ASC") {
            push(
                out,
                "SqlRedundantOrderingDirection",
                InspectionSeverity::Hint,
                "ASC is the default sort direction and can be omitted.",
                line,
                None,
            );
        }
        if order_str.split(',').any(|p| {
            p.split_whitespace()
                .next()
                .is_some_and(|w| w.chars().all(|c| c.is_ascii_digit()))
        }) {
            push(
                out,
                "SqlOrderByNumericPos",
                InspectionSeverity::Hint,
                "Avoid positional ORDER BY integers; reference column names explicitly.",
                line,
                None,
            );
        }
    }

    let SetExpr::Select(select) = query.body.as_ref() else {
        return;
    };

    // Track aliases & table resolution.
    let mut seen_aliases = HashSet::new();
    let mut table_cols: HashMap<String, Vec<String>> = HashMap::new();
    let scope = resolve_scope(stmt_sql);
    let cte_set: HashSet<String> = scope
        .ctes
        .iter()
        .map(|(c, _, _)| c.to_ascii_lowercase())
        .collect();

    for twj in &select.from {
        inspect_table_factor(
            &twj.relation,
            line,
            catalog,
            ds_id,
            &cte_set,
            &mut seen_aliases,
            &mut table_cols,
            out,
        );
        for join in &twj.joins {
            inspect_table_factor(
                &join.relation,
                line,
                catalog,
                ds_id,
                &cte_set,
                &mut seen_aliases,
                &mut table_cols,
                out,
            );
            let needs_on = matches!(
                join.join_operator,
                JoinOperator::Join(JoinConstraint::None)
                    | JoinOperator::Inner(JoinConstraint::None)
                    | JoinOperator::Left(JoinConstraint::None)
                    | JoinOperator::LeftOuter(JoinConstraint::None)
                    | JoinOperator::Right(JoinConstraint::None)
                    | JoinOperator::RightOuter(JoinConstraint::None)
            );
            if needs_on {
                push(
                    out,
                    "SqlJoinWithoutOn",
                    InspectionSeverity::Warning,
                    "JOIN clause has no ON or USING condition (Cartesian product risk).",
                    line,
                    None,
                );
            }
        }
    }

    // Projection checks: duplicate column, redundant alias, ambiguous column, resolve, GROUP BY.
    let mut projected_names = HashSet::new();
    let mut has_aggregate = false;
    let mut non_agg_cols = Vec::new();

    for item in &select.projection {
        match item {
            SelectItem::ExprWithAlias { expr, alias } => {
                let expr_txt = expr.to_string();
                if expr_txt.eq_ignore_ascii_case(&alias.value)
                    || expr_txt
                        .rsplit('.')
                        .next()
                        .is_some_and(|last| last.eq_ignore_ascii_case(&alias.value))
                {
                    push(
                        out,
                        "SqlRedundantAlias",
                        InspectionSeverity::Hint,
                        format!("Alias '{}' is identical to column name.", alias.value),
                        line,
                        None,
                    );
                }
                if !projected_names.insert(alias.value.to_ascii_lowercase()) {
                    push(
                        out,
                        "SqlDuplicateColumn",
                        InspectionSeverity::Warning,
                        format!("Duplicate output column '{}'.", alias.value),
                        line,
                        None,
                    );
                }
            }
            SelectItem::UnnamedExpr(expr) => {
                let expr_str = expr.to_string();
                let up = expr_str.to_ascii_uppercase();
                if up.contains("COUNT(")
                    || up.contains("SUM(")
                    || up.contains("AVG(")
                    || up.contains("MIN(")
                    || up.contains("MAX(")
                {
                    has_aggregate = true;
                } else if matches!(expr, Expr::Identifier(_) | Expr::CompoundIdentifier(_)) {
                    non_agg_cols.push(expr_str.clone());
                }
                if let Expr::Identifier(ident) = expr {
                    let key = ident.value.to_ascii_lowercase();
                    if !projected_names.insert(key.clone()) {
                        push(
                            out,
                            "SqlDuplicateColumn",
                            InspectionSeverity::Warning,
                            format!("Duplicate column '{}' in SELECT list.", ident.value),
                            line,
                            None,
                        );
                    }
                    if !table_cols.is_empty() {
                        let owners = table_cols
                            .values()
                            .filter(|cols| cols.iter().any(|c| c.eq_ignore_ascii_case(&key)))
                            .count();
                        if owners > 1 {
                            push(
                                out,
                                "SqlAmbiguousColumn",
                                InspectionSeverity::Error,
                                format!(
                                    "Column '{}' is ambiguous across multiple joined tables.",
                                    ident.value
                                ),
                                line,
                                Some("Qualify with table alias"),
                            );
                        } else if owners == 0 && !table_cols.is_empty() {
                            push(
                                out,
                                "SqlResolve",
                                InspectionSeverity::Error,
                                format!("Column '{}' not found in tables in scope.", ident.value),
                                line,
                                None,
                            );
                        }
                    }
                }
            }
            _ => {}
        }
    }

    if has_aggregate && !non_agg_cols.is_empty() {
        let group_str = match &select.group_by {
            GroupByExpr::Expressions(exprs, _) => exprs
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(",")
                .to_ascii_lowercase(),
            GroupByExpr::All(_) => "all".to_string(),
        };
        if group_str != "all" {
            for col in non_agg_cols {
                if !group_str.contains(&col.to_ascii_lowercase()) {
                    push(
                        out,
                        "SqlShouldBeInGroupBy",
                        InspectionSeverity::Error,
                        format!("Non-aggregated column '{col}' should be included in GROUP BY."),
                        line,
                        None,
                    );
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn inspect_table_factor(
    tf: &TableFactor,
    line: u32,
    catalog: Option<&CatalogStore>,
    ds_id: Option<DataSourceId>,
    cte_set: &HashSet<String>,
    seen_aliases: &mut HashSet<String>,
    table_cols: &mut HashMap<String, Vec<String>>,
    out: &mut Vec<SqlDiagnostic>,
) {
    match tf {
        TableFactor::Derived { alias, .. } if alias.is_none() => {
            push(
                out,
                "SqlDerivedTableAlias",
                InspectionSeverity::Error,
                "Subquery in FROM must have an alias.",
                line,
                Some("Add 'AS sub'"),
            );
        }
        TableFactor::Table { name, alias, .. } => {
            let tname = name.to_string();
            let raw_table = tname.rsplit('.').next().unwrap_or(&tname);
            let eff_alias = alias
                .as_ref()
                .map_or_else(|| raw_table.to_string(), |a| a.name.value.clone());
            if let Some(a) = alias
                && a.name.value.eq_ignore_ascii_case(raw_table)
            {
                push(
                    out,
                    "SqlRedundantAlias",
                    InspectionSeverity::Hint,
                    format!(
                        "Redundant table alias '{}' matches table name.",
                        a.name.value
                    ),
                    line,
                    None,
                );
            }
            if !seen_aliases.insert(eff_alias.to_ascii_lowercase()) {
                push(
                    out,
                    "SqlShadowingAlias",
                    InspectionSeverity::Warning,
                    format!("Duplicate or shadowing alias '{eff_alias}'."),
                    line,
                    None,
                );
            }
            if let (Some(cat), Some(id)) = (catalog, ds_id)
                && !cte_set.contains(&raw_table.to_ascii_lowercase())
            {
                match find_table_detail(cat, id, &tname) {
                    Some(detail) => {
                        table_cols.insert(
                            eff_alias.to_ascii_lowercase(),
                            detail
                                .columns
                                .iter()
                                .map(|c| c.name.to_ascii_lowercase())
                                .collect(),
                        );
                    }
                    None => {
                        push(
                            out,
                            "SqlResolve",
                            InspectionSeverity::Error,
                            format!("Table or view '{tname}' not found in cached catalog."),
                            line,
                            None,
                        );
                    }
                }
            }
        }
        _ => {}
    }
}

fn find_table_detail(
    cat: &CatalogStore,
    ds_id: DataSourceId,
    qualified_name: &str,
) -> Option<rudmes_storage::CachedTableDetail> {
    let cleaned = qualified_name.replace(['"', '`', '[', ']'], "");
    let (schema, table) = match cleaned.split_once('.') {
        Some((s, t)) => (Some(s), t),
        None => (None, cleaned.as_str()),
    };
    let objs = cat.list_objects(ds_id, schema, Some(table), 20).ok()?;
    let obj = objs
        .into_iter()
        .find(|o| o.name.eq_ignore_ascii_case(table))?;
    cat.get_table_detail(obj.id).ok().flatten()
}

fn to_sqlparser_dialect(dialect: DialectId) -> Box<dyn sqlparser::dialect::Dialect> {
    match dialect {
        DialectId::PostgreSql => Box::new(PostgreSqlDialect {}),
        DialectId::MySql | DialectId::MariaDb => Box::new(MySqlDialect {}),
        DialectId::Sqlite => Box::new(SQLiteDialect {}),
        DialectId::MsSql => Box::new(MsSqlDialect {}),
        _ => Box::new(GenericDialect {}),
    }
}

fn push(
    out: &mut Vec<SqlDiagnostic>,
    code: &'static str,
    severity: InspectionSeverity,
    message: impl Into<String>,
    line: u32,
    hint: Option<&str>,
) {
    out.push(SqlDiagnostic {
        code,
        severity,
        message: message.into(),
        line,
        column: 1,
        quick_fix_hint: hint.map(str::to_string),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catches_safety_and_semantic_defects() {
        let sql = "DELETE FROM users;";
        assert_eq!(
            is_dangerous_mutation(sql, DialectId::PostgreSql),
            Some("SqlWithoutWhere")
        );

        let diags = inspect_sql(
            "INSERT INTO users (id, email) VALUES (1);",
            DialectId::PostgreSql,
            None,
            None,
            true,
        );
        assert!(diags.iter().any(|d| d.code == "SqlInsertValuesCount"));
        assert!(diags.iter().any(|d| d.code == "SqlSideEffects"));

        let q = inspect_sql(
            "WITH unused_c AS (SELECT 1) SELECT a, a FROM users JOIN orders;",
            DialectId::PostgreSql,
            None,
            None,
            false,
        );
        assert!(q.iter().any(|d| d.code == "SqlUnusedCte"));
        assert!(q.iter().any(|d| d.code == "SqlDuplicateColumn"));
        assert!(q.iter().any(|d| d.code == "SqlJoinWithoutOn"));
    }
}
