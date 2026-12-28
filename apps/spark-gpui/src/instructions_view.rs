//! Shared native and Wasm pinned chat instructions editor for local chats.

use crate::graph_view::chat_full;
use crate::instructions::{Action, LIMIT};
use crate::ui::{Colors, colored_heading, colored_note};
use gpui::{AnyElement, Focusable, Hsla, Modifiers};
use gpui_component::{h_flex, v_flex};

use super::*;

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

fn state_badge(c: &Colors, pinned: bool, dirty: bool, busy: bool) -> (Hsla, &'static str) {
    if busy {
        (c.accent, "Saving…")
    } else if dirty {
        (c.warning, "Unsaved changes")
    } else if pinned {
        (c.accent, "Pinned")
    } else {
        (c.muted, "None saved")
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
    pub(super) fn instructions_panel(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some((id, ed)) = self.instructions_editor() else {
            return div().into_any_element();
        };
        let c = ui::colors(cx);
        let status = self.instructions_status(cx);
        let epoch = self.instructions_epoch;
        let busy = ed.busy;
        let over_limit = status.bytes > LIMIT;
        let raw_empty = ed.input.read(cx).value().is_empty();
        let will_clear = status.pinned && status.bytes == 0;
        let chat = chat_full(id, &self.chats, &self.projects);
        let (badge_color, badge_text) = state_badge(&c, status.pinned, status.dirty, busy);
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
                    .child(colored_note(badge_color, badge_text)),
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
        let notice = status
            .notice
            .unwrap_or("Applies to future turns here. Enter adds a line. Ctrl/Cmd+Enter saves.");
        let context = c.section("Target chat", vec![chat.clone(), notice.to_owned()]);
        let editor_card = c.card()
            .flex_shrink_0()
            .child(colored_heading("Instructions", c.muted))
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
                    .child(colored_note(
                        if over_limit { c.error } else { c.muted },
                        byte_counter(status.bytes),
                    ))
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap_1()
                            .child(
                                c.panel_button("instructions-clear", busy || raw_empty)
                                    .ghost()
                                    .xsmall()
                                    .label("Clear")
                                    .accessibility_label(
                                        "Clear draft instructions. Save to clear pinned instructions.",
                                    )
                                    .on_click(on_action(epoch, Action::Clear, cx)),
                            )
                            .child(
                                c.panel_button(
                                    "instructions-revert",
                                    busy || (!status.dirty && status.notice.is_none()),
                                )
                                    .ghost()
                                    .xsmall()
                                    .label("Revert")
                                    .accessibility_label("Revert draft to saved instructions")
                                    .on_click(on_action(epoch, Action::Revert, cx)),
                            )
                            .child(
                                c.panel_button("instructions-save", !status.can_save)
                                    .primary()
                                    .xsmall()
                                    .label(save_text)
                                    .accessibility_label(format!(
                                        "{save_text} pinned instructions for {chat} ({})",
                                        byte_counter(status.bytes)
                                    ))
                                    .on_click(on_action(epoch, Action::Save, cx)),
                            ),
                    ),
            );

        let scroll = window
            .use_state(cx, |_, _| gpui::ScrollHandle::new())
            .read(cx)
            .clone();
        // Tab navigation reveals each control. The textarea also requests a
        // reveal when opened or resized, without a keyboard focus change.
        let reveal = scroll.clone();
        let focus = ed.input.focus_handle(cx);
        let panel = v_flex()
            .on_children_prepainted(move |_, window, _| {
                if focus.is_focused(window) && window.take_autoscroll().is_some() {
                    reveal.scroll_to_bottom();
                    window.request_animation_frame();
                }
            })
            .id("instructions-panel")
            .overflow_y_scroll()
            .track_scroll(&scroll)
            .bg(c.workspace)
            .text_color(c.fg)
            .track_focus(&self.picker_focus)
            .size_full()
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
                    .h_auto()
                    // Keep room for the target even when the panel must scroll.
                    .min_h_24()
                    .min_w_0()
                    .child(context)
                    .overflow_y_scrollbar()
                    .id("instructions-scroll"),
            )
            .child(editor_card);
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(panel)
            .vertical_scrollbar(&scroll)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn tab_reveals_target_and_actions_in_a_short_editor(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let (tx, rx) = std::sync::mpsc::channel();
        let _sub = cx.update(|cx| {
            cx.observe_new::<gpui::ScrollHandle>(move |s, _, _| tx.send(s.clone()).unwrap())
        });
        let window = cx.add_window(|w, cx| {
            let app = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            app.update(cx, |v, cx| {
                let chat = v.chats.entry("a".into()).or_default();
                chat.scope = "workspace".into();
                chat.metadata.revision = 1;
                v.select("a".into(), w, cx);
                v.live = None;
                v.history.generation = Some("one".into());
                v.overview.summaries = true;
                v.open_instructions(w, cx);
            });
            Root::new(app, w, cx)
        });
        let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
        cx.simulate_input("One\nTwo\nThree\nFour\nFive\nSix");
        cx.simulate_window_resize(window.into(), size(px(650.), px(234.)));
        cx.update(|w, cx| _ = w.draw(cx));
        let panel = rx
            .try_iter()
            .find(|s| s.bounds().contains(&gpui::point(px(400.), px(230.))))
            .unwrap();
        let visible = |index| {
            let mut item = panel.bounds_for_item(index).unwrap();
            item.origin += panel.offset();
            assert!(item.size.height > px(0.));
            assert_eq!(item.intersect(&panel.bounds()), item);
        };
        visible(2); // Textarea and actions after resize
        cx.simulate_keystrokes("shift-tab");
        visible(1); // Target chat
        cx.simulate_keystrokes("tab tab tab tab");
        visible(2); // Editor including Save
    }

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

        assert_eq!(save_label(false, false), "Save");
        assert_eq!(save_label(false, true), "Clear & save");
        assert_eq!(save_label(true, true), "Saving…");
    }

    #[gpui::test]
    fn badges_follow_the_theme(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            for mode in [ThemeMode::Dark, ThemeMode::Light] {
                Theme::change(mode, None, cx);
                let c = &ui::colors(cx);
                assert_eq!(state_badge(c, false, false, false), (c.muted, "None saved"));
                assert_eq!(state_badge(c, true, false, false), (c.accent, "Pinned"));
                assert_eq!(
                    state_badge(c, true, true, false),
                    (c.warning, "Unsaved changes")
                );
                assert_eq!(state_badge(c, true, true, true), (c.accent, "Saving…"));
            }
        });
    }
}
