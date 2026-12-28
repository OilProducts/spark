//! Shared native and Wasm Chat / Plan mode row for the local composer.

use crate::mode::{Controls, Mode};
use gpui::{AnyElement, Role};
use gpui_base::A11yDisabledExt as _;
use gpui_component::h_flex;

use super::*;

fn hint_text(controls: &Controls) -> &str {
    controls.hint.as_deref().unwrap_or(match controls.current {
        Mode::Chat => "/plan or /chat [message]",
        Mode::Plan => "Ask for a plan before edits",
    })
}

fn button_a11y(mode: Mode, controls: &Controls) -> String {
    let selected = controls.current == mode;
    let enabled = match mode {
        Mode::Chat => controls.can_chat,
        Mode::Plan => controls.can_plan,
    };
    let label = mode.label();
    let hint = hint_text(controls);
    match (selected, enabled) {
        (true, true) => format!("{label} mode, selected. Confirm {label}. {hint}"),
        (true, false) => format!("{label} mode, selected. {hint}"),
        (false, true) => format!("Switch to {label} mode. {hint}"),
        (false, false) => format!("{label} mode, unavailable. {hint}"),
    }
}

fn row_a11y(controls: &Controls) -> String {
    format!(
        "Mode: {}. {}",
        controls.current.label(),
        hint_text(controls)
    )
}

impl Spark {
    pub(super) fn mode_row(&self, cx: &Context<Self>) -> AnyElement {
        let Some(controls) = self.mode_controls(cx) else {
            return div().into_any_element();
        };
        let colors = ui::composer_colors(cx);
        let hint = hint_text(&controls);
        let hint_color = if controls.hint.is_some() {
            colors.warning
        } else {
            colors.muted
        };

        let mode_btn = |mode: Mode, enabled: bool| {
            let selected = controls.current == mode;
            if selected && !enabled {
                return div()
                    .text_xs()
                    .px_1()
                    .rounded_md()
                    .bg(colors.accent)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors.on_accent)
                    .child(format!("✓ {}", mode.label()))
                    .into_any_element();
            }
            let id = controls.id.clone();
            let rev = controls.revision;
            let btn = Button::new(match mode {
                Mode::Chat => "mode-chat",
                Mode::Plan => "mode-plan",
            })
            .xsmall()
            .label(if selected {
                format!("✓ {}", mode.label())
            } else {
                mode.label().into()
            })
            .accessibility_label(button_a11y(mode, &controls))
            .disabled(!enabled)
            .on_click(cx.listener(move |v, event: &gpui::ClickEvent, w, cx| {
                if event.click_count() == 1 {
                    v.choose_mode(&id, rev, mode, w, cx);
                }
            }));
            if selected { btn.primary() } else { btn.ghost() }.into_any_element()
        };

        let locked = !controls.can_chat && !controls.can_plan;
        let row = h_flex()
            .id("mode-row")
            .role(Role::Group)
            .aria_label(row_a11y(&controls))
            // Keep the same focused group when a live turn ends and buttons return.
            .track_focus(&self.mode_focus.clone().tab_stop(locked))
            .focus_visible(|s| s.border_color(colors.accent))
            .flex_wrap()
            .w_full()
            .min_w_0()
            .items_center()
            .gap_x_2()
            .gap_y_1()
            .pb_2()
            .mb_1()
            .border_b_1()
            .border_color(colors.border)
            .on_key_down(cx.listener(|v, event: &gpui::KeyDownEvent, w, cx| {
                if !event.is_held
                    && event.keystroke.key == "escape"
                    && !event.keystroke.modifiers.modified()
                {
                    w.prevent_default();
                    cx.stop_propagation();
                    v.composer.update(cx, |s, cx| s.focus(w, cx));
                }
            }))
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors.muted)
                            .child("Mode"),
                    )
                    .child(mode_btn(Mode::Chat, controls.can_chat))
                    .child(mode_btn(Mode::Plan, controls.can_plan)),
            )
            .child(
                div()
                    .min_w_0()
                    .max_w_full()
                    .text_xs()
                    .whitespace_normal()
                    .text_color(hint_color)
                    .child(hint.to_owned()),
            );
        row.a11y_disabled(false).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_expose_current_choice_and_available_actions() {
        let mut row = Controls {
            id: "east".into(),
            revision: 3,
            current: Mode::Plan,
            can_chat: true,
            can_plan: false,
            hint: None,
        };
        assert_eq!(row_a11y(&row), "Mode: Plan. Ask for a plan before edits");
        assert!(button_a11y(Mode::Chat, &row).starts_with("Switch to Chat"));
        row.hint = Some("Review the draft.".into());
        row.can_plan = true;
        assert_eq!(
            button_a11y(Mode::Plan, &row),
            "Plan mode, selected. Confirm Plan. Review the draft."
        );
        row.can_plan = false;
        row.current = Mode::Chat;
        assert!(button_a11y(Mode::Plan, &row).starts_with("Plan mode, unavailable"));
    }
}
