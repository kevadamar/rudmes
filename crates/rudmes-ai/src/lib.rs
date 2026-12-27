//! Optional lazy AI & GitHub Copilot integration (`rudmes-ai`, `#![forbid(unsafe_code)]`).
//!
//! Opt-in only: **0 MB RAM overhead & 0 subprocesses spawned** unless explicitly enabled.

#![forbid(unsafe_code)]

pub mod byok;
pub mod copilot;
pub mod privacy;

pub use byok::{
    AiProvider, ByokConfig, SqlPromptMode, build_fim_sql_prompt, build_sql_prompt, complete_byok,
    extract_completion_text, strip_code_fences,
};
pub use copilot::{
    CopilotAuthStatus, CopilotBinaryStatus, CopilotConfig, CopilotManager, CopilotState,
    DeviceFlowPrompt, SignInInitiateOutcome, default_managed_copilot_dir, detect_copilot_binary,
    install_copilot_server, managed_copilot_binary_path, resolve_copilot_binary,
    strip_line_prefix_overlap,
};
pub use privacy::{build_schema_context_ddl, sanitize_prompt_text};
