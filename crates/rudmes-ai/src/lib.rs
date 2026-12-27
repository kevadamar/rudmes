//! Optional lazy AI & GitHub Copilot integration (`rudmes-ai`, `#![forbid(unsafe_code)]`).
//!
//! Opt-in only: **0 MB RAM overhead & 0 subprocesses spawned** unless explicitly enabled.

#![forbid(unsafe_code)]

pub mod byok;
pub mod copilot;
pub mod privacy;

pub use byok::{
    AiProvider, ByokConfig, SqlPromptMode, build_sql_prompt, complete_byok, extract_completion_text,
};
pub use copilot::{CopilotConfig, CopilotManager, CopilotState, DeviceFlowPrompt};
pub use privacy::{build_schema_context_ddl, sanitize_prompt_text};
