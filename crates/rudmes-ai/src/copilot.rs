//! Lazy GitHub Copilot LSP client & idle auto-shutdown reaper (`P4-17`).
//!
//! Spawns `copilot-language-server --stdio` **only** when explicitly enabled
//! (direct `Command::args` — never via `sh -c`), speaks `Content-Length`
//! JSON-RPC frames over stdin/stdout, parses OAuth Device Flow challenges and
//! `textDocument/inlineCompletion` items, and terminates cleanly after
//! `idle_timeout_secs` (default 15 min) so idle RAM stays strictly < 60 MB!

use lsp_types::{Position, Uri};
use parking_lot::Mutex;
use rudmes_core::{AppError, ErrorCode, Result};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Runtime lifecycle of the optional Copilot language server subprocess.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopilotState {
    Disabled,
    Stopped,
    Starting,
    Running,
}

/// Non-secret Copilot LSP configuration (OAuth token lives in OS Keychain).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopilotConfig {
    pub enabled: bool,
    pub binary_path: String,
    pub idle_timeout_secs: u64,
    pub secret_key_id: Option<String>,
}

impl Default for CopilotConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            binary_path: "copilot-language-server".to_string(),
            idle_timeout_secs: 900,
            secret_key_id: None,
        }
    }
}

/// OAuth Device Flow challenge returned before the user approves in browser.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceFlowPrompt {
    pub user_code: String,
    pub verification_uri: String,
    pub expires_in_secs: u64,
}

/// Manages lazy startup, stdio JSON-RPC framing, and idle shutdown of Copilot LSP.
#[derive(Clone)]
pub struct CopilotManager {
    inner: Arc<Mutex<CopilotInner>>,
}

struct CopilotInner {
    config: CopilotConfig,
    state: CopilotState,
    last_activity: Option<Instant>,
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    stdout: Option<BufReader<ChildStdout>>,
    next_id: u64,
}

impl Drop for CopilotInner {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl std::fmt::Debug for CopilotManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let g = self.inner.lock();
        f.debug_struct("CopilotManager")
            .field("enabled", &g.config.enabled)
            .field("state", &g.state)
            .finish()
    }
}

impl CopilotManager {
    #[must_use]
    pub fn new(config: CopilotConfig) -> Self {
        let state = if config.enabled {
            CopilotState::Stopped
        } else {
            CopilotState::Disabled
        };
        Self {
            inner: Arc::new(Mutex::new(CopilotInner {
                config,
                state,
                last_activity: None,
                child: None,
                stdin: None,
                stdout: None,
                next_id: 1,
            })),
        }
    }

    #[must_use]
    pub fn state(&self) -> CopilotState {
        self.inner.lock().state
    }

    /// Marks editor activity (used to reset the idle auto-shutdown timer).
    pub fn record_activity(&self) {
        let mut g = self.inner.lock();
        if g.config.enabled {
            g.last_activity = Some(Instant::now());
        }
    }

    /// Lazily spawns `copilot-language-server --stdio` if enabled and stopped.
    pub fn ensure_started(&self) -> Result<()> {
        let mut g = self.inner.lock();
        if !g.config.enabled {
            return Err(AppError::config("GitHub Copilot integration is disabled"));
        }
        if g.state == CopilotState::Running && g.child.is_some() {
            g.last_activity = Some(Instant::now());
            return Ok(());
        }
        g.state = CopilotState::Starting;
        let binary = g.config.binary_path.clone();
        let mut child = Command::new(&binary)
            .arg("--stdio")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| {
                g.state = CopilotState::Stopped;
                AppError::new(
                    ErrorCode::Connection,
                    format!("Failed to start Copilot LSP '{binary}': {e}"),
                )
                .with_remediation(
                    "Install `copilot-language-server` or disable Copilot in Settings.",
                )
            })?;
        let mut stdin = child.stdin.take().ok_or_else(|| {
            let _ = child.kill();
            let _ = child.wait();
            g.state = CopilotState::Stopped;
            AppError::new(ErrorCode::Internal, "Copilot LSP stdin pipe unavailable")
        })?;
        let stdout = child.stdout.take().ok_or_else(|| {
            let _ = child.kill();
            let _ = child.wait();
            g.state = CopilotState::Stopped;
            AppError::new(ErrorCode::Internal, "Copilot LSP stdout pipe unavailable")
        })?;

        let init_id = g.next_id;
        g.next_id += 1;
        let init_frame = Self::build_initialize_frame(init_id);
        if let Err(e) = stdin
            .write_all(init_frame.as_bytes())
            .and_then(|_| stdin.flush())
        {
            let _ = child.kill();
            let _ = child.wait();
            g.state = CopilotState::Stopped;
            return Err(AppError::new(
                ErrorCode::Connection,
                format!("Failed writing LSP initialize frame: {e}"),
            ));
        }

        g.child = Some(child);
        g.stdin = Some(stdin);
        g.stdout = Some(BufReader::new(stdout));
        g.state = CopilotState::Running;
        g.last_activity = Some(Instant::now());
        Ok(())
    }

    /// Sends one LSP JSON-RPC request frame and reads the matching framed response body.
    pub fn send_and_receive(&self, frame: &str) -> Result<serde_json::Value> {
        let mut g = self.inner.lock();
        let Some(stdin) = g.stdin.as_mut() else {
            return Err(AppError::new(
                ErrorCode::Connection,
                "Copilot LSP session is not running",
            ));
        };
        stdin
            .write_all(frame.as_bytes())
            .and_then(|_| stdin.flush())
            .map_err(|e| AppError::new(ErrorCode::Connection, format!("LSP write failed: {e}")))?;
        let Some(stdout) = g.stdout.as_mut() else {
            return Err(AppError::new(
                ErrorCode::Connection,
                "Copilot LSP stdout unavailable",
            ));
        };
        let body = read_lsp_frame(stdout)?;
        g.last_activity = Some(Instant::now());
        serde_json::from_str(&body)
            .map_err(|e| AppError::new(ErrorCode::Internal, format!("Invalid LSP JSON: {e}")))
    }

    /// Terminates the subprocess cleanly (0 zombie processes).
    pub fn shutdown(&self) {
        let mut g = self.inner.lock();
        g.stdin.take();
        g.stdout.take();
        if let Some(mut child) = g.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        g.last_activity = None;
        if g.config.enabled {
            g.state = CopilotState::Stopped;
        }
    }

    /// Returns `true` and terminates subprocess if idle timeout elapsed.
    pub fn reap_if_idle(&self, now: Instant) -> bool {
        let should_stop = {
            let g = self.inner.lock();
            if g.state != CopilotState::Running {
                return false;
            }
            let timeout = Duration::from_secs(g.config.idle_timeout_secs);
            g.last_activity
                .is_some_and(|last| now.duration_since(last) >= timeout)
        };
        if should_stop {
            self.shutdown();
            return true;
        }
        false
    }

    /// Encodes an LSP `initialize` JSON-RPC frame.
    #[must_use]
    pub fn build_initialize_frame(request_id: u64) -> String {
        encode_lsp_frame(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "method": "initialize",
            "params": {
                "processId": std::process::id(),
                "capabilities": {},
                "clientInfo": { "name": "rudmes", "version": env!("CARGO_PKG_VERSION") }
            }
        }))
    }

    /// Encodes a Copilot OAuth Device Flow `signInInitiate` frame.
    #[must_use]
    pub fn build_sign_in_initiate_frame(request_id: u64) -> String {
        encode_lsp_frame(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "method": "signInInitiate",
            "params": {}
        }))
    }

    /// Encodes one LSP `textDocument/inlineCompletion` JSON-RPC message frame.
    #[must_use]
    pub fn build_inline_completion_frame(
        request_id: u64,
        doc_uri: &Uri,
        position: Position,
    ) -> String {
        encode_lsp_frame(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "method": "textDocument/inlineCompletion",
            "params": {
                "textDocument": { "uri": doc_uri.as_str() },
                "position": position,
                "context": { "triggerKind": 1 }
            }
        }))
    }

    /// Parses an OAuth Device Flow challenge returned by `signInInitiate`.
    #[must_use]
    pub fn parse_device_flow_response(resp: &serde_json::Value) -> Option<DeviceFlowPrompt> {
        let result = resp.get("result")?;
        Some(DeviceFlowPrompt {
            user_code: result.get("userCode")?.as_str()?.to_string(),
            verification_uri: result.get("verificationUri")?.as_str()?.to_string(),
            expires_in_secs: result
                .get("expiresIn")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(900),
        })
    }

    /// Sends one `textDocument/inlineCompletion` request for `(uri_str, line, character)`.
    pub fn request_inline_completion(
        &self,
        uri_str: &str,
        line: u32,
        character: u32,
    ) -> Result<Option<String>> {
        self.ensure_started()?;
        let uri: Uri = uri_str
            .parse()
            .map_err(|e| AppError::config(format!("Invalid LSP document URI: {e}")))?;
        let req_id = {
            let mut g = self.inner.lock();
            let id = g.next_id;
            g.next_id += 1;
            id
        };
        let frame =
            Self::build_inline_completion_frame(req_id, &uri, Position::new(line, character));
        let resp = self.send_and_receive(&frame)?;
        Ok(Self::parse_inline_completion_response(&resp))
    }

    /// Extracts the first completion suggestion from `textDocument/inlineCompletion`.
    #[must_use]
    pub fn parse_inline_completion_response(resp: &serde_json::Value) -> Option<String> {
        let items = resp
            .get("result")
            .and_then(|r| r.get("items").or(Some(r)))
            .and_then(serde_json::Value::as_array)?;
        items
            .first()
            .and_then(|item| item.get("insertText"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
    }
}

/// Encodes a JSON value into an LSP `Content-Length` framed message.
#[must_use]
pub fn encode_lsp_frame(payload: &serde_json::Value) -> String {
    let body = payload.to_string();
    format!("Content-Length: {}\r\n\r\n{body}", body.len())
}

/// Reads a single `Content-Length` framed LSP JSON message body from `reader`.
pub fn read_lsp_frame<R: BufRead>(reader: &mut R) -> Result<String> {
    let mut content_length: Option<usize> = None;
    let mut line = String::new();
    loop {
        line.clear();
        let read = reader
            .read_line(&mut line)
            .map_err(|e| AppError::new(ErrorCode::Connection, format!("LSP read error: {e}")))?;
        if read == 0 {
            return Err(AppError::new(
                ErrorCode::Connection,
                "Copilot LSP stream closed unexpectedly",
            ));
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some(len_str) = trimmed.strip_prefix("Content-Length:") {
            content_length = len_str.trim().parse::<usize>().ok();
        }
    }
    let len = content_length.ok_or_else(|| {
        AppError::new(
            ErrorCode::Internal,
            "Missing Content-Length header in LSP frame",
        )
    })?;
    if len > 8 * 1024 * 1024 {
        return Err(AppError::new(
            ErrorCode::Internal,
            "LSP frame exceeded 8 MiB safety cap",
        ));
    }
    let mut buf = vec![0u8; len];
    reader
        .read_exact(&mut buf)
        .map_err(|e| AppError::new(ErrorCode::Connection, format!("LSP body read error: {e}")))?;
    String::from_utf8(buf).map_err(|e| {
        AppError::new(
            ErrorCode::Internal,
            format!("Invalid UTF-8 in LSP frame: {e}"),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_by_default_and_roundtrips_lsp_frames() {
        let mgr = CopilotManager::new(CopilotConfig::default());
        assert_eq!(mgr.state(), CopilotState::Disabled);
        assert!(mgr.ensure_started().is_err());

        let uri: Uri = "file:///tmp/console.sql".parse().unwrap();
        let frame = CopilotManager::build_inline_completion_frame(1, &uri, Position::new(0, 7));
        assert!(frame.starts_with("Content-Length: "));
        let mut cursor = BufReader::new(frame.as_bytes());
        let decoded = read_lsp_frame(&mut cursor).unwrap();
        assert!(decoded.contains("textDocument/inlineCompletion"));

        let flow = CopilotManager::parse_device_flow_response(&serde_json::json!({
            "result": {
                "userCode": "ABCD-1234",
                "verificationUri": "https://github.com/login/device",
                "expiresIn": 600
            }
        }));
        assert_eq!(
            flow.as_ref().map(|f| f.user_code.as_str()),
            Some("ABCD-1234")
        );

        let text = CopilotManager::parse_inline_completion_response(&serde_json::json!({
            "result": { "items": [{ "insertText": "FROM users WHERE active = true" }] }
        }));
        assert_eq!(text.as_deref(), Some("FROM users WHERE active = true"));
    }
}
