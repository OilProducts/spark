//! Shared native and Wasm pinned chat instructions editor for local chats.

use crate::graph_view::{ACCENT, MUTED, WARNING, chat_full, note};
use crate::instructions::{Action, LIMIT};
use crate::triggers_view::{card, heading, section};
use gpui::{AnyElement, Modifiers};
use gpui_component::{h_flex, v_flex};

use super::*;

const ERROR: u32 = 0xffab99;

fn on_action(
    epoch: u64,
    action: Action,
    cx: &Context<Spark>,
) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static {
    cx.listener(move |v, event: &gpui::ClickEvent, w, cx| {
        if event.click_count() == 1 {
            v.instructions_action(epoch, action, w, cx);
        }
    })
}

fn shortcut(key: &str, mods: Modifiers, is_held: bool) -> Option<Action> {
    if is_held {
        return None;
    }
    if key == "escape" && !mods.modified() {
        Some(Action::Done)
    } else if key == "enter" && (mods.control || mods.platform) && !mods.alt && !mods.shift {
        Some(Action::Save)
    } else {
        None
    }
}

fn byte_counter(bytes: usize) -> String {
    format!("{bytes} B / {} KiB", LIMIT / 1024)
}

fn state_badge(pinned: bool, dirty: bool, busy: bool) -> (u32, &'static str) {
    if busy {
        (ACCENT, "Saving…")
    } else if dirty {
        (WARNING, "Unsaved changes")
    } else if pinned {
        (ACCENT, "Pinned")
    } else {
        (MUTED, "None saved")
    }
}

fn save_label(busy: bool, will_clear: bool) -> &'static str {
    if busy {
        "Saving…"
    } else if will_clear {
        "Clear & save"
    } else {
        "Save"
    }
}

impl Spark {
    pub(super) fn instructions_panel(&self, cx: &Context<Self>) -> AnyElement {
        let Some((id, ed)) = self.instructions_editor() else {
            return div().into_any_element();
        };
        let status = self.instructions_status(cx);
        let epoch = self.instructions_epoch;
        let busy = ed.busy;
        let over_limit = status.bytes > LIMIT;
        let raw_empty = ed.input.read(cx).value().is_empty();
        let will_clear = status.pinned && status.bytes == 0;
        let chat = chat_full(id, &self.chats, &self.projects);
        let (badge_color, badge_text) = state_badge(status.pinned, status.dirty, busy);
        let save_text = save_label(busy, will_clear);

        let header = h_flex()
            .flex_shrink_0()
            .flex_wrap()
            .w_full()
            .items_center()
            .justify_between()
            .gap_1p5()
            .child(
                h_flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Pinned instructions"),
                    )
                    .child(note(badge_color, badge_text)),
            )
            .child(
                Button::new("instructions-done")
                    .ghost()
                    .xsmall()
                    .label("Done")
                    .accessibility_label("Done editing pinned instructions. Unsaved draft is kept.")
                    .on_click(on_action(epoch, Action::Done, cx)),
            );

        // Keep the caret and actions visible even when a long path or a live
        // conflict expands the target card at the minimum window size.
        let context =
            section(
                "Target chat",
                vec![chat.clone(), status.notice.unwrap_or(
            "Applies to future turns here. Enter adds a line. Ctrl/Cmd+Enter saves."
        ).to_owned()],
            );
        let editor_card = card()
            .flex_shrink_0()
            .child(heading("Instructions", MUTED))
            .child(
                Textarea::new(&ed.input)
                    .aria_label(format!("Pinned instructions for {chat} · {badge_text} · {}", byte_counter(status.bytes)))
                    .readonly(busy),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(note(
                        if over_limit { ERROR } else { MUTED },
                        byte_counter(status.bytes),
                    ))
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap_1()
                            .child(
                                Button::new("instructions-clear")
                                    .ghost()
                                    .xsmall()
                                    .label("Clear")
                                    .accessibility_label(
                                        "Clear draft instructions. Save to clear pinned instructions.",
                                    )
                                    .disabled(busy || raw_empty)
                                    .on_click(on_action(epoch, Action::Clear, cx)),
                            )
                            .child(
                                Button::new("instructions-revert")
                                    .ghost()
                                    .xsmall()
                                    .label("Revert")
                                    .accessibility_label("Revert draft to saved instructions")
                                    .disabled(busy || (!status.dirty && status.notice.is_none()))
                                    .on_click(on_action(epoch, Action::Revert, cx)),
                            )
                            .child(
                                Button::new("instructions-save")
                                    .primary()
                                    .xsmall()
                                    .label(save_text)
                                    .accessibility_label(format!(
                                        "{save_text} pinned instructions for {chat} ({})",
                                        byte_counter(status.bytes)
                                    ))
                                    .disabled(!status.can_save)
                                    .on_click(on_action(epoch, Action::Save, cx)),
                            ),
                    ),
            );

        v_flex()
            .id("instructions-panel")
            .track_focus(&self.picker_focus)
            .flex_1()
            .min_h_0()
            .min_w_0()
            .p_3()
            .gap_2p5()
            .capture_key_down(cx.listener(move |v, event: &gpui::KeyDownEvent, w, cx| {
                if let Some(action) = shortcut(
                    &event.keystroke.key,
                    event.keystroke.modifiers,
                    event.is_held,
                ) {
                    w.prevent_default();
                    cx.stop_propagation();
                    v.instructions_action(epoch, action, w, cx);
                }
            }))
            .child(header)
            .child(
                div()
                    .min_h_0()
                    .min_w_0()
                    .id("instructions-scroll")
                    .overflow_y_scroll()
                    .child(context),
            )
            .child(editor_card)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_handle_escape_and_ctrl_or_cmd_enter_without_blocking_plain_enter() {
        let plain = Modifiers::default();
        let ctrl = Modifiers {
            control: true,
            ..Default::default()
        };
        let cmd = Modifiers {
            platform: true,
            ..Default::default()
        };
        let shift = Modifiers {
            shift: true,
            ..Default::default()
        };
        let ctrl_shift = Modifiers {
            control: true,
            shift: true,
            ..Default::default()
        };

        assert!(matches!(
            shortcut("escape", plain, false),
            Some(Action::Done)
        ));
        assert!(shortcut("escape", plain, true).is_none());
        assert!(shortcut("escape", ctrl, false).is_none());

        assert!(matches!(shortcut("enter", ctrl, false), Some(Action::Save)));
        assert!(matches!(shortcut("enter", cmd, false), Some(Action::Save)));
        assert!(shortcut("enter", ctrl, true).is_none());
        assert!(shortcut("enter", plain, false).is_none());
        assert!(shortcut("enter", shift, false).is_none());
        assert!(shortcut("enter", ctrl_shift, false).is_none());
    }

    #[test]
    fn byte_counter_and_state_labels_stay_clear_and_private() {
        assert_eq!(byte_counter(0), "0 B / 32 KiB");
        assert_eq!(byte_counter(512), "512 B / 32 KiB");
        assert_eq!(byte_counter(LIMIT), "32768 B / 32 KiB");
        assert_eq!(byte_counter(LIMIT + 1), "32769 B / 32 KiB");

        assert_eq!(state_badge(false, false, false), (MUTED, "None saved"));
        assert_eq!(state_badge(true, false, false), (ACCENT, "Pinned"));
        assert_eq!(state_badge(true, true, false), (WARNING, "Unsaved changes"));
        assert_eq!(state_badge(true, true, true), (ACCENT, "Saving…"));

        assert_eq!(save_label(false, false), "Save");
        assert_eq!(save_label(false, true), "Clear & save");
        assert_eq!(save_label(true, true), "Saving…");
    }
}
