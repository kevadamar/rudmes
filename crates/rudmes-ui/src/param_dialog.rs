//! Parameterized Query input dialog (`P2-05`).

use crate::theme::tabular_nums;
use gpui::{App, AppContext as _, Entity, ParentElement as _, Styled as _, Window, div, px};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputState};
use gpui_component::theme::ActiveTheme as _;
use gpui_component::{Sizable as _, WindowExt as _, h_flex, v_flex};
use rudmes_sql::SqlParam;
use std::collections::HashMap;
use std::rc::Rc;

pub type ParamSubmitCb = Rc<dyn Fn(HashMap<String, String>, &mut Window, &mut App)>;

/// Opens a modal prompting values for extracted SQL parameters (`:name`, `$1`, `?`, `${var}`).
pub fn open_param_dialog(
    params: Vec<SqlParam>,
    previous_values: &HashMap<String, String>,
    on_submit: ParamSubmitCb,
    window: &mut Window,
    cx: &mut App,
) {
    let inputs: Vec<(String, Entity<InputState>)> = params
        .into_iter()
        .map(|p| {
            let prev = previous_values.get(&p.name).cloned().unwrap_or_default();
            let state = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("value (or NULL / true / 42)")
                    .default_value(prev)
            });
            (p.name, state)
        })
        .collect();

    let inputs_ok = inputs.clone();
    window.open_dialog(cx, move |dialog, _window, cx| {
        let theme = cx.theme().clone();
        let mono = theme.mono_font_family.clone();
        let submit = on_submit.clone();
        let collected = inputs_ok.clone();

        dialog
            .title("Query Parameters")
            .width(px(460.0))
            .overlay_closable(false)
            .child(
                v_flex()
                    .gap_2()
                    .children(inputs.iter().map(|(name, state)| {
                        h_flex()
                            .gap_2p5()
                            .items_center()
                            .child(
                                div()
                                    .w(px(120.0))
                                    .text_xs()
                                    .font_family(mono.clone())
                                    .font_features(tabular_nums())
                                    .text_color(theme.foreground)
                                    .child(name.clone()),
                            )
                            .child(div().flex_1().child(Input::new(state).xsmall()))
                    })),
            )
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("param-cancel")
                            .ghost()
                            .xsmall()
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("param-run")
                            .primary()
                            .xsmall()
                            .label("Execute")
                            .on_click(move |_, window, cx| {
                                let mut map = HashMap::new();
                                for (k, st) in &collected {
                                    map.insert(k.clone(), st.read(cx).value().to_string());
                                }
                                window.close_dialog(cx);
                                submit(map, window, cx);
                            }),
                    ),
            )
    });
}
