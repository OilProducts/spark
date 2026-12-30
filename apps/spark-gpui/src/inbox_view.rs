//! The native and Wasm Inbox lists pending `chat_question`
//! and `user_request` items, supports local snooze/restore,
//! and provides per-request multiline human replies where Enter inserts a newline.

use crate::attention::AttentionItem;
use crate::ui::colored_note;
use gpui::{AnyElement, SharedString};
use gpui_component::{h_flex, scroll::ScrollableElement as _, v_flex};

use super::*;

impl Spark {
    pub(super) fn inbox_panel(&self, cx: &Context<Self>) -> AnyElement {
        let colors = ui::colors(cx);
        let loading = self.inbox.read.is_some();
        let has_failure = self.inbox.failure.is_some();
        let (mut active, snoozed): (Vec<&AttentionItem>, Vec<&AttentionItem>) = self
            .inbox
            .items
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .partition(|item| !self.reads.is_snoozed(item));

        // An Overview shortcut can target a request far down the list.
        if let Some(id) = &self.inbox.focus_request {
            active.sort_by_key(|i| i.kind != "user_request" || i.id != *id);
        }
        let pending = active.len() + self.trigger_problem_count();
        let heading = if pending > 0 {
            format!("Inbox ({pending})")
        } else {
            "Inbox".into()
        };

        let header = v_flex()
            .flex_shrink_0()
            .gap_2()
            .child(
                h_flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(heading),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .child(
                                Button::new("inbox-refresh")
                                    .ghost()
                                    .xsmall()
                                    .label(if loading { "Refreshing…" } else { "Refresh" })
                                    .disabled(loading || self.disconnected)
                                    .on_click(cx.listener(|v, _, _, cx| {
                                        v.refresh_inbox(cx);
                                        v.refresh_triggers(cx);
                                    })),
                            )
                            .child(
                                Button::new("inbox-close")
                                    .ghost()
                                    .xsmall()
                                    .label("Close")
                                    .on_click(cx.listener(|v, _, w, cx| v.close_inbox(w, cx))),
                            ),
                    ),
            )
            .when(self.disconnected, |c| {
                c.child(colored_note(
                    colors.error,
                    "Disconnected from Spark. Inbox status cannot be confirmed until reconnected.",
                ))
            })
            .when_some(self.inbox.failure.as_ref(), |c, f| {
                c.child(colored_note(colors.error, f.clone()))
            })
            .when_some(self.inbox.notice.as_ref(), |c, n| {
                c.child(colored_note(colors.warning, n.clone()))
            });

        let mut list = v_flex().w_full().gap_2();
        if let Some(message) = self.triggers.status() {
            list = list.child(colored_note(colors.muted, message));
        }

        if pending == 0 && snoozed.is_empty() {
            if !has_failure && !self.disconnected {
                list = list.child(colored_note(
                    colors.muted,
                    if loading || self.inbox.items.is_none() {
                        "Checking Inbox…"
                    } else {
                        "Nothing is waiting on you."
                    },
                ));
            }
        } else {
            for (ix, item) in active.iter().enumerate() {
                list = list.child(self.render_inbox_row(ix, item, false, &colors, cx));
            }
            for (ix, trigger) in self.triggers.items.iter().enumerate() {
                let Some(problem) = trigger.problem else {
                    continue;
                };
                let key = trigger.key.clone();
                let title = format!("Trigger · {problem} · Inspect →");
                let meta = format!("{} · {}", key.0, key.1);
                list =
                    list.child(
                        colors
                            .card_btn(format!("inbox-trigger:{ix}"), false)
                            .debug_selector(|| "inbox-trigger".into())
                            .accessibility_label(format!("{title} · {} · {meta}", trigger.title))
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.open_triggers(Some(key.clone()), w, cx)
                            }))
                            .child(
                                v_flex()
                                    .w_full()
                                    .gap_1()
                                    .child(colored_note(colors.error, title))
                                    .child(
                                        div()
                                            .text_sm()
                                            .whitespace_normal()
                                            .child(trigger.title.clone()),
                                    )
                                    .child(colored_note(colors.muted, meta)),
                            ),
                    );
            }
            // Invalid definitions have no inspectable record. Never show raw diagnostic text.
            let invalid = self.triggers.invalid.len();
            if invalid > 0 {
                let label = format!("Invalid or unreadable triggers ({invalid}) · Inspect →");
                list = list.child(
                    colors
                        .card_btn("inbox-invalid".into(), false)
                        .accessibility_label(label.clone())
                        .child(colored_note(colors.warning, label))
                        .on_click(cx.listener(|v, _, w, cx| v.open_triggers(None, w, cx))),
                );
            }
            if !snoozed.is_empty() {
                let expanded = self.inbox.show_snoozed;
                let verb = if expanded { "Hide" } else { "Show" };
                let replying = snoozed.iter().any(|i| {
                    i.kind == "user_request" && Some(&i.id) == self.inbox.replying.as_ref()
                });
                list = list.child(
                    Button::new("inbox-snoozed")
                        .debug_selector(|| "inbox-snoozed".into())
                        .ghost()
                        .small()
                        .aria_expanded(expanded)
                        .label(format!("{verb} snoozed ({})", snoozed.len()))
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.inbox.show_snoozed = !expanded;
                            if expanded && replying {
                                v.inbox.replying = None;
                            }
                            cx.notify();
                        })),
                );
                if expanded {
                    for (ix, item) in snoozed.iter().enumerate() {
                        list = list.child(self.render_inbox_row(
                            active.len() + ix,
                            item,
                            true,
                            &colors,
                            cx,
                        ));
                    }
                }
            }
        }

        v_flex()
            .id("inbox-panel")
            .bg(colors.workspace)
            .text_color(colors.fg)
            .flex_initial()
            .min_h_0()
            .p_3()
            .gap_3()
            .child(header)
            .child(
                div()
                    .flex_initial()
                    .min_h_0()
                    .child(list)
                    .overflow_y_scrollbar()
                    .id(if self.inbox.focus_request.is_some() {
                        "inbox-target"
                    } else {
                        "inbox-list"
                    }),
            )
            .into_any_element()
    }

    fn render_inbox_row(
        &self,
        ix: usize,
        item: &AttentionItem,
        is_snoozed: bool,
        colors: &ui::Colors,
        cx: &Context<Self>,
    ) -> AnyElement {
        let is_request = item.kind == "user_request";
        let this_sending = is_request && self.inbox.sending.contains(&item.id);
        let is_replying = is_request && self.inbox.replying.as_deref() == Some(item.id.as_str());
        let key = item.key(ix);
        let title = item.display_title();
        let meta = item.metadata();
        let ask = item.ask();
        let a11y = format!("{title} · {meta} ({}) · {ask}", item.id);

        let mut actions = h_flex().flex_wrap().gap_2();
        if is_request && self.api.remote.is_some() {
            actions = actions.child(colored_note(colors.muted, "Reply on that machine."));
        } else if is_request && !is_replying {
            let reply_item = item.clone();
            actions = actions.child(
                Button::new(SharedString::from(format!("inbox-reply:{key}")))
                    .small()
                    .primary()
                    .disabled(this_sending)
                    .accessibility_label(format!("Reply to {a11y}"))
                    .label(if this_sending { "Sending…" } else { "Reply" })
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.begin_reply(&reply_item, window, cx);
                    })),
            );
        }
        if item.conversation_id.is_some() {
            let open_item = item.clone();
            actions = actions.child(
                Button::new(SharedString::from(format!("inbox-open:{key}")))
                    .small()
                    .when(is_request || is_snoozed, |b| b.ghost())
                    .when(!is_request && !is_snoozed, |b| b.primary())
                    .accessibility_label(format!("Open chat for {a11y}"))
                    .label("Open chat")
                    .on_click(
                        cx.listener(move |v, _, w, cx| v.open_inbox_source(&open_item, w, cx)),
                    ),
            );
        }
        let snooze_item = item.clone();
        let label = if is_snoozed { "Restore" } else { "Snooze" };
        actions = actions.child(
            Button::new(SharedString::from(format!("inbox-{label}:{key}")))
                .ghost()
                .small()
                .disabled(!self.overview.summaries || this_sending)
                .accessibility_label(format!("{label} {a11y}"))
                .label(label)
                .on_click(cx.listener(move |view, _, w, cx| {
                    if !view.inbox.contains(&snooze_item) {
                        return;
                    }
                    if !is_snoozed
                        && is_request
                        && view.inbox.replying.as_ref() == Some(&snooze_item.id)
                    {
                        view.inbox.replying = None;
                        view.picker_focus.focus(w, cx);
                    }
                    view.reads.snooze(&view.api, &snooze_item, !is_snoozed);
                    cx.notify();
                })),
        );

        let mut card = v_flex()
            .id(SharedString::from(format!("inbox-row:{key}")))
            .gap_2()
            .p_3()
            .rounded_xl()
            .bg(colors.composer)
            .border_1()
            .border_color(colors.border)
            .child(
                v_flex()
                    .gap_0p5()
                    .child(if is_request {
                        colored_note(colors.accent, "Request for you")
                    } else {
                        colored_note(colors.warning, "Chat waiting for your answer")
                    })
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .whitespace_normal()
                            .child(title),
                    )
                    .when(!meta.is_empty(), |col| {
                        col.child(colored_note(colors.muted, meta))
                    }),
            )
            .child(div().text_sm().whitespace_normal().child(ask.to_owned()))
            .child(actions);

        if is_replying && let Some(draft) = self.inbox.drafts.get(&item.id) {
            let blank = draft.read(cx).value().trim().is_empty();
            let send_disabled = blank || self.disconnected || !self.inbox.can_answer(item);
            let send_item = item.clone();
            let shortcut_item = item.clone();
            card =
                card.child(
                    v_flex()
                        .gap_2()
                        .pt_1()
                        .child(
                            div()
                                .capture_key_down(cx.listener(
                                    move |v, e: &gpui::KeyDownEvent, w, cx| {
                                        let mods = e.keystroke.modifiers;
                                        if e.keystroke.key == "enter"
                                            && (mods.control || mods.platform)
                                            && !mods.shift
                                            && !mods.alt
                                            && !keys::composing(w, cx)
                                        {
                                            w.prevent_default();
                                            cx.stop_propagation();
                                            if !e.is_held && v.keys.first_enter(cx) {
                                                v.answer_inbox_request(&shortcut_item, cx);
                                            }
                                        }
                                    },
                                ))
                                .child(
                                    Textarea::new(draft)
                                        .aria_label(format!("Reply to {a11y}"))
                                        .readonly(this_sending),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(colored_note(colors.muted, "Ctrl/Cmd+Enter to send"))
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .child(
                                            Button::new(SharedString::from(format!(
                                                "inbox-cancel:{key}"
                                            )))
                                            .ghost()
                                            .small()
                                            .accessibility_label(format!("Cancel reply to {a11y}"))
                                            .label("Cancel")
                                            .on_click(cx.listener(|v, _, w, cx| {
                                                v.inbox.replying = None;
                                                v.picker_focus.focus(w, cx);
                                                cx.notify();
                                            })),
                                        )
                                        .child(
                                            Button::new(SharedString::from(format!(
                                                "inbox-send:{key}"
                                            )))
                                            .primary()
                                            .small()
                                            .disabled(send_disabled)
                                            .accessibility_label(format!("Send reply to {a11y}"))
                                            .label(if this_sending {
                                                "Sending…"
                                            } else {
                                                "Send reply"
                                            })
                                            .on_click(cx.listener(move |v, _, _, cx| {
                                                v.answer_inbox_request(&send_item, cx);
                                            })),
                                        ),
                                ),
                        ),
                );
        }
        card.into_any_element()
    }
}
