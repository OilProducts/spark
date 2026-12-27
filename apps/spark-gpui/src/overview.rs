//! The landing page shares the live summaries and Inbox with the chat view.
use super::*;
use attention::AttentionItem;

#[derive(Default)]
pub(super) struct Overview {
    pub open: bool,
    pub choosing: bool,
    pub expanded: bool,
    pub resume_board: bool,
    pub summaries: bool,
    pub seen: Vec<AttentionItem>,
}

impl Overview {
    // An ID and timestamp alone can repeat in different chats in the same second.
    fn unread(&mut self, inbox: &attention::Inbox, visible: bool) -> bool {
        let Some(items) = &inbox.items else {
            return false;
        };
        let mut active = items.iter().filter(|i| !inbox.snoozed.contains(i));
        if visible {
            if !self.seen.iter().eq(active.clone()) {
                self.seen = active.cloned().collect();
            }
            false
        } else {
            active.any(|item| !self.seen.contains(item))
        }
    }
}

impl Spark {
    pub(super) fn overview_visible(&self) -> bool {
        self.harnesses.is_none()
            && self.adding.is_none()
            && self.usage.is_none()
            && self.overview.open
            && !self.triggers.open
            && !self.graph.open
            && !self.inbox.open
            && !self.board.open
            && self.target.is_none()
            && self.auth.is_none()
            && self.picker.is_none()
    }

    pub(super) fn overview_button(&mut self, cx: &mut Context<Self>) -> Button {
        let visible = self.overview_visible();
        let unread = self
            .overview
            .unread(&self.inbox, visible && !self.overview.choosing);
        Button::new("overview")
            .w_full()
            .small()
            .label(if unread {
                "●  Overview · New"
            } else {
                "Overview"
            })
            .accessibility_label(if unread {
                "Overview, new attention"
            } else {
                "Overview"
            })
            .aria_selected(visible)
            .disabled(self.sending || self.action_pending)
            .on_click(cx.listener(|v, _, w, cx| v.open_overview(w, cx)))
    }

    pub(super) fn open_overview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sending || self.action_pending {
            return;
        }
        self.leave_chat_tools();
        if self.board.open {
            self.overview.resume_board = true;
            self.board.hide();
        }
        self.schedule.leave(cx);
        self.triggers.open = false;
        self.graph.open = false;
        self.inbox.open = false;
        self.inbox.replying = None;
        self.clear_management();
        self.close_models(cx);
        self.auth = None;
        self.overview.open = true;
        self.overview.choosing = false;
        self.picker_focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn overview_status(&self) -> Option<&'static str> {
        if self.disconnected {
            Some("Disconnected. Refresh to reconnect. Shown activity may be out of date.")
        } else if self.project_error.is_some() {
            Some("Could not check projects. Refresh to try again.")
        } else if self.inbox.failure.is_some() {
            Some("Could not check Inbox. Refresh to try again.")
        } else if !self.overview.summaries
            || self.project_list.is_some()
            || self.projects.is_empty()
            || self.inbox.items.is_none()
            || self.inbox.read.is_some()
        {
            Some("Checking activity…")
        } else {
            self.triggers.status().or_else(|| self.peer_status())
        }
    }

    pub(super) fn refresh_overview(&mut self, cx: &mut Context<Self>) {
        if !self.preferences.saving {
            self.preferences.notice = None;
        }
        self.load_preferences(cx);
        self.load_settings(cx);
        if !self.disconnected && self.overview.summaries {
            self.refresh_triggers(cx);
        }
        self.refresh_graph(cx);
    }

    pub(super) fn overview_chat(
        &mut self,
        id: String,
        path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.overview_visible() && self.chats.get(&id).is_some_and(|c| c.project_path == path) {
            self.sidebar.reveal(&path);
            self.select(id, window, cx);
        }
    }

    pub(super) fn overview_item(
        &mut self,
        item: &AttentionItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.overview_visible()
            || self.sending
            || self.action_pending
            || self.inbox.sending.is_some()
            || !self.inbox.contains(item)
            || self.inbox.snoozed.contains(item)
        {
            return;
        }
        if item.kind == "user_request" {
            self.open_inbox(window, cx);
            self.inbox.focus_reply = true;
            self.begin_reply(item, window, cx);
        } else {
            self.open_inbox_source(item, window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_attention_distinguishes_chats_and_ignores_snoozed_prompts() {
        let mut overview = Overview::default();
        let mut item: AttentionItem = serde_json::from_value(json!({"id":"repeat",
            "kind":"chat_question","conversation_id":"west","project_path":"/Atlas",
            "updated_at":"2026-01-01T12:00:00Z"}))
        .unwrap();
        let mut inbox = attention::Inbox {
            items: Some(vec![item.clone()]),
            ..Default::default()
        };
        assert!(!overview.unread(&inbox, true));
        assert!(!overview.unread(&inbox, false));
        item.conversation_id = Some("east".into());
        inbox.items.as_mut().unwrap().push(item.clone());
        inbox.snoozed.push(item);
        assert!(!overview.unread(&inbox, false));
        inbox.snoozed.clear();
        assert!(overview.unread(&inbox, false));
        assert!(!overview.unread(&inbox, true));
        assert!(!overview.unread(&inbox, false));
    }
}
