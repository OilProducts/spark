//! Local owner requests and chat questions share a list, never a submission path.
use super::*;

#[derive(Clone, Deserialize, PartialEq)]
pub(super) struct AttentionItem {
    pub kind: String,
    pub id: String,
    pub title: Option<String>,
    pub question: Option<String>,
    pub project_path: String,
    pub conversation_id: Option<String>,
    pub conversation_handle: Option<String>,
    pub updated_at: String,
}

impl AttentionItem {
    pub fn key(&self, ix: usize) -> String {
        format!(
            "{}:{}:{}:{}:{ix}",
            self.kind,
            self.conversation_id.as_deref().unwrap_or(""),
            self.id,
            self.updated_at
        )
    }

    pub fn metadata(&self) -> String {
        let mut meta = self.project_path.clone();
        if let Some(h) = &self.conversation_handle
            && self.kind != "user_request"
        {
            meta = format!("@{h} · {meta}");
        }
        let time = crate::board_view::readable_utc(&self.updated_at);
        if !time.is_empty() {
            meta.push_str(&format!(" · {time}"));
        }
        meta
    }

    pub fn ask(&self) -> &str {
        self.question
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(if self.kind == "user_request" {
                "Waiting for your reply."
            } else {
                "Waiting for your answer in this chat."
            })
    }

    pub fn display_title(&self) -> String {
        if self.kind == "user_request" {
            let who = self
                .conversation_handle
                .as_ref()
                .or(self.title.as_ref())
                .map_or("unknown", String::as_str);
            let short = self.id.trim_start_matches("request-");
            format!("@{who} · #{short:.8}")
        } else {
            self.title
                .as_deref()
                .filter(|t| !t.is_empty())
                .unwrap_or("Chat question")
                .to_owned()
        }
    }
}

#[derive(Default)]
pub(super) struct Inbox {
    pub focus_request: Option<String>,
    pub items: Option<Vec<AttentionItem>>,
    pub failure: Option<String>,
    pub notice: Option<String>,
    pub sending: std::collections::HashSet<String>,
    pub replying: Option<String>,
    pub drafts: HashMap<String, Entity<TextareaState>>,
    pub read: Option<Task<()>>,
    pub question: Option<AttentionItem>,
}

impl Inbox {
    pub(super) fn active_items<'a>(
        &'a self,
        reads: &'a read_state::ReadState,
    ) -> impl Iterator<Item = &'a AttentionItem> {
        self.items.iter().flatten().filter(|i| !reads.is_snoozed(i))
    }

    pub fn contains(&self, item: &AttentionItem) -> bool {
        self.items
            .as_ref()
            .is_some_and(|items| items.contains(item))
    }

    pub fn badge(&self, disconnected: bool, reads: &read_state::ReadState) -> (String, String) {
        if disconnected || self.failure.is_some() {
            return ("Inbox · Check failed".into(), "!".into());
        }
        let Some(items) = &self.items else {
            return ("Inbox · Checking…".into(), "…".into());
        };
        let active = self.active_items(reads).count();
        if active == 0 && !items.is_empty() {
            (format!("Inbox · {} snoozed", items.len()), "0".into())
        } else {
            let count = if active > 99 {
                "99+".into()
            } else {
                active.to_string()
            };
            (format!("Inbox · {active}"), count)
        }
    }

    fn apply(&mut self, result: Result<Vec<AttentionItem>>) {
        self.read = None;
        let Ok(items) = result else {
            self.failure = Some("Inbox check failed. Refresh to check for pending items.".into());
            return;
        };
        self.failure = None;
        // Owner requests are immutable. Drop drafts for withdrawn, replaced
        // or externally resolved requests, even if another row shares the ID.
        self.drafts.retain(|id, _| {
            items.iter().any(|i| {
                i.kind == "user_request"
                    && i.id == *id
                    && self.items.as_ref().is_some_and(|old| old.contains(i))
            })
        });
        if let Some(id) = &self.replying
            && !self.drafts.contains_key(id)
        {
            if !self.sending.contains(id) {
                self.notice = Some("This request is no longer open.".into());
            }
            self.replying = None;
        }
        self.items = Some(items);
    }

    pub fn can_answer(&self, item: &AttentionItem) -> bool {
        !self.sending.contains(&item.id)
            && self.failure.is_none()
            && item.kind == "user_request"
            && self.replying.as_ref() == Some(&item.id)
            && self.contains(item)
    }
}

fn items(payload: Value) -> Result<Vec<AttentionItem>> {
    #[derive(Deserialize)]
    struct List {
        items: Vec<AttentionItem>,
    }
    let List { items } = serde_json::from_value(payload)?;
    let mut requests = std::collections::HashSet::new();
    for item in &items {
        ensure!(
            !item.id.is_empty()
                && match item.kind.as_str() {
                    "chat_question" =>
                        item.conversation_id
                            .as_ref()
                            .is_some_and(|id| !id.is_empty())
                            && !item.project_path.is_empty(),
                    "user_request" =>
                        item.question.as_ref().is_some_and(|q| !q.trim().is_empty())
                            && !matches!(item.id.as_str(), "." | "..")
                            && requests.insert(&item.id),
                    _ => false,
                },
            "Invalid Inbox item"
        );
    }
    Ok(items)
}

impl Spark {
    pub(super) fn refresh_inbox(&mut self, cx: &mut Context<Self>) {
        let request = self.api.attention();
        // As with project discovery, replacing the task cancels older reads.
        self.inbox.read = Some(cx.spawn(async move |this, cx| {
            let result = api::json(request).await.and_then(items);
            let _ = this.update(cx, |v, cx| {
                if let Ok(items) = &result {
                    v.reads.bind_snoozes(&v.api, items);
                }
                v.inbox.apply(result);
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn open_inbox(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar.open = false;
        if !self.panel_is(Panel::Inbox) {
            self.leave_overlays(cx);
            self.overlay = Some(Overlay::Inbox);
        }
        self.inbox.focus_request = None;
        self.picker_focus.focus(window, cx);
        self.refresh_inbox(cx);
    }

    pub(super) fn close_inbox(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.overlay == Some(Overlay::Inbox) {
            self.overlay = None;
        }
        self.inbox.replying = None;
        self.inbox.notice = None;
        self.return_from_panel(window, cx);
    }

    pub(super) fn open_inbox_source(
        &mut self,
        item: &AttentionItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !(self.panel_is(Panel::Inbox) || self.overview_visible()) || !self.inbox.contains(item) {
            return;
        }
        let Some(id) = item.conversation_id.as_ref().filter(|id| {
            self.chats
                .get(*id)
                .is_some_and(|chat| chat.project_path == item.project_path)
        }) else {
            if !self.panel_is(Panel::Inbox) {
                self.open_inbox(window, cx);
            }
            self.inbox.notice = Some("Source chat unavailable. Refresh the Inbox.".into());
            cx.notify();
            return;
        };
        self.sidebar.reveal(&item.project_path);
        self.close_inbox(window, cx);
        self.select(id.clone(), window, cx);
        if item.kind == "chat_question" {
            self.inbox.question = Some(item.clone());
            if self.history_ready() {
                self.show(false, cx);
            }
        }
    }

    pub(super) fn begin_reply(
        &mut self,
        item: &AttentionItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.api.remote.is_some()
            || self.inbox.sending.contains(&item.id)
            || !self.inbox.contains(item)
            || item.kind != "user_request"
        {
            return;
        }
        self.inbox.notice = None;
        let draft = self
            .inbox
            .drafts
            .entry(item.id.clone())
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
        self.inbox.replying = Some(item.id.clone());
        draft.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    pub(super) fn answer_inbox_request(&mut self, item: &AttentionItem, cx: &mut Context<Self>) {
        if self.disconnected || !self.panel_is(Panel::Inbox) || !self.inbox.can_answer(item) {
            return;
        }
        let Some(draft) = self.inbox.drafts.get(&item.id) else {
            return;
        };
        let text = draft.read(cx).value();
        if text.trim().is_empty() {
            return;
        }
        let request = self.api.resolve_request(&item.id, text.trim());
        let item = item.clone();
        self.inbox.sending.insert(item.id.clone());
        self.inbox.notice = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = api::json(request).await;
            let _ = this.update(cx, |v, cx| {
                let inbox = &mut v.inbox;
                inbox.sending.remove(&item.id);
                let who = item.display_title();
                inbox.notice = Some(
                    if result.is_ok_and(|ack| ack["id"] == item.id && ack["status"] == "resolved") {
                        if inbox.contains(&item) {
                            inbox.drafts.remove(&item.id);
                            if inbox.replying.as_ref() == Some(&item.id) {
                                inbox.replying = None;
                            }
                        }
                        if let Some(items) = &mut inbox.items {
                            items.retain(|i| *i != item);
                        }
                        format!("Spark saved your reply to {who}.")
                    } else {
                        format!("Reply to {who} not confirmed. Check the request before retrying.")
                    },
                );
                v.refresh_inbox(cx);
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn a_failed_read_preserves_the_reply_but_withdrawal_invalidates_it(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(gpui_component::init);
        let draft = cx
            .add_empty_window()
            .update(|w, cx| cx.new(|cx| TextareaState::new(w, cx)));
        let request = json!({"kind":"user_request", "id":"request-1", "question":"Blue?",
            "title":"map", "project_path":"/atlas", "updated_at":"t"});
        let question = json!({"kind":"chat_question","id":"request-1","conversation_id":"child",
            "title":null,"project_path":"/atlas","updated_at":"t"});
        let payload = json!({"items":[request,question]});
        let mut inbox = Inbox::default();
        inbox.apply(items(payload.clone()));
        let target = inbox.items.as_ref().unwrap()[0].clone();
        inbox.drafts.insert(target.id.clone(), draft.clone());
        inbox.replying = Some(target.id.clone());
        assert!(inbox.can_answer(&target));
        assert!(!inbox.can_answer(&inbox.items.as_ref().unwrap()[1]));
        inbox.apply(items(json!({"items":[request,request]})));
        assert!(!inbox.can_answer(&target));
        assert_eq!(
            inbox.badge(false, &Default::default()),
            ("Inbox · Check failed".into(), "!".into())
        );
        inbox.apply(items(payload));
        assert_eq!(inbox.drafts[&target.id], draft);
        assert!(inbox.can_answer(&target));
        inbox.sending.insert(target.id.clone());
        assert!(!inbox.can_answer(&target));
        let mut other = target.clone();
        other.id = "request-2".into();
        inbox.items.as_mut().unwrap().push(other.clone());
        inbox.replying = Some(other.id.clone());
        assert!(inbox.can_answer(&other));
        inbox.sending.remove(&target.id);
        inbox.replying = Some(target.id.clone());
        inbox.apply(items(json!({"items":[question]})));
        assert!(inbox.drafts.is_empty() && inbox.replying.is_none());
        assert!(!inbox.can_answer(&target));
        assert_eq!(
            inbox.badge(false, &Default::default()),
            ("Inbox · 1".into(), "1".into())
        );
    }

    #[test]
    fn owner_reply_uses_the_request_route_and_never_a_chat_turn() {
        let api = Api::offline();
        let req = api
            .resolve_request("request-id", "Use blue.\nKeep the map.")
            .build()
            .unwrap();
        assert_eq!(req.method(), "POST");
        assert_eq!(req.url().path(), "/conversation-requests/request-id");
        assert_eq!(
            serde_json::from_slice::<Value>(req.body().unwrap().as_bytes().unwrap()).unwrap(),
            json!({"conversation_handle":"user","status":"resolved","message":"Use blue.\nKeep the map."})
        );
    }
}
