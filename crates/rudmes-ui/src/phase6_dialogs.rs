//! Phase 6 visual dialogs:
//! - Interactive ERD viewer & 5-format exporter (`P6-09`, `P6-10`)
//! - Native Chart viewer & SVG exporter (`P6-11`)
//! - Vector WKT / Geo viewer (`P6-12`, zero Chromium/JCEF!)

use crate::theme::tabular_nums;
use gpui::{
    App, IntoElement as _, ParentElement as _, SharedString, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::theme::ActiveTheme as _;
use gpui_component::{Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use rudmes_diagram::{
    ChartKind, ErdGraph, compute_bar_series, export_graphml, export_graphviz_dot, export_mermaid,
    export_plantuml, export_svg, find_cycle_nodes, parse_wkt_to_svg, render_chart_svg,
};
use rudmes_grid::ChunkedColumnStore;
use std::rc::Rc;
use std::sync::Arc;

/// Displays the auto-laid-out ERD diagram summary + 1-click Mermaid/DOT/PlantUML/GraphML/SVG copy.
pub fn open_erd_dialog(graph: ErdGraph, window: &mut Window, cx: &mut App) {
    let cycles = find_cycle_nodes(&graph);
    let selected_tab = Rc::new(std::cell::Cell::new(0u8)); // 0=Canvas, 1=Mermaid, 2=DOT, 3=PlantUML, 4=GraphML, 5=SVG

    window.open_dialog(cx, move |dialog, _window, cx| {
        let theme = cx.theme().clone();
        let mono = theme.mono_font_family.clone();
        let tab = selected_tab.get();
        let code_text = match tab {
            1 => export_mermaid(&graph),
            2 => export_graphviz_dot(&graph),
            3 => export_plantuml(&graph),
            4 => export_graphml(&graph),
            5 => export_svg(&graph),
            _ => String::new(),
        };
        let copy_txt = if code_text.is_empty() {
            export_mermaid(&graph)
        } else {
            code_text.clone()
        };

        dialog
            .title(format!(
                "ERD Diagram — {} tables, {} relations{}",
                graph.nodes.len(),
                graph.edges.len(),
                if cycles.is_empty() {
                    String::new()
                } else {
                    format!(" • {} cycle node(s)", cycles.len())
                }
            ))
            .width(px(720.0))
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        h_flex().gap_1().flex_wrap().children(
                            [
                                (0u8, "Layout"),
                                (1, "Mermaid"),
                                (2, "DOT"),
                                (3, "PlantUML"),
                                (4, "GraphML"),
                                (5, "SVG"),
                            ]
                            .into_iter()
                            .map(|(ix, lbl)| {
                                let st = selected_tab.clone();
                                Button::new(SharedString::from(format!("erd-t-{ix}")))
                                    .xsmall()
                                    .ghost()
                                    .selected(tab == ix)
                                    .label(lbl)
                                    .on_click(move |_, w, _| {
                                        st.set(ix);
                                        w.refresh();
                                    })
                            }),
                        ),
                    )
                    .child(if tab == 0 {
                        h_flex()
                            .max_h(px(340.0))
                            .overflow_hidden()
                            .flex_wrap()
                            .gap_2()
                            .p_2()
                            .rounded_md()
                            .bg(theme.muted)
                            .border_1()
                            .border_color(theme.border)
                            .children(graph.nodes.iter().take(24).map(|n| {
                                let in_cycle = cycles.contains(&n.id);
                                v_flex()
                                    .w(px(195.0))
                                    .p_2()
                                    .rounded_sm()
                                    .bg(theme.background)
                                    .border_1()
                                    .border_color(if in_cycle {
                                        theme.danger
                                    } else {
                                        theme.border
                                    })
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .font_family(mono.clone())
                                            .text_xs()
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(theme.foreground)
                                            .child(format!("{} (L{})", n.name, n.layer)),
                                    )
                                    .children(n.columns.iter().take(6).map(|c| {
                                        div()
                                            .font_family(mono.clone())
                                            .text_size(px(10.0))
                                            .text_color(if c.is_pk {
                                                theme.primary
                                            } else if c.is_fk {
                                                theme.warning
                                            } else {
                                                theme.muted_foreground
                                            })
                                            .truncate()
                                            .child(format!(
                                                "{}{} : {}",
                                                if c.is_pk {
                                                    "PK "
                                                } else if c.is_fk {
                                                    "FK "
                                                } else {
                                                    ""
                                                },
                                                c.name,
                                                c.data_type
                                            ))
                                    }))
                            }))
                            .into_any_element()
                    } else {
                        div()
                            .p_2()
                            .max_h(px(340.0))
                            .overflow_hidden()
                            .rounded_md()
                            .bg(theme.muted)
                            .border_1()
                            .border_color(theme.border)
                            .font_family(mono)
                            .text_xs()
                            .child(code_text)
                            .into_any_element()
                    }),
            )
            .footer(
                h_flex().w_full().justify_end().gap_1p5().child(
                    Button::new("erd-copy")
                        .primary()
                        .xsmall()
                        .label("Copy Export")
                        .on_click(move |_, w, cx| {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                copy_txt.clone(),
                            ));
                            w.close_dialog(cx);
                        }),
                ),
            )
    });
}

/// Native Chart dialog rendering inline GPUI bars + SVG copy for all 6 chart kinds (`P6-11`).
pub fn open_chart_dialog(store: Arc<ChunkedColumnStore>, window: &mut Window, cx: &mut App) {
    let kind_cell = Rc::new(std::cell::Cell::new(ChartKind::Bar));
    let val_col = (0..store.col_count())
        .find(|&c| store.cell_as_f64(0, c).is_some())
        .unwrap_or(0);
    let label_col = if val_col == 0 && store.col_count() > 1 {
        1
    } else {
        0
    };

    window.open_dialog(cx, move |dialog, _window, cx| {
        let theme = cx.theme().clone();
        let mono = theme.mono_font_family.clone();
        let kind = kind_cell.get();
        let bars = compute_bar_series(&store, label_col, val_col, 16);
        let svg = render_chart_svg(&store, kind, label_col, val_col, 120);

        dialog
            .title("Result Chart View")
            .width(px(640.0))
            .child(
                v_flex()
                    .gap_2()
                    .child(h_flex().gap_1().flex_wrap().children(
                        ChartKind::ALL.iter().copied().enumerate().map(|(ix, k)| {
                            let kc = kind_cell.clone();
                            Button::new(SharedString::from(format!("ck-{ix}")))
                                .xsmall()
                                .ghost()
                                .selected(k == kind)
                                .label(k.label())
                                .on_click(move |_, w, _| {
                                    kc.set(k);
                                    w.refresh();
                                })
                        }),
                    ))
                    .child(
                        v_flex()
                            .p_2p5()
                            .max_h(px(280.0))
                            .overflow_hidden()
                            .rounded_md()
                            .bg(theme.muted)
                            .gap_1()
                            .children(bars.into_iter().map(|(lbl, val, ratio)| {
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .font_family(mono.clone())
                                    .font_features(tabular_nums())
                                    .text_xs()
                                    .child(div().w(px(110.0)).truncate().child(lbl))
                                    .child(
                                        div()
                                            .w(px((ratio * 320.0).max(3.0)))
                                            .h(px(10.0))
                                            .rounded_sm()
                                            .bg(theme.accent),
                                    )
                                    .child(
                                        div()
                                            .text_color(theme.muted_foreground)
                                            .child(format!("{val:.2}")),
                                    )
                            })),
                    ),
            )
            .footer(
                h_flex().w_full().justify_end().child(
                    Button::new("chart-svg")
                        .primary()
                        .xsmall()
                        .label(format!("Copy {} SVG", kind.label()))
                        .on_click(move |_, w, cx| {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(svg.clone()));
                            w.close_dialog(cx);
                        }),
                ),
            )
    });
}

/// Vector WKT / Geo Viewer dialog (`P6-12`, zero Chromium/JCEF!).
pub fn open_geo_viewer_dialog(wkt_text: String, window: &mut Window, cx: &mut App) {
    let parsed = parse_wkt_to_svg(&wkt_text);
    window.open_dialog(cx, move |dialog, _window, cx| {
        let theme = cx.theme().clone();
        let copy_svg = parsed.as_ref().ok().map(|g| g.svg.clone());
        dialog
            .title("Vector Geo / WKT Viewer")
            .width(px(540.0))
            .child(match &parsed {
                Ok(g) => v_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.foreground)
                            .child(format!("Geometry: {} • BBox: {:?}", g.kind, g.bbox)),
                    )
                    .child(
                        div()
                            .p_2()
                            .max_h(px(220.0))
                            .overflow_hidden()
                            .rounded_md()
                            .bg(theme.muted)
                            .font_family(theme.mono_font_family.clone())
                            .text_xs()
                            .child(g.svg.clone()),
                    )
                    .into_any_element(),
                Err(e) => div()
                    .text_xs()
                    .text_color(theme.danger)
                    .child(e.clone())
                    .into_any_element(),
            })
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_1p5()
                    .when_some(copy_svg, |this, svg| {
                        this.child(
                            Button::new("geo-copy")
                                .primary()
                                .xsmall()
                                .label("Copy SVG")
                                .on_click(move |_, w, cx| {
                                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                        svg.clone(),
                                    ));
                                    w.close_dialog(cx);
                                }),
                        )
                    })
                    .child(
                        Button::new("geo-close")
                            .ghost()
                            .xsmall()
                            .label("Close")
                            .on_click(|_, w, cx| w.close_dialog(cx)),
                    ),
            )
    });
}
