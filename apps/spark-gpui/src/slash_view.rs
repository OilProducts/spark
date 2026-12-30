//! Shared native and Wasm slash command picker button and list for the local composer.

use crate::slash::Command;
use gpui::{AnyElement, MouseButton, Role};
use gpui_component::v_flex;

use super::*;

const HINT: &str = "↑ ↓ to choose · Tab to insert · Esc to close";

fn group(name: &str) -> &'static str {
    match name {
        "/new" | "/fork" | "/handoff" | "/recap" | "/compact" | "/rename" => "Conversation",
        "/model" | "/effort" | "/instructions" | "/context" | "/usage" => "Settings",
        "/help" | "/skills" | "/agents" | "/status" => "Explore",
        _ => "Work",
    }
}

fn active_index(index: usize, len: usize) -> usize {
    index.min(len.saturating_sub(1))
}

fn option_a11y(cmd: &Command, selected: bool) -> String {
    if selected {
        format!("{}, selected. {}", cmd.usage, cmd.description)
    } else {
        format!("{}. {}", cmd.usage, cmd.description)
    }
}

impl Spark {
    pub(super) fn slash_button(&self, cx: &Context<Self>) -> AnyElement {
        let epoch = self.slash.epoch;
        let btn = Button::new("slash-commands")
            .small()
            .label("/")
            .accessibility_label("Slash commands")
            .aria_expanded(self.slash.open)
            .disabled(!self.slash_enabled(cx))
            .on_click(cx.listener(move |v, event: &gpui::ClickEvent, w, cx| {
                if event.click_count() == 1 {
                    v.toggle_slash(epoch, w, cx);
                }
            }));
        if self.slash.open {
            btn.primary().into_any_element()
        } else {
            btn.ghost().into_any_element()
        }
    }

    pub(super) fn slash_panel(&self, cx: &Context<Self>) -> AnyElement {
        if !self.slash.open {
            return div().into_any_element();
        }
        let matches = self.slash_matches(cx);
        if matches.is_empty() {
            return div().into_any_element();
        }
        let colors = ui::colors(cx);
        let active = active_index(self.slash.index, matches.len());
        let epoch = self.slash.epoch;

        let mut previous = "";
        v_flex()
            .id("slash-panel")
            .absolute()
            .bottom(gpui::relative(1.))
            .left_4()
            .right_4()
            .occlude()
            .shadow_lg()
            .on_key_down(cx.listener(|v, e: &gpui::KeyDownEvent, w, cx| {
                if e.keystroke.key == "escape" {
                    v.slash.reset(false);
                    v.return_from_panel(w, cx);
                    cx.stop_propagation();
                }
            }))
            .min_h_0()
            .h(px((48. + 64. * matches.len() as f32).min(300.)))
            .mb_2()
            .px_2()
            .py_1()
            .gap_1()
            .rounded_xl()
            .bg(colors.composer)
            .border_1()
            .border_color(colors.border)
            .on_mouse_down(MouseButton::Left, |_, w, _| w.prevent_default())
            .child(
                div()
                    .flex_shrink_0()
                    .px_2()
                    .text_xs()
                    .whitespace_normal()
                    .text_color(colors.muted)
                    .child(if self.completion(cx).is_some() {
                        HINT
                    } else {
                        "Tab to insert · Esc to close"
                    }),
            )
            .child(
                // Direct children under track_scroll keep ScrollHandle::scroll_to_item accurate.
                div()
                    .id("slash-options")
                    .role(Role::ListBox)
                    .aria_label("Slash commands")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .gap_1()
                    .overflow_y_scroll()
                    .track_scroll(&self.slash.scroll)
                    .children(matches.into_iter().enumerate().map(|(ix, cmd)| {
                        let selected = ix == active;
                        let label = group(cmd.name);
                        let heading = label != previous;
                        previous = label;
                        div()
                            .flex()
                            .flex_col()
                            .flex_shrink_0()
                            .when(heading, |row| {
                                row.child(
                                    div()
                                        .px_2()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(colors.muted)
                                        .child(label),
                                )
                            })
                            .child(ui::base_button(
                                gpui_base::Button::new(("slash-option", ix))
                                    .role(Role::ListBoxOption)
                                    .tab_stop(false)
                                    .flex_col()
                                    .items_start()
                                    .line_height(gpui::relative(1.45))
                                    .aria_selected(selected)
                                    .flex_shrink_0()
                                    .w_full()
                                    .min_w_0()
                                    .px_2()
                                    .py_1()
                                    .rounded_lg()
                                    .border_1()
                                    .border_color(gpui::transparent_black())
                                    .when(selected, |s| {
                                        s.border_color(colors.accent).bg(colors.selected)
                                    })
                                    .hover(|s| if selected { s } else { s.bg(colors.hover) })
                                    .cursor_pointer()
                                    .on_mouse_down(MouseButton::Left, |_, w, _| w.prevent_default())
                                    .on_click(cx.listener(
                                        move |v, event: &gpui::ClickEvent, w, cx| {
                                            if event.click_count() == 1 {
                                                v.insert_slash(epoch, cmd, w, cx);
                                            }
                                        },
                                    ))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .whitespace_normal()
                                            .text_color(if selected {
                                                colors.accent
                                            } else {
                                                colors.fg
                                            })
                                            .child(cmd.usage),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .text_xs()
                                            .whitespace_normal()
                                            .text_color(colors.muted)
                                            .child(cmd.description),
                                    ),
                                format!("{label} · {}", option_a11y(cmd, selected)),
                            ))
                    })),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_index_clamps_and_option_labels_include_selection_usage_and_purpose() {
        assert_eq!(active_index(0, 3), 0);
        assert_eq!(active_index(2, 3), 2);
        assert_eq!(active_index(9, 3), 2);
        assert_eq!(active_index(4, 0), 0);

        let cmd = Command {
            name: "/plan",
            usage: "/plan [message]",
            description: "Switch to Plan mode and optionally send a message.",
        };
        assert_eq!(
            option_a11y(&cmd, true),
            "/plan [message], selected. Switch to Plan mode and optionally send a message."
        );
        assert_eq!(
            option_a11y(&cmd, false),
            "/plan [message]. Switch to Plan mode and optionally send a message."
        );
    }
}
