//! The landing page shares the live summaries and Inbox with the chat view.
use super::*;
use attention::AttentionItem;

#[derive(Default)]
pub(super) struct Overview {
    pub server_settings: HashMap<server_settings::Section, server_settings::Snapshot>,
    pub server_editors: HashMap<server_settings::Section, server_settings::Editor>,
    pub choosing: bool,
    pub expanded: bool,
    pub resume_board: bool,
    pub summaries: bool,
    pub seen: Vec<AttentionItem>,
}

impl Overview {
    // Remember snoozed items too so Restore alone never signals new activity.
    pub(super) fn mark_seen(&mut self, inbox: &attention::Inbox) {
        if let Some(items) = &inbox.items
            && self.seen != *items
        {
            self.seen.clone_from(items);
        }
    }

    fn unread(&self, inbox: &attention::Inbox, reads: &read_state::ReadState) -> bool {
        inbox
            .active_items(reads)
            .any(|item| !self.seen.contains(item))
    }
}

impl Spark {
    pub(super) fn overview_button(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let visible = self.overview_visible();
        let unread = self.overview.unread(&self.inbox, &self.reads);
        let button = Button::new("overview")
            .w_full()
            .small()
            .label(if unread {
                "●  Overview · New"
            } else {
                "Overview"
            })
            .aria_selected(visible)
            .on_click(cx.listener(|v, _, w, cx| v.open_overview(w, cx)));
        ui::chat_button(
            button,
            if unread {
                "Overview, new attention"
            } else {
                "Overview"
            },
            false,
        )
    }

    pub(super) fn open_overview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel_is(Panel::Board) {
            self.overview.resume_board = true;
        }
        self.leave_overlays(cx);
        self.page = BasePage::Overview;
        self.sync_visible_feeds(cx);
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
            || self.projects_busy()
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
        self.refresh_switcher(cx);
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
        if !self.overview_visible() {
            return;
        }
        if self.chats.get(&id).is_some_and(|c| c.project_path == path) {
            self.sidebar.reveal(&path);
            self.select(id, window, cx);
        } else {
            self.open_linked_agent(&id, &path, window, cx);
        }
    }

    pub(super) fn overview_item(
        &mut self,
        item: &AttentionItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.overview_visible() || !self.inbox.contains(item) || self.reads.is_snoozed(item) {
            return;
        }
        if item.kind == "user_request" {
            self.open_inbox(window, cx);
            self.inbox.focus_request = Some(item.id.clone());
            self.begin_reply(item, window, cx);
        } else {
            self.open_inbox_source(item, window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn overview_opens_owner_requests_for_reading_on_a_paired_machine(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let link = serde_json::from_value(json!({
                "environment_id":"west", "label":"Studio", "origin":"https://example.test",
                "created_at":"today", "link_revision":"first"
            }))
            .unwrap();
            let item: AttentionItem = serde_json::from_value(json!({
                "kind":"user_request", "id":"request-1", "question":"Blue?",
                "project_path":"/Atlas", "updated_at":"today"
            }))
            .unwrap();
            for api in [
                Api::offline(),
                Api::offline().workspace(&link, "db".into()).unwrap(),
            ] {
                let owner = api.remote.is_none();
                let app = cx.new(|cx| Spark::new(api, w, cx));
                app.update(cx, |v, cx| {
                    v.live = None;
                    v.inbox.items = Some(vec![item.clone()]);
                    v.overview_item(&item, w, cx);
                    assert!(v.panel_is(Panel::Inbox));
                    assert_eq!(v.inbox.can_answer(&item), owner);
                    assert_eq!(v.inbox.drafts.contains_key(&item.id), owner);
                });
            }
        });
    }

    #[test]
    fn new_attention_distinguishes_chats_and_ignores_snoozed_prompts() {
        let mut overview = Overview::default();
        let mut reads = read_state::ReadState::default();
        let mut item: AttentionItem = serde_json::from_value(json!({"id":"repeat",
            "kind":"chat_question","conversation_id":"west","project_path":"/Atlas",
            "updated_at":"2026-01-01T12:00:00Z"}))
        .unwrap();
        let mut inbox = attention::Inbox {
            items: Some(vec![item.clone()]),
            ..Default::default()
        };
        overview.mark_seen(&inbox);
        assert!(!overview.unread(&inbox, &reads));
        item.conversation_id = Some("east".into());
        inbox.items.as_mut().unwrap().push(item.clone());
        reads.snooze(&Api::offline(), &item, true);
        assert!(!overview.unread(&inbox, &reads));
        reads.snooze(&Api::offline(), &item, false);
        assert!(overview.unread(&inbox, &reads));
        overview.mark_seen(&inbox);
        assert!(!overview.unread(&inbox, &reads));

        reads.snooze(&Api::offline(), &item, true);
        overview.mark_seen(&inbox);
        reads.snooze(&Api::offline(), &item, false);
        assert!(!overview.unread(&inbox, &reads));
        inbox.items.as_mut().unwrap()[1].question = Some("Another question?".into());
        assert!(overview.unread(&inbox, &reads));
    }
}
