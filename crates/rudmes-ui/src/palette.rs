//! Command Palette dialog (`Cmd+Shift+A`) backed by `gpui_component::command`.

use crate::actions::{
    AiInlinePrompt, CancelQuery, ColumnsList, CommitChanges, DumpDatabase, ExecuteQuery, FormatSql,
    GotoDatabaseObject, ImportDataGrip, NewConnection, NewSqlConsole, OpenFile, OpenHistory,
    OpenSettings, ReclaimMemory, RollbackChanges, RunScript, ShowExplainPanel, ShowHistoryPanel,
    ShowOutputPanel, ShowProblemsPanel, ShowResultsPanel, ShowServicesPanel, ToggleBookmark,
    ToggleBottomDock, ToggleLeftDock, ToggleMemoryHud, ToggleRightDock, ToggleTheme, TryDemoDb,
    ZoomIn, ZoomOut, ZoomReset,
};
use gpui::{
    App, AppContext as _, Context, Focusable as _, ParentElement as _, Styled as _, Window, div, px,
};
use gpui_component::command::{Command, CommandGroup, CommandItem, CommandState};
use gpui_component::{Icon, WindowExt as _};

/// Opens the centralized Command Palette modal with grouped DataGrip-parity actions.
pub fn open_command_palette(window: &mut Window, cx: &mut App) {
    let command_state = cx.new(|cx| CommandState::new(window, cx));
    let initial_focus = std::cell::Cell::new(true);

    window.open_dialog(cx, move |dialog, window, cx| {
        if initial_focus.replace(false) {
            let focus = command_state.read(cx).focus_handle(cx);
            focus.focus(window, cx);
        }

        let cmd = Command::new(&command_state)
            .placeholder("Type an action or shortcut…")
            .max_h(px(360.0))
            .bordered(false)
            .group(
                CommandGroup::new()
                    .label("Connections & Files")
                    .item(
                        CommandItem::new()
                            .label("New Connection")
                            .icon(Icon::empty().path("icons/plus.svg"))
                            .keywords(["datasource", "postgres", "mysql", "sqlite", "connect"])
                            .action(Box::new(NewConnection)),
                    )
                    .item(
                        CommandItem::new()
                            .label("Import from DataGrip")
                            .icon(Icon::empty().path("icons/inbox.svg"))
                            .keywords(["xml", "migration", "datasource"])
                            .action(Box::new(ImportDataGrip)),
                    )
                    .item(
                        CommandItem::new()
                            .label("Open File…")
                            .icon(Icon::empty().path("icons/folder-open.svg"))
                            .keywords(["sqlite", "duckdb", "csv", "parquet", "sql"])
                            .action(Box::new(OpenFile)),
                    )
                    .item(
                        CommandItem::new()
                            .label("Dump Database / Schema to .sql…")
                            .icon(Icon::empty().path("icons/file-text.svg"))
                            .keywords([
                                "dump",
                                "export",
                                "backup",
                                "sql",
                                "mysqldump",
                                "pg_dump",
                                "schema",
                            ])
                            .action(Box::new(DumpDatabase)),
                    )
                    .item(
                        CommandItem::new()
                            .label("Try Demo Database")
                            .icon(Icon::empty().path("icons/play.svg"))
                            .keywords(["sample", "sqlite", "sandbox"])
                            .action(Box::new(TryDemoDb)),
                    ),
            )
            .group(
                CommandGroup::new()
                    .label("SQL & Navigation")
                    .item(
                        CommandItem::new()
                            .label("Go to Database Object")
                            .icon(Icon::empty().path("icons/search.svg"))
                            .keywords(["table", "view", "column", "routine", "find"])
                            .action(Box::new(GotoDatabaseObject)),
                    )
                    .item(
                        CommandItem::new()
                            .label("New SQL Console")
                            .icon(Icon::empty().path("icons/square-terminal.svg"))
                            .keywords(["query", "tab", "editor"])
                            .action(Box::new(NewSqlConsole)),
                    )
                    .item(
                        CommandItem::new()
                            .label("Execute Query")
                            .icon(Icon::empty().path("icons/play.svg"))
                            .keywords(["run", "statement", "sql"])
                            .action(Box::new(ExecuteQuery)),
                    )
                    .item(
                        CommandItem::new()
                            .label("Execute Script")
                            .icon(Icon::empty().path("icons/play.svg"))
                            .keywords(["all", "statements", "run"])
                            .action(Box::new(RunScript)),
                    )
                    .item(
                        CommandItem::new()
                            .label("Rollback Transaction")
                            .keywords(["undo", "abort", "tx"])
                            .action(Box::new(RollbackChanges)),
                    )
                    .item(
                        CommandItem::new()
                            .label("Query History (FTS5)")
                            .icon(Icon::empty().path("icons/book-open.svg"))
                            .keywords(["recent", "search", "sql", "audit"])
                            .action(Box::new(OpenHistory)),
                    )
                    .item(
                        CommandItem::new()
                            .label("Toggle Bookmark")
                            .icon(Icon::empty().path("icons/star.svg"))
                            .keywords(["pin", "favorite", "line"])
                            .action(Box::new(ToggleBookmark)),
                    )
                    .item(
                        CommandItem::new()
                            .label("Show Results")
                            .action(Box::new(ShowResultsPanel)),
                    )
                    .item(
                        CommandItem::new()
                            .label("Cancel Running Query")
                            .icon(Icon::empty().path("icons/square.svg"))
                            .keywords(["stop", "abort"])
                            .action(Box::new(CancelQuery)),
                    )
                    .item(
                        CommandItem::new()
                            .label("Format SQL / Selection")
                            .icon(Icon::empty().path("icons/file-text.svg"))
                            .keywords(["prettify", "reformat", "indent", "selection"])
                            .action(Box::new(FormatSql)),
                    )
                    .item(
                        CommandItem::new()
                            .label("Commit Changes")
                            .icon(Icon::empty().path("icons/check.svg"))
                            .keywords(["transaction", "submit", "save"])
                            .action(Box::new(CommitChanges)),
                    )
                    .item(
                        CommandItem::new()
                            .label("Columns List")
                            .icon(Icon::empty().path("icons/inspector.svg"))
                            .keywords(["structure", "fields", "jump"])
                            .action(Box::new(ColumnsList)),
                    ),
            )
            .group(
                CommandGroup::new()
                    .label("View & Tool Windows")
                    .item(
                        CommandItem::new()
                            .label("Toggle Left Dock (Explorer)")
                            .icon(Icon::empty().path("icons/panel-left.svg"))
                            .action(Box::new(ToggleLeftDock)),
                    )
                    .item(
                        CommandItem::new()
                            .label("Toggle Bottom Drawer (Services & Output)")
                            .icon(Icon::empty().path("icons/panel-bottom.svg"))
                            .action(Box::new(ToggleBottomDock)),
                    )
                    .item(
                        CommandItem::new()
                            .label("Toggle Right Inspector")
                            .icon(Icon::empty().path("icons/panel-right.svg"))
                            .action(Box::new(ToggleRightDock)),
                    )
                    .item(
                        CommandItem::new()
                            .label("Show Services")
                            .action(Box::new(ShowServicesPanel)),
                    )
                    .item(
                        CommandItem::new()
                            .label("Show Output")
                            .action(Box::new(ShowOutputPanel)),
                    )
                    .item(
                        CommandItem::new()
                            .label("Show Query History")
                            .action(Box::new(ShowHistoryPanel)),
                    )
                    .item(
                        CommandItem::new()
                            .label("Show Explain Plan")
                            .action(Box::new(ShowExplainPanel)),
                    )
                    .item(
                        CommandItem::new()
                            .label("Show Problems")
                            .action(Box::new(ShowProblemsPanel)),
                    ),
            )
            .group(
                CommandGroup::new()
                    .label("Appearance & Diagnostics")
                    .item(
                        CommandItem::new()
                            .label("Toggle Light / Dark Theme")
                            .icon(Icon::empty().path("icons/sun.svg"))
                            .keywords(["dark", "light", "appearance"])
                            .action(Box::new(ToggleTheme)),
                    )
                    .item(
                        CommandItem::new()
                            .label("Zoom In (⌘+)")
                            .icon(Icon::empty().path("icons/zoom-in.svg"))
                            .keywords(["zoom", "scale", "larger", "font"])
                            .action(Box::new(ZoomIn)),
                    )
                    .item(
                        CommandItem::new()
                            .label("Zoom Out (⌘-)")
                            .icon(Icon::empty().path("icons/zoom-out.svg"))
                            .keywords(["zoom", "scale", "smaller", "font"])
                            .action(Box::new(ZoomOut)),
                    )
                    .item(
                        CommandItem::new()
                            .label("Reset Zoom to 100% (⌘0)")
                            .icon(Icon::empty().path("icons/refresh-cw.svg"))
                            .keywords(["zoom", "reset", "100%"])
                            .action(Box::new(ZoomReset)),
                    )
                    .item(
                        CommandItem::new()
                            .label("Settings: Appearance, AI & Copilot (⌘,)")
                            .icon(Icon::empty().path("icons/sliders-horizontal.svg"))
                            .keywords([
                                "settings", "copilot", "ai", "byok", "ollama", "openai", "theme",
                            ])
                            .action(Box::new(OpenSettings)),
                    )
                    .item(
                        CommandItem::new()
                            .label("AI Inline SQL Prompt (⌘I)")
                            .icon(Icon::empty().path("icons/bot.svg"))
                            .keywords(["ai", "copilot", "generate", "explain", "fix", "prompt"])
                            .action(Box::new(AiInlinePrompt)),
                    )
                    .item(
                        CommandItem::new()
                            .label("Toggle Memory Telemetry HUD")
                            .icon(Icon::empty().path("icons/memory-stick.svg"))
                            .keywords(["rss", "ram", "metrics"])
                            .action(Box::new(ToggleMemoryHud)),
                    )
                    .item(
                        CommandItem::new()
                            .label("Reclaim OS Memory")
                            .icon(Icon::empty().path("icons/refresh-cw.svg"))
                            .keywords(["gc", "trim", "malloc", "pressure"])
                            .action(Box::new(ReclaimMemory)),
                    ),
            )
            .on_confirm(|_ix, window, cx| {
                window.close_dialog(cx);
            })
            .on_cancel(|window, cx| {
                window.close_dialog(cx);
            });

        dialog
            .title("Command Palette")
            .width(px(540.0))
            .overlay_closable(true)
            .child(div().pt_1().child(cmd))
    });
}

// Keep unused Context import clean if expanded later.
#[allow(dead_code)]
type _EnsureContext = fn(&mut Context<CommandState>);
