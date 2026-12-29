//! GPUI desktop shell, design system, dockable workspace, Database Explorer,
//! Multi-tab SQL Console, Results, History (FTS5), Services, Files, Connection
//! Dialog, Go-to-Object, Quick Doc, Safety Modals, and Command Palette.

#![forbid(unsafe_code)]

pub mod actions;
pub mod ai_overlay;
pub mod changes_panel;
pub mod connection_dialog;
pub mod data_grid;
pub mod dump_dialog;
pub mod explorer;
pub mod goto_object;
pub mod grid_dialogs;
pub mod import_wizard;
pub mod notebook_panel;
pub mod palette;
pub mod panels;
pub mod param_dialog;
pub mod phase5_dialogs;
pub mod phase6_dialogs;
pub mod quick_doc;
pub mod results_panel;
pub mod safety_dialogs;
pub mod schema_picker;
pub mod settings_dialog;
pub mod shell;
pub mod sql_console;
pub mod sql_dialogs;
pub mod sync;
pub mod theme;

pub use actions::{
    AiInlinePrompt, AttachFolder, CancelQuery, ColumnsList, CommitChanges, DumpDatabase,
    ExecuteQuery, FormatSql, GotoDatabaseObject, ImportDataGrip, NewConnection, NewSqlConsole,
    OpenCommandPalette, OpenFile, OpenHistory, OpenNotebook, OpenSettings, QuickDoc, QuitApp,
    ReclaimMemory, RefreshCatalog, RollbackChanges, RunScript, ScrollFromEditor,
    SelectInDatabaseView, ShowExplainPanel, ShowHistoryPanel, ShowOutputPanel, ShowProblemsPanel,
    ShowResultsPanel, ShowServicesPanel, ToggleBookmark, ToggleBottomDock, ToggleLeftDock,
    ToggleMemoryHud, ToggleRightDock, ToggleTheme, ToggleTxMode, TryDemoDb, ZoomIn, ZoomOut,
    ZoomReset, default_key_bindings,
};
pub use ai_overlay::{GhostTextState, open_ai_prompt_dialog};
pub use changes_panel::{ChangeKind, DatabaseChangesPanel, StagedDdlChange};
pub use connection_dialog::{ConnectionTestResult, SaveDataSourceRequest};
pub use data_grid::{DataGridCallbacks, DataGridPanel, GridSource, SelectedCellInfo};
pub use notebook_panel::{NotebookCellKind, NotebookCellOutput, SqlNotebookPanel};
pub use panels::{ExplainViewNode, ServiceRow};
pub use results_panel::{ExecutingQueryState, ResultTab};
pub use safety_dialogs::{QuitChoice, TofuChoice, open_ssh_tofu_dialog};
pub use settings_dialog::{
    AiBackendKind, AiSettingsConfig, AiSettingsSaveRequest, CopilotAuthCallbacks,
    CopilotAuthUiState, CopilotDeviceCodeInfo, SettingsTab, open_settings_dialog,
};
pub use shell::{
    AiPromptHook, CancelDumpHook, DumpDatabaseHook, ForceStopHook, QueryRunOutcome, RefreshResult,
    SaveAiSettingsHook, ShellHooks, TelemetrySnapshot, WorkspaceShell,
};
pub use sql_console::{InlineCompletionHook, InlineCompletionRequest};
pub use sync::identifier_at_offset;
pub use theme::{
    PaletteColors, RudmesPalette, ThemePreset, ZOOM_MAX, ZOOM_MIN, ZOOM_STEP, apply_rudmes_theme,
    apply_theme_preset, apply_zoom_scale, brutal_ink, brutal_shadow, brutal_tint, brutal_yellow,
    clamp_zoom, current_zoom_scale, tabular_nums,
};
