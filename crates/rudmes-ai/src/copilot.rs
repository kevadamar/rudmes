//! Lazy GitHub Copilot LSP client & idle auto-shutdown reaper (`P4-17`).
//!
//! Spawns `copilot-language-server --stdio` **only** when explicitly enabled
//! (direct `Command::args` — never via `sh -c`), speaks `Content-Length`
//! JSON-RPC frames over stdin/stdout, maintains live `didOpen` / `didChange`
//! document versions, supports OAuth Device Flow (`signInInitiate` /
//! `signInConfirm` / `checkStatus` / `signOut`), parses
//! `textDocument/inlineCompletion` items, and terminates cleanly after
//! `idle_timeout_secs` (default 15 min) so idle RAM stays strictly < 60 MB!

use lsp_types::{Position, Uri};
use parking_lot::Mutex;
use rudmes_core::{AppError, ErrorCode, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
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

impl CopilotState {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Disabled => "Disabled (0 MB)",
            Self::Stopped => "Idle / Stopped (0 MB)",
            Self::Starting => "Starting…",
            Self::Running => "Running",
        }
    }
}

/// Non-secret Copilot LSP configuration (OAuth token lives in OS Keychain / LSP store).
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

/// Current authentication state reported by `copilot-language-server`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CopilotAuthStatus {
    SignedIn { user: String },
    NotSignedIn,
    Error(String),
}

/// Result returned when initiating GitHub Copilot OAuth Device Flow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SignInInitiateOutcome {
    AlreadySignedIn { user: String },
    DeviceFlow(DeviceFlowPrompt),
}

/// Manages lazy startup, persistent stdio JSON-RPC framing, document sync,
/// OAuth Device Flow, and idle auto-shutdown of `copilot-language-server`.
#[derive(Clone)]
pub struct CopilotManager {
    inner: Arc<Mutex<CopilotInner>>,
}

struct CopilotInner {
    config: CopilotConfig,
    state: CopilotState,
    signed_in_user: Option<String>,
    last_activity: Option<Instant>,
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    stdout: Option<BufReader<ChildStdout>>,
    next_id: u64,
    open_docs: HashMap<String, i32>,
}

impl Drop for CopilotInner {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl CopilotInner {
    fn allocate_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    fn terminate_child(&mut self) {
        self.stdin.take();
        self.stdout.take();
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.open_docs.clear();
        self.last_activity = None;
        self.state = if self.config.enabled {
            CopilotState::Stopped
        } else {
            CopilotState::Disabled
        };
    }

    fn write_frame(&mut self, frame: &str) -> Result<()> {
        let Some(stdin) = self.stdin.as_mut() else {
            return Err(AppError::new(
                ErrorCode::Connection,
                "Copilot LSP session is not running",
            ));
        };
        if let Err(err) = stdin
            .write_all(frame.as_bytes())
            .and_then(|_| stdin.flush())
        {
            self.terminate_child();
            return Err(AppError::new(
                ErrorCode::Connection,
                format!("LSP write failed: {err}"),
            ));
        }
        self.last_activity = Some(Instant::now());
        Ok(())
    }

    /// Sends a JSON-RPC request and reads frames until the matching `req_id` arrives,
    /// skipping server notifications and acknowledging server-initiated requests.
    fn request_matching(&mut self, req_id: u64, frame: &str) -> Result<serde_json::Value> {
        self.write_frame(frame)?;

        // Bound skipped server notifications so a misbehaving server can never spin forever.
        // `@github/copilot-language-server` emits ~40+ status/policy/log notifications on warm-up.
        for _ in 0..512 {
            let body = {
                let Some(stdout) = self.stdout.as_mut() else {
                    return Err(AppError::new(
                        ErrorCode::Connection,
                        "Copilot LSP stdout unavailable",
                    ));
                };
                match read_lsp_frame(stdout) {
                    Ok(body) => body,
                    Err(err) => {
                        self.terminate_child();
                        return Err(err);
                    }
                }
            };
            self.last_activity = Some(Instant::now());
            let msg: serde_json::Value = serde_json::from_str(&body).map_err(|e| {
                AppError::new(ErrorCode::Internal, format!("Invalid LSP JSON: {e}"))
            })?;

            let has_method = msg.get("method").is_some();
            if let Some(id_val) = msg.get("id") {
                if has_method {
                    // Server-initiated request (e.g. `client/registerCapability`):
                    // reply cleanly with null result so the server never blocks.
                    let ack = encode_lsp_frame(&serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": id_val,
                        "result": null
                    }));
                    let _ = self.write_frame(&ack);
                    continue;
                }
                if id_val.as_u64() == Some(req_id) {
                    return Ok(msg);
                }
            }
            // Otherwise it's a server notification (`window/logMessage`, `$/progress`, etc.) — skip.
        }

        Err(AppError::new(
            ErrorCode::Connection,
            "Copilot LSP did not return a matching JSON-RPC response",
        ))
    }

    fn ensure_started_locked(&mut self) -> Result<()> {
        if !self.config.enabled {
            return Err(AppError::config("GitHub Copilot integration is disabled"));
        }
        if self.state == CopilotState::Running
            && let Some(child) = self.child.as_mut()
        {
            match child.try_wait() {
                Ok(None) => {
                    self.last_activity = Some(Instant::now());
                    return Ok(());
                }
                _ => {
                    // Child exited unexpectedly; clean up and restart lazily.
                    self.terminate_child();
                }
            }
        }

        self.state = CopilotState::Starting;
        let binary = self.config.binary_path.clone();
        let (resolved_bin, augmented_path) = resolve_copilot_binary(&binary);
        let mut cmd = Command::new(&resolved_bin);
        cmd.arg("--stdio")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if !augmented_path.is_empty() {
            cmd.env("PATH", &augmented_path);
        }
        let mut child = cmd.spawn().map_err(|e| {
            self.state = CopilotState::Stopped;
            if e.kind() == std::io::ErrorKind::NotFound {
                AppError::new(
                    ErrorCode::Connection,
                    format!(
                        "'{binary}' not found — install with: npm install -g @github/copilot-language-server"
                    ),
                )
                .with_remediation(
                    "Run `npm install -g @github/copilot-language-server` in Terminal or set the full binary path in Settings → AI & Copilot.",
                )
            } else {
                AppError::new(
                    ErrorCode::Connection,
                    format!("Failed to start Copilot LSP '{}': {e}", resolved_bin.display()),
                )
                .with_remediation(
                    "Ensure `node` and `@github/copilot-language-server` are installed and executable.",
                )
            }
        })?;

        let stdin = child.stdin.take().ok_or_else(|| {
            let _ = child.kill();
            let _ = child.wait();
            self.state = CopilotState::Stopped;
            AppError::new(ErrorCode::Internal, "Copilot LSP stdin pipe unavailable")
        })?;
        let stdout = child.stdout.take().ok_or_else(|| {
            let _ = child.kill();
            let _ = child.wait();
            self.state = CopilotState::Stopped;
            AppError::new(ErrorCode::Internal, "Copilot LSP stdout pipe unavailable")
        })?;

        self.child = Some(child);
        self.stdin = Some(stdin);
        self.stdout = Some(BufReader::new(stdout));
        self.open_docs.clear();

        // Complete the full LSP initialize → initialized handshake.
        let init_id = self.allocate_id();
        let init_frame = CopilotManager::build_initialize_frame(init_id);
        let init_resp = self.request_matching(init_id, &init_frame)?;
        if let Some(err) = init_resp.get("error") {
            self.terminate_child();
            return Err(AppError::new(
                ErrorCode::Connection,
                format!("Copilot LSP initialize error: {err}"),
            ));
        }

        let initialized = CopilotManager::build_initialized_notification();
        self.write_frame(&initialized)?;
        let did_cfg = encode_lsp_frame(&serde_json::json!({
            "jsonrpc": "2.0",
            "method": "workspace/didChangeConfiguration",
            "params": { "settings": {} }
        }));
        self.write_frame(&did_cfg)?;

        self.state = CopilotState::Running;
        self.last_activity = Some(Instant::now());
        Ok(())
    }

    fn sync_document_locked(&mut self, uri: &Uri, language_id: &str, text: &str) -> Result<()> {
        let key = uri.as_str().to_string();
        if let Some(ver) = self.open_docs.get_mut(&key) {
            *ver = ver.saturating_add(1);
            let next_ver = *ver;
            let frame = CopilotManager::build_did_change_notification(uri, next_ver, text);
            self.write_frame(&frame)
        } else {
            self.open_docs.insert(key, 1);
            let frame = CopilotManager::build_did_open_notification(uri, language_id, 1, text);
            self.write_frame(&frame)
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
                signed_in_user: None,
                last_activity: None,
                child: None,
                stdin: None,
                stdout: None,
                next_id: 1,
                open_docs: HashMap::new(),
            })),
        }
    }

    #[must_use]
    pub fn state(&self) -> CopilotState {
        self.inner.lock().state
    }

    /// Returns the last verified GitHub username from this session without spawning any subprocess.
    #[must_use]
    pub fn cached_signed_in_user(&self) -> Option<String> {
        self.inner.lock().signed_in_user.clone()
    }

    /// Updates live configuration (terminating subprocess cleanly if disabled or binary changed).
    pub fn reconfigure(&self, next: CopilotConfig) {
        let mut g = self.inner.lock();
        let binary_changed = g.config.binary_path != next.binary_path;
        let disabling = !next.enabled;
        g.config = next;
        if disabling || binary_changed {
            g.terminate_child();
        } else if g.state == CopilotState::Disabled {
            g.state = CopilotState::Stopped;
        }
    }

    /// Marks editor activity (used to reset the idle auto-shutdown timer).
    pub fn record_activity(&self) {
        let mut g = self.inner.lock();
        if g.config.enabled {
            g.last_activity = Some(Instant::now());
        }
    }

    /// Lazily spawns `copilot-language-server --stdio` and completes LSP handshake if needed.
    pub fn ensure_started(&self) -> Result<()> {
        self.inner.lock().ensure_started_locked()
    }

    /// Sends one LSP JSON-RPC request frame and reads the next framed response body.
    pub fn send_and_receive(&self, frame: &str) -> Result<serde_json::Value> {
        let mut g = self.inner.lock();
        g.write_frame(frame)?;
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
        self.inner.lock().terminate_child();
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

    /// Queries the live GitHub Copilot sign-in state via `checkStatus`.
    pub fn check_auth_status(&self) -> Result<CopilotAuthStatus> {
        let mut g = self.inner.lock();
        g.ensure_started_locked()?;
        let req_id = g.allocate_id();
        let frame = encode_lsp_frame(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": "checkStatus",
            "params": { "options": { "localChecksOnly": false } }
        }));
        let resp = g.request_matching(req_id, &frame)?;
        let status = Self::parse_auth_status_response(&resp);
        match &status {
            CopilotAuthStatus::SignedIn { user } => g.signed_in_user = Some(user.clone()),
            CopilotAuthStatus::NotSignedIn => g.signed_in_user = None,
            CopilotAuthStatus::Error(_) => {}
        }
        Ok(status)
    }

    /// Initiates GitHub OAuth Device Flow (`signInInitiate` / `signIn`).
    pub fn sign_in_initiate(&self) -> Result<SignInInitiateOutcome> {
        let mut g = self.inner.lock();
        g.ensure_started_locked()?;
        let req_id = g.allocate_id();
        let frame = Self::build_device_flow_init_frame(req_id);
        let resp = g.request_matching(req_id, &frame)?;

        // Some versions of `@github/copilot-language-server` use `signIn` instead of `signInInitiate`.
        let resp = if resp
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(serde_json::Value::as_i64)
            == Some(-32601)
        {
            let retry_id = g.allocate_id();
            let retry_frame = encode_lsp_frame(&serde_json::json!({
                "jsonrpc": "2.0",
                "id": retry_id,
                "method": "signIn",
                "params": {}
            }));
            g.request_matching(retry_id, &retry_frame)?
        } else {
            resp
        };

        if let Some(err) = resp.get("error") {
            return Err(AppError::new(
                ErrorCode::Connection,
                format!("Copilot sign-in failed: {err}"),
            ));
        }

        if let Some(flow) = Self::parse_device_flow_response(&resp) {
            return Ok(SignInInitiateOutcome::DeviceFlow(flow));
        }
        if let CopilotAuthStatus::SignedIn { user } = Self::parse_auth_status_response(&resp) {
            g.signed_in_user = Some(user.clone());
            return Ok(SignInInitiateOutcome::AlreadySignedIn { user });
        }

        Err(AppError::new(
            ErrorCode::Internal,
            format!("Unexpected Copilot sign-in response: {resp}"),
        ))
    }

    /// Confirms OAuth Device Flow completion after the user approves the code in browser.
    pub fn sign_in_confirm(&self, user_code: &str) -> Result<CopilotAuthStatus> {
        let mut g = self.inner.lock();
        g.ensure_started_locked()?;
        let req_id = g.allocate_id();
        let frame = encode_lsp_frame(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": "signInConfirm",
            "params": { "userCode": user_code }
        }));
        let resp = g.request_matching(req_id, &frame)?;
        if resp
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(serde_json::Value::as_i64)
            == Some(-32601)
        {
            // Newer servers auto-complete via `signIn` and expose status through `checkStatus`.
            drop(g);
            return self.check_auth_status();
        }
        let status = Self::parse_auth_status_response(&resp);
        if let CopilotAuthStatus::SignedIn { user } = &status {
            g.signed_in_user = Some(user.clone());
        }
        Ok(status)
    }

    /// Signs out the current GitHub Copilot session cleanly.
    pub fn sign_out(&self) -> Result<()> {
        let mut g = self.inner.lock();
        g.signed_in_user = None;
        if g.state != CopilotState::Running {
            return Ok(());
        }
        let req_id = g.allocate_id();
        let frame = encode_lsp_frame(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": "signOut",
            "params": {}
        }));
        let _ = g.request_matching(req_id, &frame)?;
        Ok(())
    }

    /// Syncs `sql` into the persistent Copilot LSP server via `didOpen` / `didChange`
    /// and requests an inline completion at exact `(line, character)` caret position.
    pub fn request_inline_completion_for_text(
        &self,
        uri_str: &str,
        sql: &str,
        line: u32,
        character: u32,
    ) -> Result<Option<String>> {
        let uri: Uri = uri_str
            .parse()
            .map_err(|e| AppError::config(format!("Invalid LSP document URI: {e}")))?;

        let mut g = self.inner.lock();
        g.ensure_started_locked()?;
        g.sync_document_locked(&uri, "sql", sql)?;

        let req_id = g.allocate_id();
        let doc_ver = g.open_docs.get(uri.as_str()).copied().unwrap_or(1);
        let frame = Self::build_inline_completion_frame_with_version(
            req_id,
            &uri,
            doc_ver,
            Position::new(line, character),
        );
        let mut resp = g.request_matching(req_id, &frame)?;

        // Fallback to legacy `getCompletions` if the installed server precedes LSP 3.18 inlineCompletion.
        if resp
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(serde_json::Value::as_i64)
            == Some(-32601)
        {
            let doc_ver = g.open_docs.get(uri.as_str()).copied().unwrap_or(1);
            let retry_id = g.allocate_id();
            let retry_frame = encode_lsp_frame(&serde_json::json!({
                "jsonrpc": "2.0",
                "id": retry_id,
                "method": "getCompletions",
                "params": {
                    "doc": {
                        "uri": uri.as_str(),
                        "version": doc_ver,
                        "languageId": "sql",
                        "position": Position::new(line, character)
                    }
                }
            }));
            resp = g.request_matching(retry_id, &retry_frame)?;
        }

        if let Some(err) = resp.get("error") {
            return Err(AppError::new(
                ErrorCode::Connection,
                format!("Copilot inlineCompletion error: {err}"),
            ));
        }

        let raw = Self::parse_inline_completion_response(&resp);
        Ok(raw.and_then(|txt| {
            let trimmed = strip_line_prefix_overlap(sql, line, character, &txt);
            (!trimmed.is_empty()).then_some(trimmed)
        }))
    }

    /// Backwards-compatible helper requesting completion for an already-synced URI.
    pub fn request_inline_completion(
        &self,
        uri_str: &str,
        line: u32,
        character: u32,
    ) -> Result<Option<String>> {
        self.request_inline_completion_for_text(uri_str, "", line, character)
    }

    /// Encodes an LSP `initialize` JSON-RPC frame including `editorInfo` and
    /// `editorPluginInfo` required by `@github/copilot-language-server`.
    #[must_use]
    pub fn build_initialize_frame(request_id: u64) -> String {
        encode_lsp_frame(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "method": "initialize",
            "params": {
                "processId": std::process::id(),
                "clientInfo": { "name": "rudmes", "version": env!("CARGO_PKG_VERSION") },
                "initializationOptions": {
                    "editorInfo": {
                        "name": "rudmes",
                        "version": env!("CARGO_PKG_VERSION")
                    },
                    "editorPluginInfo": {
                        "name": "rudmes-copilot",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                },
                "capabilities": {
                    "textDocument": {
                        "inlineCompletion": { "dynamicRegistration": false }
                    }
                },
                "workspaceFolders": null
            }
        }))
    }

    /// Encodes the LSP `initialized` notification.
    #[must_use]
    pub fn build_initialized_notification() -> String {
        encode_lsp_frame(&serde_json::json!({
            "jsonrpc": "2.0",
            "method": "initialized",
            "params": {}
        }))
    }

    /// Encodes an LSP `textDocument/didOpen` notification.
    #[must_use]
    pub fn build_did_open_notification(
        doc_uri: &Uri,
        language_id: &str,
        version: i32,
        text: &str,
    ) -> String {
        encode_lsp_frame(&serde_json::json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didOpen",
            "params": {
                "textDocument": {
                    "uri": doc_uri.as_str(),
                    "languageId": language_id,
                    "version": version,
                    "text": text
                }
            }
        }))
    }

    /// Encodes an LSP `textDocument/didChange` full-sync notification.
    #[must_use]
    pub fn build_did_change_notification(doc_uri: &Uri, version: i32, text: &str) -> String {
        encode_lsp_frame(&serde_json::json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didChange",
            "params": {
                "textDocument": {
                    "uri": doc_uri.as_str(),
                    "version": version
                },
                "contentChanges": [{ "text": text }]
            }
        }))
    }

    /// Encodes a `signInInitiate` Device Flow OAuth request frame.
    #[must_use]
    pub fn build_device_flow_init_frame(request_id: u64) -> String {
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
        Self::build_inline_completion_frame_with_version(request_id, doc_uri, 1, position)
    }

    /// Encodes one LSP `textDocument/inlineCompletion` frame with explicit document version
    /// and formatting options required by `@github/copilot-language-server`.
    #[must_use]
    pub fn build_inline_completion_frame_with_version(
        request_id: u64,
        doc_uri: &Uri,
        version: i32,
        position: Position,
    ) -> String {
        encode_lsp_frame(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "method": "textDocument/inlineCompletion",
            "params": {
                "textDocument": {
                    "uri": doc_uri.as_str(),
                    "version": version
                },
                "position": position,
                "context": { "triggerKind": 2 },
                "formattingOptions": {
                    "tabSize": 2,
                    "insertSpaces": true
                }
            }
        }))
    }

    /// Parses an OAuth Device Flow challenge returned by `signInInitiate` / `signIn`.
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

    /// Parses `checkStatus` / `signInConfirm` responses into [`CopilotAuthStatus`].
    #[must_use]
    pub fn parse_auth_status_response(resp: &serde_json::Value) -> CopilotAuthStatus {
        if let Some(err) = resp.get("error") {
            return CopilotAuthStatus::Error(
                err.get("message")
                    .and_then(serde_json::Value::as_str)
                    .map_or_else(|| err.to_string(), str::to_string),
            );
        }
        let Some(result) = resp.get("result") else {
            return CopilotAuthStatus::NotSignedIn;
        };
        let status = result
            .get("status")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        if matches!(status, "OK" | "MaybeOk" | "AlreadySignedIn") {
            let user = result
                .get("user")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("GitHub user")
                .to_string();
            CopilotAuthStatus::SignedIn { user }
        } else if status.eq_ignore_ascii_case("NotSignedIn") || status.is_empty() {
            CopilotAuthStatus::NotSignedIn
        } else {
            CopilotAuthStatus::Error(format!("Copilot status: {status}"))
        }
    }

    /// Extracts the first completion suggestion from `textDocument/inlineCompletion`
    /// or legacy `getCompletions`.
    #[must_use]
    pub fn parse_inline_completion_response(resp: &serde_json::Value) -> Option<String> {
        let result = resp.get("result")?;
        // LSP 3.18 `textDocument/inlineCompletion`: `{ items: [{ insertText }] }` or `[ { insertText } ]`.
        if let Some(items) = result
            .get("items")
            .or(Some(result))
            .and_then(serde_json::Value::as_array)
            && let Some(first) = items.first()
        {
            if let Some(txt) = first.get("insertText").and_then(serde_json::Value::as_str) {
                return Some(txt.to_string());
            }
            if let Some(txt) = first
                .get("insertText")
                .and_then(|v| v.get("value"))
                .and_then(serde_json::Value::as_str)
            {
                return Some(txt.to_string());
            }
        }
        // Legacy `getCompletions`: `{ completions: [{ text }] }`.
        result
            .get("completions")
            .and_then(serde_json::Value::as_array)
            .and_then(|a| a.first())
            .and_then(|c| c.get("text"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
    }
}

/// Synchronous filesystem detection result for the Copilot LSP server (0 MB RAM, no spawn).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopilotBinaryStatus {
    pub resolved_path: Option<PathBuf>,
    pub is_managed: bool,
}

impl CopilotBinaryStatus {
    /// Returns a compact human-readable location label (`"managed server"` or `"~/..."`).
    #[must_use]
    pub fn display_label(&self) -> Option<String> {
        let p = self.resolved_path.as_ref()?;
        if self.is_managed {
            return Some("managed server".to_string());
        }
        if let Some(home) = dirs::home_dir()
            && let Ok(rel) = p.strip_prefix(&home)
        {
            return Some(format!("~/{}", rel.display()));
        }
        Some(p.display().to_string())
    }
}

/// Returns the app-managed Copilot server directory (`~/.local/share/rudmes/copilot`).
#[must_use]
pub fn default_managed_copilot_dir() -> Option<PathBuf> {
    rudmes_storage::default_data_dir()
        .ok()
        .map(|d| d.join("copilot"))
}

/// Returns the expected `copilot-language-server` executable path inside `target_dir`.
#[must_use]
pub fn managed_copilot_binary_path(target_dir: &Path) -> PathBuf {
    let bin = if cfg!(windows) {
        "copilot-language-server.cmd"
    } else {
        "copilot-language-server"
    };
    target_dir.join("node_modules").join(".bin").join(bin)
}

/// Performs a lightweight filesystem check (zero subprocesses, 0 MB RAM) to see whether
/// the configured Copilot server binary is installed either in Rudmes's managed directory
/// or on the user's augmented `PATH`.
#[must_use]
pub fn detect_copilot_binary(configured: &str) -> CopilotBinaryStatus {
    let trimmed = configured.trim();
    let effective = if trimmed.is_empty() {
        "copilot-language-server"
    } else {
        trimmed
    };
    let managed_bin = default_managed_copilot_dir().map(|d| managed_copilot_binary_path(&d));
    let (resolved, _) = resolve_copilot_binary(effective);
    if is_executable_file(&resolved) {
        let is_managed = managed_bin
            .as_ref()
            .is_some_and(|m| m == &resolved || resolved.starts_with(m.parent().unwrap_or(m)));
        CopilotBinaryStatus {
            resolved_path: Some(resolved),
            is_managed,
        }
    } else {
        CopilotBinaryStatus {
            resolved_path: None,
            is_managed: false,
        }
    }
}

/// Installs or updates `@github/copilot-language-server` privately into `target_dir`
/// using `npm install --prefix` via direct `Command::args` (never `sh -c`).
///
/// Mirrors DataGrip's bundled Copilot server provisioning so users never need to open
/// a terminal or run global `npm install -g`.
pub fn install_copilot_server(target_dir: &Path) -> Result<PathBuf> {
    rudmes_storage::ensure_secure_dir(target_dir)?;

    let (npm_bin, augmented_path) = resolve_copilot_binary("npm");
    if !is_executable_file(&npm_bin) {
        return Err(AppError::config(
            "Node.js (`npm`) was not found on this machine",
        )
        .with_remediation(
            "Install Node.js LTS from https://nodejs.org (or `brew install node` on macOS), then click Install Server again.",
        ));
    }

    let prefix = target_dir.to_string_lossy().into_owned();
    let mut cmd = Command::new(&npm_bin);
    cmd.args([
        "install",
        "--prefix",
        &prefix,
        "--no-audit",
        "--no-fund",
        "@github/copilot-language-server@latest",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    if !augmented_path.is_empty() {
        cmd.env("PATH", &augmented_path);
    }

    let output = cmd.output().map_err(|e| {
        AppError::new(
            ErrorCode::Connection,
            format!("Failed to launch npm ({}): {e}", npm_bin.display()),
        )
        .with_remediation("Ensure Node.js / npm is installed and executable.")
    })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("npm install returned non-zero exit status")
            .trim();
        return Err(AppError::new(
            ErrorCode::Connection,
            format!("Copilot server install failed: {detail}"),
        )
        .with_remediation("Verify internet access and Node.js >= 20, then retry."));
    }

    let installed = managed_copilot_binary_path(target_dir);
    if !is_executable_file(&installed) {
        return Err(AppError::new(
            ErrorCode::Internal,
            format!(
                "npm completed but Copilot binary was not found at {}",
                installed.display()
            ),
        ));
    }
    Ok(installed)
}

/// Builds an augmented `PATH` including Rudmes's managed Copilot bin directory plus common
/// Homebrew, npm, Volta, fnm, NVM, and user-local bin directories so macOS `.app` bundles
/// (which inherit minimal launchd `PATH`) can resolve both `copilot-language-server` and `node`.
#[must_use]
pub fn resolve_copilot_binary(configured: &str) -> (PathBuf, String) {
    let trimmed = configured.trim();
    let candidate_dirs = common_cli_bin_dirs();
    let sep = if cfg!(windows) { ";" } else { ":" };
    let augmented_path = candidate_dirs
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(sep);

    if trimmed.is_empty() {
        return (PathBuf::from("copilot-language-server"), augmented_path);
    }

    // Expand leading `~/` if user typed a home-relative path.
    let expanded = if let Some(rest) = trimmed.strip_prefix("~/")
        && let Some(home) = dirs::home_dir()
    {
        home.join(rest)
    } else {
        PathBuf::from(trimmed)
    };

    if expanded.is_absolute() || trimmed.contains(std::path::MAIN_SEPARATOR) {
        return (expanded, augmented_path);
    }

    for dir in &candidate_dirs {
        let full = dir.join(trimmed);
        if is_executable_file(&full) {
            return (full, augmented_path);
        }
        #[cfg(windows)]
        {
            for ext in ["cmd", "exe", "bat"] {
                let with_ext = dir.join(format!("{trimmed}.{ext}"));
                if is_executable_file(&with_ext) {
                    return (with_ext, augmented_path);
                }
            }
        }
    }

    (expanded, augmented_path)
}

fn is_executable_file(path: &Path) -> bool {
    path.is_file()
}

fn common_cli_bin_dirs() -> Vec<PathBuf> {
    let mut dirs_out = Vec::new();
    let mut push_unique = |p: PathBuf| {
        if !p.as_os_str().is_empty() && !dirs_out.contains(&p) {
            dirs_out.push(p);
        }
    };

    // Prioritize Rudmes's app-managed Copilot server install when present.
    if let Some(managed_dir) = default_managed_copilot_dir() {
        let managed_bin_dir = managed_dir.join("node_modules").join(".bin");
        if managed_bin_dir.is_dir() {
            push_unique(managed_bin_dir);
        }
    }

    if let Some(existing) = std::env::var_os("PATH") {
        for p in std::env::split_paths(&existing) {
            push_unique(p);
        }
    }

    if let Some(home) = dirs::home_dir() {
        push_unique(home.join(".local/bin"));
        push_unique(home.join(".npm-global/bin"));
        push_unique(home.join(".volta/bin"));
        push_unique(home.join(".fnm/current/bin"));
        push_unique(home.join(".pnpm"));
        push_unique(home.join("Library/pnpm"));
        // Include installed nvm Node versions (newest lexicographically first).
        let nvm_versions = home.join(".nvm/versions/node");
        if let Ok(entries) = std::fs::read_dir(&nvm_versions) {
            let mut bins: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path().join("bin"))
                .filter(|p| p.is_dir())
                .collect();
            bins.sort();
            bins.reverse();
            for b in bins {
                push_unique(b);
            }
        }
    }

    #[cfg(not(windows))]
    {
        push_unique(PathBuf::from("/opt/homebrew/bin"));
        push_unique(PathBuf::from("/usr/local/bin"));
        push_unique(PathBuf::from("/usr/bin"));
        push_unique(PathBuf::from("/bin"));
    }

    dirs_out
}

/// Removes an already-typed line prefix when Copilot returns full-line `insertText`
/// so inserting at `cursor..cursor` never duplicates what the user already typed.
#[must_use]
pub fn strip_line_prefix_overlap(
    sql: &str,
    line: u32,
    character: u32,
    insert_text: &str,
) -> String {
    let Some(cur_line) = sql.lines().nth(line as usize) else {
        return insert_text.to_string();
    };
    let prefix: String = cur_line.chars().take(character as usize).collect();
    if !prefix.is_empty()
        && let Some(rest) = insert_text.strip_prefix(&prefix)
    {
        return rest.to_string();
    }
    insert_text.to_string()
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
        let open_frame =
            CopilotManager::build_did_open_notification(&uri, "sql", 1, "SELECT * FROM ");
        assert!(open_frame.contains("textDocument/didOpen"));

        let change_frame =
            CopilotManager::build_did_change_notification(&uri, 2, "SELECT * FROM users");
        assert!(change_frame.contains("textDocument/didChange"));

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

        let legacy = CopilotManager::parse_inline_completion_response(&serde_json::json!({
            "result": { "completions": [{ "text": "LIMIT 50;" }] }
        }));
        assert_eq!(legacy.as_deref(), Some("LIMIT 50;"));
    }

    #[test]
    fn parses_auth_status_and_strips_line_prefix_overlap() {
        assert_eq!(
            CopilotManager::parse_auth_status_response(&serde_json::json!({
                "result": { "status": "OK", "user": "kevadamar" }
            })),
            CopilotAuthStatus::SignedIn {
                user: "kevadamar".into()
            }
        );
        assert_eq!(
            CopilotManager::parse_auth_status_response(&serde_json::json!({
                "result": { "status": "NotSignedIn" }
            })),
            CopilotAuthStatus::NotSignedIn
        );
        assert_eq!(
            strip_line_prefix_overlap("SELECT * FROM br", 0, 16, "SELECT * FROM branch LIMIT 100;"),
            "anch LIMIT 100;"
        );
        assert_eq!(
            strip_line_prefix_overlap("SELECT * FROM ", 0, 14, "branch WHERE active = 1;"),
            "branch WHERE active = 1;"
        );

        let (_bin, path) = resolve_copilot_binary("copilot-language-server");
        assert!(!path.is_empty());

        let tmp = std::env::temp_dir().join("rudmes-copilot-path-check");
        let managed = managed_copilot_binary_path(&tmp);
        assert!(
            managed
                .to_string_lossy()
                .contains("copilot-language-server")
        );
        let missing = detect_copilot_binary("/nonexistent/path/to/copilot-language-server");
        assert!(missing.resolved_path.is_none());
        assert!(!missing.is_managed);
    }
}
