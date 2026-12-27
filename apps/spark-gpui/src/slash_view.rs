//! Shared native and Wasm slash command picker button and list for the local composer.

use crate::graph_view::{ACCENT, BORDER, MUTED, SURFACE};
use crate::slash::Command;
use gpui::{AnyElement, MouseButton, Role};
use gpui_component::v_flex;

use super::*;

const ACTIVE_BG: u32 = 0x2d3345;
const HOVER_BG: u32 = 0x272a34;
const TEXT: u32 = 0xeaeaf0;
const HINT: &str = "↑ ↓ to choose · Tab to insert · Esc to close";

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
        let active = active_index(self.slash.index, matches.len());
        let epoch = self.slash.epoch;

        v_flex()
            .id("slash-panel")
            .min_h_0()
            .h(px((48. + 64. * matches.len() as f32).min(300.)))
            .mx_6()
            .mb_2()
            .px_2()
            .py_1()
            .gap_1()
            .rounded_xl()
            .bg(rgb(SURFACE))
            .border_1()
            .border_color(rgb(BORDER))
            .on_mouse_down(MouseButton::Left, |_, w, _| w.prevent_default())
            .child(
                div()
                    .flex_shrink_0()
                    .px_2()
                    .text_xs()
                    .whitespace_normal()
                    .text_color(rgb(MUTED))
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
                        div()
                            .id(("slash-option", ix))
                            .role(Role::ListBoxOption)
                            .aria_label(option_a11y(cmd, selected))
                            .aria_selected(selected)
                            .flex_shrink_0()
                            .w_full()
                            .min_w_0()
                            .px_2()
                            .py_1()
                            .rounded_lg()
                            .border_1()
                            .border_color(gpui::transparent_black())
                            .when(selected, |s| s.border_color(rgb(ACCENT)).bg(rgb(ACTIVE_BG)))
                            .hover(|s| s.bg(rgb(if selected { ACTIVE_BG } else { HOVER_BG })))
                            .cursor_pointer()
                            .on_mouse_down(MouseButton::Left, |_, w, _| w.prevent_default())
                            .on_click(cx.listener(move |v, event: &gpui::ClickEvent, w, cx| {
                                if event.click_count() == 1 {
                                    v.insert_slash(epoch, cmd, w, cx);
                                }
                            }))
                            .child(
                                div()
                                    .min_w_0()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .whitespace_normal()
                                    .text_color(rgb(if selected { ACCENT } else { TEXT }))
                                    .child(cmd.usage),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .text_xs()
                                    .whitespace_normal()
                                    .text_color(rgb(MUTED))
                                    .child(cmd.description),
                            )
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
