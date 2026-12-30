//! Shared native and Wasm Chat / Plan mode toggle for the local composer.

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
    pub(super) fn mode_button(&self, cx: &Context<Self>) -> AnyElement {
        let Some(controls) = self.mode_controls(cx) else {
            return div().into_any_element();
        };
        let colors = ui::colors(cx);
        let (next, enabled, confirm) = match controls.current {
            Mode::Chat => (Mode::Plan, controls.can_plan, controls.can_chat),
            Mode::Plan => (Mode::Chat, controls.can_chat, controls.can_plan),
        };
        let mode_btn = |mode: Mode, enabled: bool| {
            let selected = controls.current == mode;
            let id = controls.id.clone();
            let rev = controls.revision;
            let label = button_a11y(mode, &controls);
            let btn = Button::new(match mode {
                Mode::Chat => "mode-chat",
                Mode::Plan => "mode-plan",
            })
            .small()
            .ghost()
            .when(!enabled, |button| button.text_color(colors.muted))
            .tooltip(label.clone())
            .label(if selected {
                format!("Confirm {}", mode.label())
            } else {
                format!("{} ⇄", controls.current.label())
            })
            .on_click(cx.listener(move |v, event: &gpui::ClickEvent, w, cx| {
                if event.click_count() == 1 {
                    v.choose_mode(&id, rev, mode, w, cx);
                }
            }));

            let label = if selected {
                label
            } else {
                format!("{} mode. {label}", controls.current.label())
            };
            ui::chat_button(btn, label, !enabled)
        };

        let locked = !controls.can_chat && !controls.can_plan;
        let row = h_flex()
            .id("mode-toggle")
            .role(Role::Group)
            .aria_label(row_a11y(&controls))
            // Keep the same focused group when a live turn ends and buttons return.
            .track_focus(&self.mode_focus.clone().tab_stop(locked))
            .focus_visible(|s| s.border_color(colors.accent))
            .gap_1()
            .flex_shrink_0()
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
            .child(mode_btn(next, enabled))
            .when(confirm, |row| row.child(mode_btn(controls.current, true)));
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
            quiet: false,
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
