//! Local Inbox panel shared by native and Wasm: lists pending `chat_question`
//! and `user_request` items, supports session snooze/restore for chat questions,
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
            .partition(|item| !self.inbox.snoozed.contains(*item));

        // An Overview shortcut can target a request far down the list.
        if let Some(id) = &self.inbox.focus_request {
            active.sort_by_key(|i| i.kind != "user_request" || i.id != *id);
        }
        let heading = if !active.is_empty() {
            format!("Inbox ({})", active.len())
        } else {
            "Inbox".into()
        };

        let header = v_flex()
            .flex_shrink_0()
            .max_w(px(640.))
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
                                    .on_click(cx.listener(|v, _, _, cx| v.refresh_inbox(cx))),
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

        let mut list = v_flex().flex_1().min_h_0().max_w(px(640.)).gap_3();

        if active.is_empty() && snoozed.is_empty() {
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
            if !snoozed.is_empty() {
                list = list.child(
                    div()
                        .pt_2()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(colors.muted)
                        .child(format!("Snoozed ({})", snoozed.len())),
                );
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

        v_flex()
            .id("inbox-panel")
            .bg(colors.workspace)
            .text_color(colors.fg)
            .track_focus(&self.picker_focus)
            .flex_1()
            .min_h_0()
            .p_6()
            .gap_3()
            .child(header)
            .child(
                list.overflow_y_scrollbar()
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
        if !is_request {
            let snooze_item = item.clone();
            actions = actions.child(
                Button::new(SharedString::from(format!(
                    "inbox-{}:{key}",
                    if is_snoozed { "restore" } else { "snooze" }
                )))
                .ghost()
                .small()
                .accessibility_label(format!(
                    "{} {a11y}",
                    if is_snoozed { "Restore" } else { "Snooze" }
                ))
                .label(if is_snoozed { "Restore" } else { "Snooze" })
                .on_click(cx.listener(move |view, _, _, cx| {
                    if !view.inbox.contains(&snooze_item) {
                        return;
                    }
                    if is_snoozed {
                        view.inbox.snoozed.retain(|s| s != &snooze_item);
                    } else if !view.inbox.snoozed.contains(&snooze_item) {
                        view.inbox.snoozed.push(snooze_item.clone());
                    }
                    cx.notify();
                })),
            );
        }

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
            card =
                card.child(
                    v_flex()
                        .gap_2()
                        .pt_1()
                        .child(
                            Textarea::new(draft)
                                .aria_label(format!("Reply to {a11y}"))
                                .readonly(this_sending),
                        )
                        .child(
                            h_flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(colored_note(colors.muted, "Enter inserts a new line."))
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
