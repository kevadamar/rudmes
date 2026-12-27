//! Quick Documentation popup (`Ctrl+J`, `P1-17`) showing columns, PK/FK,
//! indexes, estimated rows, and generated DDL snippet.

use crate::theme::tabular_nums;
use gpui::{
    App, ClipboardItem, ParentElement as _, Styled as _, Window, div, prelude::FluentBuilder as _,
    px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::theme::ActiveTheme as _;
use gpui_component::{Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use rudmes_storage::CachedTableDetail;

/// Opens the Quick Documentation modal for a cached catalog object.
pub fn open_quick_doc_dialog(detail: CachedTableDetail, window: &mut Window, cx: &mut App) {
    let title = if detail.object.schema_name.is_empty() {
        detail.object.name.clone()
    } else {
        format!("{}.{}", detail.object.schema_name, detail.object.name)
    };
    let ddl = detail.object.ddl_source.clone().unwrap_or_default();

    window.open_dialog(cx, move |dialog, _window, cx| {
        let theme = cx.theme().clone();
        let mono = theme.mono_font_family.clone();
        let ddl_copy = ddl.clone();

        dialog
            .title(format!("{} ({})", title, detail.object.kind.label()))
            .width(px(600.0))
            .overlay_closable(true)
            .child(
                v_flex()
                    .gap_3()
                    .when_some(detail.object.row_estimate, |this, est| {
                        this.child(
                            div()
                                .text_xs()
                                .font_features(tabular_nums())
                                .text_color(theme.muted_foreground)
                                .child(format!("Estimated rows: {est}")),
                        )
                    })
                    .when(!detail.columns.is_empty(), |this| {
                        this.child(
                            v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(theme.foreground)
                                        .child(format!("Columns ({})", detail.columns.len())),
                                )
                                .children(detail.columns.iter().map(|col| {
                                    h_flex()
                                        .gap_2()
                                        .text_xs()
                                        .font_family(mono.clone())
                                        .font_features(tabular_nums())
                                        .child(
                                            div()
                                                .w(px(28.0))
                                                .text_color(theme.muted_foreground)
                                                .child(format!("{}.", col.ordinal)),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .text_color(theme.foreground)
                                                .child(col.name.clone()),
                                        )
                                        .child(
                                            div()
                                                .text_color(theme.muted_foreground)
                                                .child(col.data_type.clone()),
                                        )
                                        .when(col.primary_key, |r| {
                                            r.child(div().text_color(theme.warning).child("PK"))
                                        })
                                        .when(!col.nullable, |r| {
                                            r.child(
                                                div().text_color(theme.danger).child("NOT NULL"),
                                            )
                                        })
                                })),
                        )
                    })
                    .when(!detail.foreign_keys.is_empty(), |this| {
                        this.child(
                            v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(theme.foreground)
                                        .child(format!(
                                            "Foreign Keys ({})",
                                            detail.foreign_keys.len()
                                        )),
                                )
                                .children(detail.foreign_keys.iter().map(|fk| {
                                    div()
                                        .text_xs()
                                        .font_family(mono.clone())
                                        .text_color(theme.muted_foreground)
                                        .child(format!(
                                            "{} ({}) → {}.{} ({})",
                                            fk.constraint_name,
                                            fk.from_columns.join(", "),
                                            fk.to_schema,
                                            fk.to_table,
                                            fk.to_columns.join(", ")
                                        ))
                                })),
                        )
                    })
                    .when(!detail.indexes.is_empty(), |this| {
                        this.child(
                            v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(theme.foreground)
                                        .child(format!("Indexes ({})", detail.indexes.len())),
                                )
                                .children(detail.indexes.iter().map(|idx| {
                                    div()
                                        .text_xs()
                                        .font_family(mono.clone())
                                        .text_color(theme.muted_foreground)
                                        .child(format!(
                                            "{} ({}){}",
                                            idx.name,
                                            idx.columns.join(", "),
                                            if idx.is_unique { " UNIQUE" } else { "" }
                                        ))
                                })),
                        )
                    })
                    .when(!ddl.is_empty(), |this| {
                        this.child(
                            v_flex()
                                .gap_1()
                                .child(
                                    h_flex()
                                        .justify_between()
                                        .items_center()
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                                .text_color(theme.foreground)
                                                .child("DDL"),
                                        )
                                        .child(
                                            Button::new("qdoc-copy-ddl")
                                                .ghost()
                                                .xsmall()
                                                .icon(Icon::empty().path("icons/copy.svg"))
                                                .label("Copy DDL")
                                                .on_click(move |_, _, cx| {
                                                    cx.write_to_clipboard(
                                                        ClipboardItem::new_string(ddl_copy.clone()),
                                                    );
                                                }),
                                        ),
                                )
                                .child(
                                    div()
                                        .p_2p5()
                                        .rounded_md()
                                        .bg(theme.muted)
                                        .border_1()
                                        .border_color(theme.border)
                                        .font_family(mono)
                                        .text_xs()
                                        .text_color(theme.foreground)
                                        .child(ddl.clone()),
                                ),
                        )
                    }),
            )
    });
}
