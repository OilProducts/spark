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
    pub issues: Vec<TriggerIssue>,
    pub triggers: Option<Task<()>>,
    pub trigger_status: Option<&'static str>,
    pub seen: Vec<AttentionItem>,
}

pub(super) struct TriggerIssue {
    pub id: String,
    pub project_path: String,
    pub title: String,
    pub label: String,
    pub detail: String,
}

// Retain only the problems shown on Overview, never trigger actions or secrets.
fn problems(data: Value) -> Result<Vec<TriggerIssue>> {
    #[derive(Deserialize)]
    struct Trigger {
        id: String,
        project_path: String,
        name: String,
        enabled: bool,
        source_type: String,
        action: Action,
        state: State,
    }
    #[derive(Deserialize)]
    struct Action {
        mode: Option<String>,
    }
    #[derive(Deserialize)]
    struct State {
        activation_error: Option<String>,
        last_result: Option<String>,
        last_error: Option<String>,
    }
    let mut issues = Vec::new();
    for t in serde_json::from_value::<Vec<Trigger>>(data)? {
        let (label, detail) = if let Some(error) =
            t.state.activation_error.filter(|s| !s.is_empty())
        {
            ("Not running", error)
        } else if t.source_type == "flow_event" {
            (
                "Retired source",
                "This flow event trigger is retired.".into(),
            )
        } else if t.action.mode.as_deref() != Some("conversation") {
            (
                "Needs rebinding",
                "Rebind this trigger to a chat in Spark.".into(),
            )
        } else if t.enabled && matches!(t.state.last_result.as_deref(), Some("failed" | "failure"))
        {
            ("Last firing failed", t.state.last_error.unwrap_or_default())
        } else {
            continue;
        };
        issues.push(TriggerIssue {
            id: t.id,
            project_path: t.project_path,
            title: t.name,
            label: label.into(),
            detail,
        });
    }
    Ok(issues)
}

impl Overview {
    pub fn apply_triggers(&mut self, data: Result<Value>) {
        self.triggers = None;
        match data.and_then(problems) {
            Ok(issues) => {
                self.issues = issues;
                self.trigger_status = None;
            }
            Err(_) => self.trigger_status = Some("Could not check triggers. Refresh to try again."),
        }
    }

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
        self.overview.open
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

    fn open_overview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sending || self.action_pending {
            return;
        }
        if self.board.open {
            self.overview.resume_board = true;
            self.board.hide();
        }
        self.graph.open = false;
        self.inbox.open = false;
        self.inbox.replying = None;
        self.clear_management();
        self.close_models(cx);
        self.auth = None;
        self.adding = false;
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
            || self.overview.triggers.is_some()
        {
            Some("Checking activity…")
        } else {
            self.overview.trigger_status.or_else(|| self.peer_status())
        }
    }

    pub(super) fn refresh_overview(&mut self, cx: &mut Context<Self>) {
        if !self.disconnected && self.overview.summaries {
            self.refresh_triggers(cx);
        }
        self.refresh_graph(cx);
    }

    pub(super) fn refresh_triggers(&mut self, cx: &mut Context<Self>) {
        let request = self.api.triggers();
        self.overview.triggers = Some(cx.spawn(async move |this, cx| {
            let data = api::json(request).await;
            let _ = this.update(cx, |v, cx| {
                v.overview.apply_triggers(data);
                cx.notify();
            });
        }));
        cx.notify();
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
    fn trigger_failures_survive_a_bad_refresh_but_clear_on_recovery() {
        let mut overview = Overview::default();
        let mut t = json!({"id":"trail","project_path":"/Atlas","name":"Trail report",
            "enabled":false,"source_type":"schedule","action":{"mode":"conversation"},
            "state":{"last_result":"failure","last_error":"Check map"}});
        overview.apply_triggers(Ok(json!([t])));
        assert!(overview.issues.is_empty());
        t["enabled"] = json!(true);
        overview.apply_triggers(Ok(json!([t])));
        assert_eq!(overview.issues[0].detail, "Check map");
        t["enabled"] = json!(false);
        t["action"]["mode"] = json!("role");
        t["state"]["activation_error"] = json!("Retired target");
        overview.apply_triggers(Ok(json!([t])));
        assert_eq!(overview.issues[0].detail, "Retired target");
        overview.apply_triggers(Ok(json!([{}])));
        assert!(overview.trigger_status.is_some());
        assert_eq!(overview.issues.len(), 1);
        overview.apply_triggers(Ok(json!([])));
        assert!(overview.trigger_status.is_none() && overview.issues.is_empty());
    }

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
