//! One-Click DataGrip `dataSources.xml` Migration Importer (`P7-03`).
//!
//! Extracts ONLY non-secret connection metadata (name, JDBC URL, host/port/db,
//! read-only flag, remarks). Passwords are **never** imported — users enter them
//! cleanly into macOS Keychain via `rudmes-crypto`.

use rudmes_core::{DataSourceConfig, EnvironmentTag};
use rudmes_driver::parse_connection_url;

/// Summary of one DataGrip import run.
#[derive(Debug, Clone)]
pub struct DataGripImportReport {
    pub imported: Vec<DataSourceConfig>,
    pub skipped: Vec<String>,
}

/// Parses a JetBrains DataGrip `dataSources.xml` file content into non-secret [`DataSourceConfig`]s.
#[must_use]
pub fn import_datagrip_xml(xml: &str) -> DataGripImportReport {
    let mut imported = Vec::new();
    let mut skipped = Vec::new();
    let mut rest = xml;

    while let Some(start) = rest.find("<data-source") {
        let after = &rest[start..];
        let Some(end) = after.find("</data-source>") else {
            break;
        };
        let block = &after[..end];
        rest = &after[end + "</data-source>".len()..];

        let name = extract_attr(block, "name").unwrap_or_else(|| "Imported DataSource".into());
        let jdbc_url = extract_tag_text(block, "jdbc-url");
        let Some(raw_url) = jdbc_url else {
            skipped.push(format!("{name}: missing <jdbc-url>"));
            continue;
        };

        let Ok((mut cfg, _ignored_secret)) = parse_connection_url(raw_url.trim()) else {
            skipped.push(format!("{name}: unsupported JDBC URL '{raw_url}'"));
            continue;
        };
        cfg.name = name;
        if extract_tag_text(block, "read-only").as_deref() == Some("true") {
            cfg.read_only = true;
        }
        let lower_name = cfg.name.to_ascii_lowercase();
        if lower_name.contains("prod") {
            cfg.env_tag = EnvironmentTag::Production;
        } else if lower_name.contains("stag") {
            cfg.env_tag = EnvironmentTag::Staging;
        } else {
            cfg.env_tag = EnvironmentTag::Development;
        }
        if let Some(group) = extract_attr(block, "group")
            && !group.is_empty()
        {
            cfg.folder = Some(group);
        }
        imported.push(cfg);
    }

    DataGripImportReport { imported, skipped }
}

fn extract_attr(block: &str, attr: &str) -> Option<String> {
    let header_end = block.find('>')?;
    let header = &block[..header_end];
    let needle = format!("{attr}=\"");
    let pos = header.find(&needle)?;
    let val_start = pos + needle.len();
    let val_end = header[val_start..].find('"')?;
    Some(unescape_xml(&header[val_start..val_start + val_end]))
}

fn extract_tag_text(block: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = block.find(&open)? + open.len();
    let end = block[start..].find(&close)?;
    Some(unescape_xml(block[start..start + end].trim()))
}

fn unescape_xml(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

#[cfg(test)]
mod tests {
    use super::*;
    use rudmes_core::DialectId;

    #[test]
    fn imports_datagrip_xml_without_secrets() {
        let xml = r#"
<project>
  <component name="DataSourceManagerImpl">
    <data-source source="LOCAL" name="Prod Orders" uuid="123" group="Work">
      <driver-ref>postgresql</driver-ref>
      <jdbc-url>jdbc:postgresql://db.example.com:5432/orders</jdbc-url>
      <read-only>true</read-only>
    </data-source>
    <data-source source="LOCAL" name="Local MySQL" uuid="456">
      <jdbc-url>jdbc:mysql://127.0.0.1:3306/app</jdbc-url>
    </data-source>
  </component>
</project>
"#;
        let report = import_datagrip_xml(xml);
        assert_eq!(report.imported.len(), 2);
        assert!(report.skipped.is_empty());
        assert_eq!(report.imported[0].dialect, DialectId::PostgreSql);
        assert_eq!(report.imported[0].env_tag, EnvironmentTag::Production);
        assert!(report.imported[0].read_only);
        assert_eq!(report.imported[0].folder.as_deref(), Some("Work"));
        assert!(report.imported[0].secret_key_id.is_none());
        assert_eq!(report.imported[1].dialect, DialectId::MySql);
    }
}
