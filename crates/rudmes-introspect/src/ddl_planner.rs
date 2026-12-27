//! Schema Modification Model & Dialect DDL Planner (`P5-08`).
//!
//! Generates `ALTER TABLE` scripts across PostgreSQL, MySQL, and SQLite — including
//! automatic **SQLite table-rebuild** scripts when dropping or altering column types!

use rudmes_core::{DialectId, quote_ident};
use rudmes_storage::CachedColumn;
use serde::{Deserialize, Serialize};

/// One visual schema modification staged in the `Modify Table` dialog (`Cmd+F6`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TableModification {
    AddColumn {
        name: String,
        data_type: String,
        nullable: bool,
        default_expr: Option<String>,
    },
    DropColumn {
        name: String,
    },
    RenameColumn {
        old_name: String,
        new_name: String,
    },
    AlterColumnType {
        name: String,
        new_type: String,
    },
    SetNullable {
        name: String,
        nullable: bool,
    },
    AddIndex {
        name: String,
        columns: Vec<String>,
        unique: bool,
    },
    DropIndex {
        name: String,
    },
    SetTableComment {
        comment: String,
    },
}

/// Plans dialect-accurate DDL statements for a list of staged [`TableModification`]s.
#[must_use]
pub fn plan_alter_table(
    dialect: DialectId,
    schema: Option<&str>,
    table: &str,
    current_columns: &[CachedColumn],
    changes: &[TableModification],
) -> Vec<String> {
    if changes.is_empty() {
        return Vec::new();
    }
    let fq = qualified(dialect, schema, table);

    // SQLite cannot ALTER COLUMN TYPE or toggle NOT NULL in place → emit table rebuild plan!
    let needs_sqlite_rebuild = dialect == DialectId::Sqlite
        && changes.iter().any(|c| {
            matches!(
                c,
                TableModification::AlterColumnType { .. } | TableModification::SetNullable { .. }
            )
        });
    if needs_sqlite_rebuild {
        return plan_sqlite_rebuild(table, current_columns, changes);
    }

    let mut stmts = Vec::new();
    for ch in changes {
        match ch {
            TableModification::AddColumn {
                name,
                data_type,
                nullable,
                default_expr,
            } => {
                let mut s = format!(
                    "ALTER TABLE {fq} ADD COLUMN {} {data_type}",
                    quote_ident(dialect, name)
                );
                if !nullable {
                    s.push_str(" NOT NULL");
                }
                if let Some(def) = default_expr.as_deref().filter(|d| !d.trim().is_empty()) {
                    s.push_str(&format!(" DEFAULT {def}"));
                }
                s.push(';');
                stmts.push(s);
            }
            TableModification::DropColumn { name } => {
                stmts.push(format!(
                    "ALTER TABLE {fq} DROP COLUMN {};",
                    quote_ident(dialect, name)
                ));
            }
            TableModification::RenameColumn { old_name, new_name } => {
                stmts.push(format!(
                    "ALTER TABLE {fq} RENAME COLUMN {} TO {};",
                    quote_ident(dialect, old_name),
                    quote_ident(dialect, new_name)
                ));
            }
            TableModification::AlterColumnType { name, new_type } => {
                let qcol = quote_ident(dialect, name);
                match dialect {
                    DialectId::MySql | DialectId::MariaDb => {
                        stmts.push(format!("ALTER TABLE {fq} MODIFY COLUMN {qcol} {new_type};"));
                    }
                    _ => {
                        stmts.push(format!(
                            "ALTER TABLE {fq} ALTER COLUMN {qcol} TYPE {new_type};"
                        ));
                    }
                }
            }
            TableModification::SetNullable { name, nullable } => {
                let qcol = quote_ident(dialect, name);
                let null_kw = if *nullable {
                    "DROP NOT NULL"
                } else {
                    "SET NOT NULL"
                };
                stmts.push(format!("ALTER TABLE {fq} ALTER COLUMN {qcol} {null_kw};"));
            }
            TableModification::AddIndex {
                name,
                columns,
                unique,
            } => {
                let uniq = if *unique { "UNIQUE " } else { "" };
                let cols = columns
                    .iter()
                    .map(|c| quote_ident(dialect, c))
                    .collect::<Vec<_>>()
                    .join(", ");
                stmts.push(format!(
                    "CREATE {uniq}INDEX {} ON {fq} ({cols});",
                    quote_ident(dialect, name)
                ));
            }
            TableModification::DropIndex { name } => {
                let qi = quote_ident(dialect, name);
                if matches!(dialect, DialectId::MySql | DialectId::MariaDb) {
                    stmts.push(format!("DROP INDEX {qi} ON {fq};"));
                } else {
                    stmts.push(format!("DROP INDEX {qi};"));
                }
            }
            TableModification::SetTableComment { comment } => {
                let esc = comment.replace('\'', "''");
                match dialect {
                    DialectId::MySql | DialectId::MariaDb => {
                        stmts.push(format!("ALTER TABLE {fq} COMMENT = '{esc}';"));
                    }
                    DialectId::Sqlite => {
                        stmts.push(format!("-- SQLite table comment: {comment}"));
                    }
                    _ => {
                        stmts.push(format!("COMMENT ON TABLE {fq} IS '{esc}';"));
                    }
                }
            }
        }
    }
    stmts
}

fn plan_sqlite_rebuild(
    table: &str,
    current_columns: &[CachedColumn],
    changes: &[TableModification],
) -> Vec<String> {
    let mut cols: Vec<CachedColumn> = current_columns.to_vec();
    let mut copy_exprs: Vec<(String, String)> = cols
        .iter()
        .map(|c| (c.name.clone(), c.name.clone()))
        .collect();

    for ch in changes {
        match ch {
            TableModification::AddColumn {
                name,
                data_type,
                nullable,
                default_expr,
            } => {
                cols.push(CachedColumn {
                    ordinal: cols.len() as u32,
                    name: name.clone(),
                    data_type: data_type.clone(),
                    nullable: *nullable,
                    primary_key: false,
                    default_expr: default_expr.clone(),
                    is_generated: false,
                    comment: None,
                });
            }
            TableModification::DropColumn { name } => {
                cols.retain(|c| !c.name.eq_ignore_ascii_case(name));
                copy_exprs.retain(|(dst, _)| !dst.eq_ignore_ascii_case(name));
            }
            TableModification::RenameColumn { old_name, new_name } => {
                if let Some(c) = cols
                    .iter_mut()
                    .find(|c| c.name.eq_ignore_ascii_case(old_name))
                {
                    c.name = new_name.clone();
                }
                if let Some((dst, _)) = copy_exprs
                    .iter_mut()
                    .find(|(d, _)| d.eq_ignore_ascii_case(old_name))
                {
                    *dst = new_name.clone();
                }
            }
            TableModification::AlterColumnType { name, new_type } => {
                if let Some(c) = cols.iter_mut().find(|c| c.name.eq_ignore_ascii_case(name)) {
                    c.data_type = new_type.clone();
                }
            }
            TableModification::SetNullable { name, nullable } => {
                if let Some(c) = cols.iter_mut().find(|c| c.name.eq_ignore_ascii_case(name)) {
                    c.nullable = *nullable;
                }
            }
            _ => {}
        }
    }

    let tmp_name = format!("__rudmes_rebuild_{table}");
    let q_orig = quote_ident(DialectId::Sqlite, table);
    let q_tmp = quote_ident(DialectId::Sqlite, &tmp_name);
    let defs: Vec<String> = cols
        .iter()
        .map(|c| {
            let mut s = format!(
                "    {} {}",
                quote_ident(DialectId::Sqlite, &c.name),
                c.data_type
            );
            if c.primary_key {
                s.push_str(" PRIMARY KEY");
            }
            if !c.nullable {
                s.push_str(" NOT NULL");
            }
            if let Some(def) = &c.default_expr {
                s.push_str(&format!(" DEFAULT {def}"));
            }
            s
        })
        .collect();
    let dst_cols = copy_exprs
        .iter()
        .map(|(d, _)| quote_ident(DialectId::Sqlite, d))
        .collect::<Vec<_>>()
        .join(", ");
    let src_cols = copy_exprs
        .iter()
        .map(|(_, s)| quote_ident(DialectId::Sqlite, s))
        .collect::<Vec<_>>()
        .join(", ");

    vec![
        "PRAGMA foreign_keys = OFF;".to_string(),
        "BEGIN TRANSACTION;".to_string(),
        format!("CREATE TABLE {q_tmp} (\n{}\n);", defs.join(",\n")),
        format!("INSERT INTO {q_tmp} ({dst_cols}) SELECT {src_cols} FROM {q_orig};"),
        format!("DROP TABLE {q_orig};"),
        format!("ALTER TABLE {q_tmp} RENAME TO {q_orig};"),
        "COMMIT;".to_string(),
        "PRAGMA foreign_keys = ON;".to_string(),
    ]
}

/// Generates a role/user GRANT or REVOKE script (`Modify Grants`, `P5-10`).
#[must_use]
pub fn plan_grant_statement(
    dialect: DialectId,
    schema: Option<&str>,
    table: &str,
    role: &str,
    privileges: &[&str],
    revoke: bool,
) -> String {
    let fq = qualified(dialect, schema, table);
    let priv_list = privileges.join(", ");
    let qr = quote_ident(dialect, role);
    if revoke {
        format!("REVOKE {priv_list} ON {fq} FROM {qr};")
    } else {
        format!("GRANT {priv_list} ON {fq} TO {qr};")
    }
}

fn qualified(dialect: DialectId, schema: Option<&str>, table: &str) -> String {
    let t = quote_ident(dialect, table);
    match schema.map(str::trim) {
        Some(s) if !s.is_empty() && !(dialect == DialectId::Sqlite && s == "main") => {
            format!("{}.{t}", quote_ident(dialect, s))
        }
        _ => t,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emits_sqlite_table_rebuild_when_altering_column_type() {
        let cols = vec![
            CachedColumn {
                ordinal: 0,
                name: "id".into(),
                data_type: "INTEGER".into(),
                nullable: false,
                primary_key: true,
                default_expr: None,
                is_generated: false,
                comment: None,
            },
            CachedColumn {
                ordinal: 1,
                name: "age".into(),
                data_type: "TEXT".into(),
                nullable: true,
                primary_key: false,
                default_expr: None,
                is_generated: false,
                comment: None,
            },
        ];
        let plan = plan_alter_table(
            DialectId::Sqlite,
            Some("main"),
            "users",
            &cols,
            &[TableModification::AlterColumnType {
                name: "age".into(),
                new_type: "INTEGER".into(),
            }],
        );
        assert!(plan.iter().any(|s| s.contains("PRAGMA foreign_keys = OFF")));
        assert!(
            plan.iter()
                .any(|s| s.contains("CREATE TABLE \"__rudmes_rebuild_users\""))
        );
        assert!(plan.iter().any(|s| s.contains("RENAME TO \"users\"")));
    }
}
