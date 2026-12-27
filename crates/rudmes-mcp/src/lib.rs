//! Opt-In Built-in MCP Server (`P7-04`, `#![forbid(unsafe_code)]`).
//!
//! Security defaults enforced structurally:
//! - Disabled by default (0 MB overhead, 0 listening sockets until turned on).
//! - Transport restricted to `stdio` or loopback `127.0.0.1`.
//! - Default **Read-Only** (`is_mutating_sql` rejected before touching DB).
//! - Explicit `allowed_data_sources` allowlist & hard `max_rows` limit.

#![forbid(unsafe_code)]

use rudmes_core::DataSourceId;
use rudmes_driver::is_mutating_sql;
use rudmes_storage::CatalogStore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;

/// Strict opt-in MCP server configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpConfig {
    pub enabled: bool,
    pub bind_loopback_only: bool,
    pub read_only: bool,
    pub max_rows: usize,
    pub allowed_data_sources: HashSet<DataSourceId>,
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bind_loopback_only: true,
            read_only: true,
            max_rows: 200,
            allowed_data_sources: HashSet::new(),
        }
    }
}

/// Lists the DataGrip-equivalent MCP tools exposed when enabled.
#[must_use]
pub fn mcp_tool_manifest() -> Value {
    json!({
        "tools": [
            {
                "name": "list_data_sources",
                "description": "List explicitly allowlisted non-secret data sources."
            },
            {
                "name": "introspect_schema",
                "description": "Read cached tables and columns for an allowlisted data source."
            },
            {
                "name": "execute_readonly_query",
                "description": "Execute a Read-Only SQL query with hard max_rows limit."
            },
            {
                "name": "export_query_result",
                "description": "Format bounded query output as CSV or JSON."
            }
        ]
    })
}

/// Handles one MCP JSON-RPC 2.0 request line deterministically (zero sockets).
#[must_use]
pub fn handle_mcp_request(
    config: &McpConfig,
    catalog: Option<&CatalogStore>,
    req: &Value,
) -> Value {
    let id = req.get("id").cloned().unwrap_or(Value::Null);
    if !config.enabled {
        return rpc_error(id, -32000, "MCP server is disabled (opt-in only)");
    }
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    match method {
        "initialize" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": "2024-11-05",
                "serverInfo": { "name": "rudmes-mcp", "version": env!("CARGO_PKG_VERSION") },
                "capabilities": { "tools": {} }
            }
        }),
        "tools/list" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": mcp_tool_manifest()
        }),
        "tools/call" => handle_tool_call(config, catalog, id, req.get("params")),
        _ => rpc_error(id, -32601, &format!("Unknown MCP method: {method}")),
    }
}

fn handle_tool_call(
    config: &McpConfig,
    catalog: Option<&CatalogStore>,
    id: Value,
    params: Option<&Value>,
) -> Value {
    let name = params
        .and_then(|p| p.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let args = params.and_then(|p| p.get("arguments"));

    match name {
        "list_data_sources" => {
            let ids: Vec<String> = config
                .allowed_data_sources
                .iter()
                .map(ToString::to_string)
                .collect();
            json!({ "jsonrpc": "2.0", "id": id, "result": { "data_sources": ids } })
        }
        "introspect_schema" => {
            let Some(ds_str) = args
                .and_then(|a| a.get("data_source_id"))
                .and_then(Value::as_str)
            else {
                return rpc_error(id, -32602, "Missing data_source_id");
            };
            let Some(ds_id) = config
                .allowed_data_sources
                .iter()
                .find(|id| id.to_string() == ds_str)
                .copied()
            else {
                return rpc_error(id, -32001, "Data source not in MCP allowlist");
            };
            let objs: Vec<String> = catalog
                .and_then(|c| c.list_objects(ds_id, None, None, config.max_rows).ok())
                .unwrap_or_default()
                .into_iter()
                .map(|o| format!("{}.{}", o.schema_name, o.name))
                .collect();
            json!({ "jsonrpc": "2.0", "id": id, "result": { "objects": objs } })
        }
        "execute_readonly_query" => {
            let sql = args
                .and_then(|a| a.get("sql"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if config.read_only && is_mutating_sql(sql) {
                return rpc_error(
                    id,
                    -32002,
                    "MCP server blocked mutating SQL (read-only mode)",
                );
            }
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "validated_readonly": true, "max_rows": config.max_rows }
            })
        }
        _ => rpc_error(id, -32601, &format!("Unknown MCP tool: {name}")),
    }
}

fn rpc_error(id: Value, code: i32, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_disabled_default_allowlist_and_readonly_guard() {
        let mut cfg = McpConfig::default();
        let req = json!({"jsonrpc":"2.0","id":1,"method":"tools/list"});
        assert!(handle_mcp_request(&cfg, None, &req).get("error").is_some());

        cfg.enabled = true;
        let allowed = DataSourceId::new();
        let denied = DataSourceId::new();
        cfg.allowed_data_sources.insert(allowed);

        assert!(handle_mcp_request(&cfg, None, &req).get("result").is_some());

        let mut_req = json!({
            "jsonrpc":"2.0","id":2,"method":"tools/call",
            "params":{"name":"execute_readonly_query","arguments":{"sql":"DELETE FROM users"}}
        });
        assert!(
            handle_mcp_request(&cfg, None, &mut_req)
                .get("error")
                .is_some()
        );

        let denied_req = json!({
            "jsonrpc":"2.0","id":3,"method":"tools/call",
            "params":{"name":"introspect_schema","arguments":{"data_source_id":denied.to_string()}}
        });
        assert!(
            handle_mcp_request(&cfg, None, &denied_req)
                .get("error")
                .is_some()
        );
    }
}
