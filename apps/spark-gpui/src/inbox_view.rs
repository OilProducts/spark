//! Local Inbox panel shared by native and Wasm: lists pending `chat_question`
//! and `user_request` items, supports session snooze/restore for chat questions,
//! and provides per-request multiline human replies where Enter inserts a newline.

use crate::attention::AttentionItem;
use gpui::{AnyElement, SharedString};
use gpui_component::{h_flex, v_flex};

use super::*;

const MUTED: u32 = 0xa0a4b2;
const ACCENT: u32 = 0xa6c4ff;
const WARNING: u32 = 0xf5b96b;
const ERROR: u32 = 0xffab99;

fn note(color: u32, text: impl Into<SharedString>) -> impl IntoElement {
    div()
        .text_xs()
        .whitespace_normal()
        .text_color(rgb(color))
        .child(text.into())
}

impl Spark {
    pub(super) fn inbox_panel(&self, cx: &Context<Self>) -> AnyElement {
        let any_sending = self.inbox.sending.is_some();
        let loading = self.inbox.read.is_some();
        let has_failure = self.inbox.failure.is_some();
        let (active, snoozed): (Vec<&AttentionItem>, Vec<&AttentionItem>) = self
            .inbox
            .items
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .partition(|item| !self.inbox.snoozed.contains(*item));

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
                                    .disabled(loading || any_sending || self.disconnected)
                                    .on_click(cx.listener(|v, _, _, cx| v.refresh_inbox(cx))),
                            )
                            .child(
                                Button::new("inbox-close")
                                    .ghost()
                                    .xsmall()
                                    .label("Close")
                                    .disabled(any_sending)
                                    .on_click(cx.listener(|v, _, w, cx| v.close_inbox(w, cx))),
                            ),
                    ),
            )
            .when(self.disconnected, |c| {
                c.child(note(
                    ERROR,
                    "Disconnected from Spark. Inbox status cannot be confirmed until reconnected.",
                ))
            })
            .when_some(self.inbox.failure.as_ref(), |c, f| {
                c.child(note(ERROR, f.clone()))
            })
            .when_some(self.inbox.notice.as_ref(), |c, n| {
                c.child(note(WARNING, n.clone()))
            });

        let mut list = v_flex()
            .id("inbox-list")
            .flex_1()
            .min_h_0()
            .max_w(px(640.))
            .overflow_y_scroll()
            .gap_3();

        if active.is_empty() && snoozed.is_empty() {
            if !has_failure && !self.disconnected {
                list = list.child(note(
                    MUTED,
                    if loading || self.inbox.items.is_none() {
                        "Checking Inbox…"
                    } else {
                        "Nothing is waiting on you."
                    },
                ));
            }
        } else {
            for (ix, item) in active.iter().enumerate() {
                list = list.child(self.render_inbox_row(ix, item, false, cx));
            }
            if !snoozed.is_empty() {
                list = list.child(
                    div()
                        .pt_2()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(MUTED))
                        .child(format!("Snoozed ({})", snoozed.len())),
                );
                for (ix, item) in snoozed.iter().enumerate() {
                    list = list.child(self.render_inbox_row(active.len() + ix, item, true, cx));
                }
            }
        }

        v_flex()
            .id("inbox-panel")
            .track_focus(&self.picker_focus)
            .flex_1()
            .min_h_0()
            .p_6()
            .gap_3()
            .on_key_down(cx.listener(|view, event: &gpui::KeyDownEvent, window, cx| {
                if event.keystroke.key != "escape" || view.inbox.sending.is_some() {
                    return;
                }
                if view.inbox.replying.take().is_some() {
                    view.picker_focus.focus(window, cx);
                    cx.notify();
                } else {
                    view.close_inbox(window, cx);
                }
            }))
            .child(header)
            .child(list)
            .into_any_element()
    }

    fn render_inbox_row(
        &self,
        ix: usize,
        item: &AttentionItem,
        is_snoozed: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let is_request = item.kind == "user_request";
        let any_sending = self.inbox.sending.is_some();
        let this_sending = is_request && self.inbox.sending.as_deref() == Some(item.id.as_str());
        let is_replying = is_request && self.inbox.replying.as_deref() == Some(item.id.as_str());
        let key = format!(
            "{}:{}:{}:{}:{ix}",
            item.kind,
            item.conversation_id.as_deref().unwrap_or(""),
            item.id,
            item.updated_at
        );
        let title = item.display_title();
        let mut meta = item.project_path.clone();
        if let Some(h) = &item.conversation_handle
            && !is_request
        {
            meta = format!("@{h} · {meta}");
        }
        let timestamp = item
            .updated_at
            .trim_end_matches('Z')
            .split('.')
            .next()
            .unwrap_or_default();
        if !timestamp.is_empty() {
            meta.push_str(&format!(" · {} UTC", timestamp.replace('T', " ")));
        }
        let ask = item
            .question
            .as_deref()
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .unwrap_or(if is_request {
                "Waiting for your reply."
            } else {
                "Waiting for your answer in this chat."
            });
        let a11y = format!("{title} · {meta} ({}) · {ask}", item.id);

        let mut actions = h_flex().flex_wrap().gap_2();
        if is_request && !is_replying {
            let reply_item = item.clone();
            actions = actions.child(
                Button::new(SharedString::from(format!("inbox-reply:{key}")))
                    .small()
                    .primary()
                    .disabled(any_sending)
                    .accessibility_label(format!("Reply to {a11y}"))
                    .label("Reply")
                    .on_click(cx.listener(move |view, _, window, cx| {
                        if view.inbox.sending.is_some() || !view.inbox.contains(&reply_item) {
                            return;
                        }
                        view.inbox.notice = None;
                        let draft = view
                            .inbox
                            .drafts
                            .entry(reply_item.id.clone())
                            .or_insert_with(|| {
                                let input = cx.new(|cx| {
                                    TextareaState::new(window, cx)
                                        .placeholder("Write your answer…")
                                        .auto_grow(2, 6)
                                        .submit_on_enter(false)
                                });
                                cx.subscribe(&input, |_, _, ev, cx| {
                                    if matches!(ev, InputEvent::Change) {
                                        cx.notify();
                                    }
                                })
                                .detach();
                                input
                            })
                            .clone();
                        view.inbox.replying = Some(reply_item.id.clone());
                        draft.update(cx, |s, cx| s.focus(window, cx));
                        cx.notify();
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
                    .disabled(any_sending)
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
                .disabled(any_sending)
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
            .bg(rgb(0x26282f))
            .border_1()
            .border_color(rgb(0x424653))
            .child(
                v_flex()
                    .gap_0p5()
                    .child(note(
                        if is_request { ACCENT } else { WARNING },
                        if is_request {
                            "Request for you"
                        } else {
                            "Chat waiting for your answer"
                        },
                    ))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .whitespace_normal()
                            .child(title),
                    )
                    .when(!meta.is_empty(), |col| col.child(note(MUTED, meta))),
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
                                .readonly(any_sending),
                        )
                        .child(
                            h_flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(note(MUTED, "Enter inserts a new line."))
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .child(
                                            Button::new(SharedString::from(format!(
                                                "inbox-cancel:{key}"
                                            )))
                                            .ghost()
                                            .small()
                                            .disabled(any_sending)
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
