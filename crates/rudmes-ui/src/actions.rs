//! Centralized actions, DataGrip macOS keymap preset, and shortcut metadata.

use gpui::{KeyBinding, actions};

actions!(
    rudmes,
    [
        OpenCommandPalette,
        GotoDatabaseObject,
        QuickDoc,
        RefreshCatalog,
        ExecuteQuery,
        RunScript,
        CancelQuery,
        ColumnsList,
        CommitChanges,
        RollbackChanges,
        ToggleTxMode,
        ToggleBookmark,
        OpenHistory,
        FormatSql,
        ScrollFromEditor,
        SelectInDatabaseView,
        OpenNotebook,
        OpenSettings,
        AiInlinePrompt,
        NewConnection,
        NewSqlConsole,
        OpenFile,
        AttachFolder,
        ImportDataGrip,
        DumpDatabase,
        TryDemoDb,
        ToggleLeftDock,
        ToggleBottomDock,
        ToggleRightDock,
        ToggleTheme,
        ZoomIn,
        ZoomOut,
        ZoomReset,
        ToggleMemoryHud,
        ReclaimMemory,
        ShowResultsPanel,
        ShowServicesPanel,
        ShowOutputPanel,
        ShowHistoryPanel,
        ShowExplainPanel,
        ShowProblemsPanel,
        QuitApp,
    ]
);

/// Human-readable shortcut labels used in tooltips and the Command Palette.
pub const SHORTCUT_COMMAND_PALETTE: &str = "⌘⇧A";
pub const SHORTCUT_GOTO_OBJECT: &str = "⌘O";
pub const SHORTCUT_QUICK_DOC: &str = "⌃J";
pub const SHORTCUT_REFRESH: &str = "⌘R";
pub const SHORTCUT_EXECUTE: &str = "⌘↩";
pub const SHORTCUT_RUN_SCRIPT: &str = "⌘⌥↩";
pub const SHORTCUT_CANCEL: &str = "⌘F2";
pub const SHORTCUT_COLUMNS: &str = "⌘F12";
pub const SHORTCUT_COMMIT: &str = "⌘K";
pub const SHORTCUT_HISTORY: &str = "⌘⌥E";
pub const SHORTCUT_BOOKMARK: &str = "⌘F3";
pub const SHORTCUT_FORMAT: &str = "⌘⇧↩ / ⌘⌥L";
pub const SHORTCUT_SCROLL_EDITOR: &str = "⌥F1";
pub const SHORTCUT_AI_PROMPT: &str = "⌘I";
pub const SHORTCUT_SETTINGS: &str = "⌘,";
pub const SHORTCUT_NEW_CONNECTION: &str = "⌘N";
pub const SHORTCUT_NEW_CONSOLE: &str = "⌘T";
pub const SHORTCUT_OPEN_FILE: &str = "⌘⇧O";
pub const SHORTCUT_LEFT_DOCK: &str = "⌘1";
pub const SHORTCUT_BOTTOM_DOCK: &str = "⌘2";
pub const SHORTCUT_RIGHT_DOCK: &str = "⌘3";
pub const SHORTCUT_TOGGLE_THEME: &str = "⌘⌥T";
pub const SHORTCUT_ZOOM_IN: &str = "⌘+";
pub const SHORTCUT_ZOOM_OUT: &str = "⌘-";
pub const SHORTCUT_ZOOM_RESET: &str = "⌘0";
pub const SHORTCUT_QUIT: &str = "⌘Q";

/// Returns the default DataGrip-inspired macOS keybinding preset.
#[must_use]
pub fn default_key_bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("cmd-shift-a", OpenCommandPalette, None),
        KeyBinding::new("cmd-o", GotoDatabaseObject, None),
        KeyBinding::new("ctrl-j", QuickDoc, None),
        KeyBinding::new("cmd-r", RefreshCatalog, None),
        KeyBinding::new("cmd-enter", ExecuteQuery, None),
        KeyBinding::new("ctrl-enter", ExecuteQuery, None),
        KeyBinding::new("cmd-alt-enter", RunScript, None),
        KeyBinding::new("ctrl-alt-enter", RunScript, None),
        KeyBinding::new("cmd-f2", CancelQuery, None),
        KeyBinding::new("cmd-f12", ColumnsList, None),
        KeyBinding::new("cmd-k", CommitChanges, None),
        KeyBinding::new("cmd-alt-e", OpenHistory, None),
        KeyBinding::new("cmd-f3", ToggleBookmark, None),
        KeyBinding::new("cmd-shift-enter", FormatSql, None),
        KeyBinding::new("ctrl-shift-enter", FormatSql, None),
        KeyBinding::new("cmd-alt-l", FormatSql, None),
        KeyBinding::new("ctrl-alt-l", FormatSql, None),
        KeyBinding::new("alt-f1", ScrollFromEditor, None),
        KeyBinding::new("cmd-i", AiInlinePrompt, None),
        KeyBinding::new("cmd-,", OpenSettings, None),
        KeyBinding::new("cmd-n", NewConnection, None),
        KeyBinding::new("cmd-t", NewSqlConsole, None),
        KeyBinding::new("cmd-shift-o", OpenFile, None),
        KeyBinding::new("cmd-1", ToggleLeftDock, None),
        KeyBinding::new("cmd-2", ToggleBottomDock, None),
        KeyBinding::new("cmd-3", ToggleRightDock, None),
        KeyBinding::new("cmd-alt-t", ToggleTheme, None),
        KeyBinding::new("cmd-=", ZoomIn, None),
        KeyBinding::new("cmd-+", ZoomIn, None),
        KeyBinding::new("cmd-shift-=", ZoomIn, None),
        KeyBinding::new("cmd--", ZoomOut, None),
        KeyBinding::new("cmd-0", ZoomReset, None),
        KeyBinding::new("ctrl-space", gpui_component::input::ShowCompletions, None),
        KeyBinding::new("cmd-q", QuitApp, None),
    ]
}

/// Formats a button tooltip that always includes its keyboard shortcut.
#[must_use]
pub fn tooltip_with_shortcut(label: &str, shortcut: &str) -> String {
    format!("{label} ({shortcut})")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_keymap_has_datagrip_core_bindings() {
        let bindings = default_key_bindings();
        assert!(bindings.len() >= 20);
    }

    #[test]
    fn tooltip_includes_shortcut() {
        assert_eq!(
            tooltip_with_shortcut("Command Palette", SHORTCUT_COMMAND_PALETTE),
            "Command Palette (⌘⇧A)"
        );
    }
}
