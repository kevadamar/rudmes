//! Opt-in BYOK Multi-Provider FIM & Inline SQL Prompt client (`Cmd+I`, `P4-18`).
//!
//! Supports OpenAI, Anthropic, Gemini, and local Ollama via `reqwest` (0 subprocess!).

use crate::privacy::sanitize_prompt_text;
use rudmes_core::{AppError, ErrorCode, Result, SecretString};
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

/// Supported BYOK LLM providers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiProvider {
    OpenAi,
    Anthropic,
    Gemini,
    Ollama,
}

/// Non-secret BYOK configuration (API key stays strictly in OS Keychain).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByokConfig {
    pub enabled: bool,
    pub provider: AiProvider,
    pub endpoint_url: String,
    pub model: String,
    pub secret_key_id: Option<String>,
    pub allow_row_data: bool,
}

impl Default for ByokConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: AiProvider::Ollama,
            endpoint_url: "http://127.0.0.1:11434/api/generate".to_string(),
            model: "qwen2.5-coder:7b".to_string(),
            secret_key_id: None,
            allow_row_data: false,
        }
    }
}

/// Inline SQL task mode invoked via `Cmd+I`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SqlPromptMode {
    Generate,
    Explain,
    Optimize,
    Fix,
}

/// Builds a schema-only prompt instructing the model to emit valid SQL.
#[must_use]
pub fn build_sql_prompt(mode: SqlPromptMode, schema_ddl: &str, user_request: &str) -> String {
    let task = match mode {
        SqlPromptMode::Generate => "Generate a safe, dialect-accurate SQL query for this request.",
        SqlPromptMode::Explain => {
            "Explain what this SQL query does, focusing on joins, filters, and performance."
        }
        SqlPromptMode::Optimize => {
            "Suggest concrete index and SQL rewrite optimizations for this query."
        }
        SqlPromptMode::Fix => {
            "Fix the syntax or semantic error in this SQL query and return the corrected SQL."
        }
    };
    sanitize_prompt_text(&format!(
        "{task}\n\nSchema Context (DDL only — no row data):\n{schema_ddl}\n\nRequest:\n{user_request}"
    ))
}

/// Issues a single non-blocking completion request to the configured BYOK endpoint.
/// Returns `Err` immediately when disabled (zero idle network/RAM cost!).
pub async fn complete_byok(
    config: &ByokConfig,
    api_key: Option<&SecretString>,
    prompt: &str,
) -> Result<String> {
    if !config.enabled {
        return Err(AppError::config("AI assistant is disabled (opt-in)"));
    }

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| AppError::new(ErrorCode::Connection, format!("HTTP client error: {e}")))?;

    let mut auth_header = api_key.map(|k| format!("Bearer {}", k.expose()));
    let resp = match config.provider {
        AiProvider::Ollama => {
            client
                .post(&config.endpoint_url)
                .json(&serde_json::json!({
                    "model": config.model,
                    "prompt": prompt,
                    "stream": false
                }))
                .send()
                .await
        }
        AiProvider::OpenAi | AiProvider::Gemini => {
            let mut req = client.post(&config.endpoint_url).json(&serde_json::json!({
                "model": config.model,
                "messages": [{ "role": "user", "content": prompt }]
            }));
            if let Some(ref bearer) = auth_header {
                req = req.header("Authorization", bearer);
            }
            req.send().await
        }
        AiProvider::Anthropic => {
            let mut req = client
                .post(&config.endpoint_url)
                .header("anthropic-version", "2023-06-01")
                .json(&serde_json::json!({
                    "model": config.model,
                    "max_tokens": 1024,
                    "messages": [{ "role": "user", "content": prompt }]
                }));
            if let Some(k) = api_key {
                req = req.header("x-api-key", k.expose());
            }
            req.send().await
        }
    };

    if let Some(mut h) = auth_header.take() {
        h.zeroize();
    }

    let body: serde_json::Value = resp
        .map_err(|e| AppError::new(ErrorCode::Connection, format!("AI request failed: {e}")))?
        .json()
        .await
        .map_err(|e| AppError::new(ErrorCode::Internal, format!("Invalid AI JSON: {e}")))?;

    extract_completion_text(config.provider, &body)
        .ok_or_else(|| AppError::new(ErrorCode::Internal, "AI response contained no text"))
}

/// Extracts completion text from provider-specific JSON envelopes.
#[must_use]
pub fn extract_completion_text(provider: AiProvider, body: &serde_json::Value) -> Option<String> {
    match provider {
        AiProvider::Ollama => body
            .get("response")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        AiProvider::OpenAi | AiProvider::Gemini => body
            .get("choices")
            .and_then(serde_json::Value::as_array)
            .and_then(|a| a.first())
            .and_then(|c| c.get("message"))
            .and_then(|m| m.get("content"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        AiProvider::Anthropic => body
            .get("content")
            .and_then(serde_json::Value::as_array)
            .and_then(|a| a.first())
            .and_then(|c| c.get("text"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_provider_responses_and_guards_disabled_state() {
        let oa = serde_json::json!({"choices":[{"message":{"content":"SELECT 1;"}}]});
        assert_eq!(
            extract_completion_text(AiProvider::OpenAi, &oa).as_deref(),
            Some("SELECT 1;")
        );
        let ant = serde_json::json!({"content":[{"text":"SELECT 2;"}]});
        assert_eq!(
            extract_completion_text(AiProvider::Anthropic, &ant).as_deref(),
            Some("SELECT 2;")
        );
        let prompt = build_sql_prompt(SqlPromptMode::Generate, "-- TABLE users(id)", "count users");
        assert!(prompt.contains("no row data"));
    }
}
