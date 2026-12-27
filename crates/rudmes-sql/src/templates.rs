//! 14 Built-in SQL Live Templates + custom user snippet lookup (`P4-12`).

use serde::{Deserialize, Serialize};

/// One expandable SQL live template (e.g., `sel` → `SELECT * FROM <table>;`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveTemplate {
    pub trigger: String,
    pub description: String,
    pub body: String,
}

/// Returns the 14 built-in DataGrip-equivalent SQL live templates.
#[must_use]
pub fn builtin_templates() -> Vec<LiveTemplate> {
    vec![
        tpl("sel", "Select all rows", "SELECT *\nFROM ${table};"),
        tpl(
            "selw",
            "Select with WHERE",
            "SELECT *\nFROM ${table}\nWHERE ${cond};",
        ),
        tpl("selc", "Select count", "SELECT COUNT(*)\nFROM ${table};"),
        tpl("lim", "Limit clause", "LIMIT ${100} OFFSET ${0}"),
        tpl(
            "top",
            "Select top N (T-SQL)",
            "SELECT TOP (${100}) *\nFROM ${table};",
        ),
        tpl(
            "ins",
            "Insert row",
            "INSERT INTO ${table} (${cols})\nVALUES (${vals});",
        ),
        tpl(
            "upd",
            "Update with WHERE",
            "UPDATE ${table}\nSET ${col} = ${val}\nWHERE ${cond};",
        ),
        tpl(
            "del",
            "Delete with WHERE",
            "DELETE FROM ${table}\nWHERE ${cond};",
        ),
        tpl(
            "tab",
            "Create table",
            "CREATE TABLE ${table} (\n    id BIGINT PRIMARY KEY,\n    created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP\n);",
        ),
        tpl(
            "view",
            "Create view",
            "CREATE VIEW ${view_name} AS\nSELECT *\nFROM ${table};",
        ),
        tpl(
            "col",
            "Add column",
            "ALTER TABLE ${table}\nADD COLUMN ${col_name} ${type};",
        ),
        tpl(
            "joinab",
            "Inner join two tables",
            "SELECT *\nFROM ${a} a\nJOIN ${b} b ON b.${fk} = a.${pk};",
        ),
        tpl(
            "cte",
            "Common Table Expression",
            "WITH ${cte_name} AS (\n    SELECT *\n    FROM ${table}\n)\nSELECT *\nFROM ${cte_name};",
        ),
        tpl(
            "idx",
            "Create index",
            "CREATE INDEX idx_${table}_${col}\nON ${table} (${col});",
        ),
    ]
}

/// Resolves a trigger prefix against built-in and custom user templates.
#[must_use]
pub fn expand_template(trigger: &str, custom: &[LiveTemplate]) -> Option<LiveTemplate> {
    custom
        .iter()
        .find(|t| t.trigger.eq_ignore_ascii_case(trigger))
        .cloned()
        .or_else(|| {
            builtin_templates()
                .into_iter()
                .find(|t| t.trigger.eq_ignore_ascii_case(trigger))
        })
}

fn tpl(trigger: &str, description: &str, body: &str) -> LiveTemplate {
    LiveTemplate {
        trigger: trigger.to_string(),
        description: description.to_string(),
        body: body.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exposes_14_builtin_templates_and_custom_override() {
        assert_eq!(builtin_templates().len(), 14);
        assert!(expand_template("selw", &[]).is_some());
        let custom = vec![tpl("sel", "Custom sel", "SELECT id FROM users;")];
        assert_eq!(
            expand_template("sel", &custom).unwrap().body,
            "SELECT id FROM users;"
        );
    }
}
