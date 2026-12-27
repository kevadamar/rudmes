//! `Cmd+O` Go to Database Object modal backed by SQLite FTS5 (`P1-16`).

use gpui::{
    App, AppContext as _, Focusable as _, InteractiveElement as _, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::theme::ActiveTheme as _;
use gpui_component::{Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use parking_lot::RwLock;
use rudmes_core::ObjectKind;
use rudmes_storage::{CatalogSearchHit, CatalogStore};
use std::rc::Rc;
use std::sync::Arc;

pub type GotoObjectSelectCb = Rc<dyn Fn(i64, &mut Window, &mut App)>;

/// Opens the instant FTS5 fuzzy object jump modal (`Cmd+O`).
pub fn open_goto_object_dialog(
    catalog: Option<CatalogStore>,
    on_select: GotoObjectSelectCb,
    window: &mut Window,
    cx: &mut App,
) {
    let query_input =
        cx.new(|cx| InputState::new(window, cx).placeholder("Search tables, views, columns…"));
    let initial_hits = catalog
        .as_ref()
        .and_then(|c| c.search_objects("", None, 40).ok())
        .unwrap_or_default();
    let hits: Arc<RwLock<Vec<CatalogSearchHit>>> = Arc::new(RwLock::new(initial_hits));
    let initial_focus = std::cell::Cell::new(true);

    let catalog_sub = catalog.clone();
    let hits_sub = hits.clone();
    let _sub = window.subscribe(
        &query_input,
        cx,
        move |input, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::Change) {
                let q = input.read(cx).value().to_string();
                let results = catalog_sub
                    .as_ref()
                    .and_then(|c| c.search_objects(&q, None, 40).ok())
                    .unwrap_or_default();
                *hits_sub.write() = results;
                window.refresh();
            }
        },
    );
    // Hold subscription on dialog lifetime via a shared Rc dropped with builder.
    let sub_keep = Rc::new(_sub);

    window.open_dialog(cx, move |dialog, window, cx| {
        let _keep = &sub_keep;
        if initial_focus.replace(false) {
            query_input.read(cx).focus_handle(cx).focus(window, cx);
        }

        let theme = cx.theme().clone();
        let rows = hits.read().clone();

        let list = if rows.is_empty() {
            div()
                .py_6()
                .text_xs()
                .text_center()
                .text_color(theme.muted_foreground)
                .child("No matching database objects in local FTS5 cache.")
        } else {
            v_flex().max_h(px(340.0)).overflow_hidden().children(
                rows.into_iter().take(18).enumerate().map(|(ix, hit)| {
                    let cb = on_select.clone();
                    let oid = hit.object_id;
                    let icon = match hit.kind {
                        ObjectKind::View | ObjectKind::MaterializedView => "icons/eye.svg",
                        ObjectKind::Trigger => "icons/info.svg",
                        _ => "icons/gallery-vertical-end.svg",
                    };
                    h_flex()
                        .id(SharedString::from(format!("goto-hit-{ix}")))
                        .px_2p5()
                        .py_1p5()
                        .rounded_sm()
                        .gap_2()
                        .items_center()
                        .cursor_pointer()
                        .hover(|s| s.bg(theme.muted))
                        .on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            cb(oid, window, cx);
                        })
                        .child(
                            Icon::empty()
                                .path(icon)
                                .xsmall()
                                .text_color(theme.muted_foreground),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(theme.foreground)
                                .child(hit.object_name),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(hit.schema_name),
                        )
                        .child(
                            div()
                                .ml_auto()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(hit.kind.label()),
                        )
                }),
            )
        };

        dialog
            .title("Go to Database Object")
            .width(px(540.0))
            .overlay_closable(true)
            .child(
                v_flex()
                    .gap_2()
                    .child(Input::new(&query_input).small())
                    .child(list),
            )
    });
}
