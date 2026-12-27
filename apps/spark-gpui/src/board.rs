//! The local project remains the API target even when another machine hosts its board.
use super::*;

#[derive(Clone, Deserialize, PartialEq, Eq, Hash)]
pub(super) struct Host {
    pub environment_id: String,
    pub project_path: String,
}

#[derive(Clone, Deserialize, PartialEq)]
pub(super) struct Access {
    pub board_key: String,
    pub binding: Option<Host>,
    pub can_post: bool,
}

impl Access {
    pub(super) fn read(value: &Value) -> Result<Self> {
        let access: Self = serde::Deserialize::deserialize(value)?;
        ensure!(
            value.get("binding").is_some()
                && !access.board_key.is_empty()
                && access
                    .binding
                    .as_ref()
                    .is_none_or(|h| !h.environment_id.is_empty() && !h.project_path.is_empty()),
            "Invalid board destination."
        );
        Ok(access)
    }
}

#[derive(Deserialize)]
pub(super) struct Topic {
    pub id: u64,
    pub subject: String,
    pub author: String,
    pub created_at: String,
    pub updated_at: String,
    pub reply_count: u64,
    pub last_id: u64,
}

#[derive(Deserialize)]
pub(super) struct Reply {
    pub id: u64,
    pub author: String,
    pub created_at: String,
    pub message: String,
}

#[derive(Deserialize)]
pub(super) struct Thread {
    pub topic: Topic,
    pub message: String,
    pub replies: Vec<Reply>,
    pub has_more: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Page {
    List,
    New,
    Topic(u64),
}

impl Page {
    fn topic(self) -> Option<u64> {
        match self {
            Self::Topic(id) => Some(id),
            _ => None,
        }
    }
}

// Even a replacement registration at the same path can reuse its board key.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Target {
    path: String,
    registered: String,
    key: String,
    host: Option<Host>,
    page: Page,
}

#[derive(Clone)]
pub(super) struct Editor {
    pub subject: Option<Entity<InputState>>,
    pub message: Entity<TextareaState>,
    attempt: Option<Value>,
}

impl Editor {
    fn new(topic: bool, window: &mut Window, cx: &mut Context<Spark>) -> Self {
        let subject =
            topic.then(|| cx.new(|cx| InputState::new(window, cx).placeholder("Subject")));
        let message = cx.new(|cx| {
            // AutoGrow leaves Tab for focus traversal. Keep the pinned reply action visible.
            TextareaState::new(window, cx)
                .auto_grow(2, if topic { 5 } else { 2 })
                .submit_on_enter(false)
        });
        if let Some(input) = &subject {
            cx.subscribe(input, |_, _, _: &InputEvent, cx| cx.notify())
                .detach();
        }
        cx.subscribe(&message, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        Self {
            subject,
            message,
            attempt: None,
        }
    }

    fn body(&mut self, target: &Target, cx: &App) -> Result<Value> {
        let text = self.message.read(cx).value();
        let message = text.trim();
        ensure!(
            !message.is_empty() && message.len() <= 16384 && !message.contains('\0'),
            "Use a nonempty message of up to 16 KiB without null characters."
        );
        let mut body = json!({"project_path":target.path,"board_key":target.key,"message":message});
        if let Some(input) = &self.subject {
            let value = input.read(cx).value();
            let subject = value.trim();
            ensure!(
                !subject.is_empty()
                    && subject.chars().count() <= 160
                    && !subject.chars().any(char::is_control),
                "Enter a one-line subject of up to 160 characters."
            );
            body["subject"] = json!(subject);
        }
        if let Some(previous) = &self.attempt
            && previous["subject"] == body["subject"]
            && previous["message"] == message
        {
            return Ok(previous.clone());
        }
        body["client_post_id"] = json!(uuid::Uuid::new_v4().simple().to_string());
        self.attempt = Some(body.clone());
        Ok(body)
    }
}

pub(super) struct Board {
    pub project_path: String,
    registered: String,
    pub choosing: bool,
    pub access: Option<Access>,
    pub topics: Vec<Topic>,
    pub more: bool,
    pub query: String,
    pub search: Entity<InputState>,
    pub page: Page,
    pub thread: Option<Thread>,
    pub loading: bool,
    pub error: Option<String>,
    pub posting: bool,
    pub notice: Option<String>,
    pub epoch: u64,
    read: Option<Task<()>>,
    drafts: HashMap<Target, Editor>,
}

const CHANGED: &str = "Board destination or permissions changed. Refresh or reselect the project.";
const REMOVED: &str = "Project removed or replaced. Select a registered project.";

impl Board {
    pub fn new(window: &mut Window, cx: &mut Context<Spark>) -> Self {
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search topics and replies"));
        cx.subscribe(&search, |view, _, event, cx| match event {
            InputEvent::PressEnter { .. } => view.search_board(cx),
            InputEvent::Change => cx.notify(),
            _ => {}
        })
        .detach();
        Self {
            project_path: String::new(),
            registered: String::new(),
            choosing: false,
            access: None,
            topics: vec![],
            more: false,
            query: String::new(),
            search,
            page: Page::List,
            thread: None,
            loading: false,
            error: None,
            posting: false,
            notice: None,
            epoch: 0,
            read: None,
            drafts: HashMap::new(),
        }
    }

    pub fn hide(&mut self) {
        self.read = None;
        self.loading = false;
        self.epoch += 1;
    }

    fn registered_in(&self, projects: &[Project]) -> bool {
        projects
            .iter()
            .any(|p| p.project_path == self.project_path && p.created_at == self.registered)
    }

    pub fn check_project(&mut self, projects: &[Project]) {
        if !self.registered_in(projects) {
            self.read = None;
            self.loading = false;
            self.epoch += 1;
            self.error = Some(REMOVED.into());
        }
    }

    pub fn can_post(&self) -> bool {
        !self.choosing
            && !self.loading
            && !self.posting
            && self.error.is_none()
            && self.access.as_ref().is_some_and(|a| a.can_post)
    }

    fn target(&self) -> Option<Target> {
        let access = self.access.as_ref()?;
        match self.page {
            Page::List => return None,
            Page::Topic(id) if self.thread.as_ref()?.topic.id != id => return None,
            _ => {}
        }
        Some(Target {
            path: self.project_path.clone(),
            registered: self.registered.clone(),
            key: access.board_key.clone(),
            host: access.binding.clone(),
            page: self.page,
        })
    }

    fn cursor(&self) -> Option<u64> {
        match self.page {
            Page::List if self.more => Some(self.topics.last()?.last_id),
            Page::Topic(_) if self.thread.as_ref()?.has_more => {
                Some(self.thread.as_ref()?.replies.first()?.id)
            }
            _ => None,
        }
    }

    fn bind(&mut self, access: Access) -> Result<()> {
        if let Some(old) = &self.access {
            ensure!(
                old.board_key == access.board_key && old.binding == access.binding,
                CHANGED
            );
        }
        self.access = Some(access);
        Ok(())
    }

    fn apply_page(&mut self, data: Value, before: Option<u64>) -> Result<()> {
        ensure!(self.access.as_ref() == Some(&Access::read(&data)?), CHANGED);
        match self.page {
            Page::List => {
                #[derive(Deserialize)]
                struct List {
                    topics: Vec<Topic>,
                    has_more: bool,
                }
                let List { topics, has_more } = serde_json::from_value(data)?;
                let mut prev = before.unwrap_or(u64::MAX);
                ensure!(
                    (!has_more || !topics.is_empty())
                        && topics.iter().all(|t| {
                            let valid = t.id > 0 && t.last_id >= t.id && t.last_id < prev;
                            prev = t.last_id;
                            valid
                        }),
                    "Invalid board topic page."
                );
                if before.is_none() {
                    self.topics.clear();
                }
                self.topics.extend(topics);
                self.more = has_more;
            }
            Page::Topic(id) => {
                let mut thread: Thread = serde_json::from_value(data)?;
                let mut prev = id;
                ensure!(
                    thread.topic.id == id
                        && (!thread.has_more || !thread.replies.is_empty())
                        && thread.replies.iter().all(|r| {
                            let valid = r.id > prev && r.id < before.unwrap_or(u64::MAX);
                            prev = r.id;
                            valid
                        }),
                    "Invalid board thread."
                );
                if let Some(current) = self.thread.as_mut().filter(|_| before.is_some()) {
                    thread.replies.append(&mut current.replies);
                }
                self.thread = Some(thread);
            }
            Page::New => {}
        }
        Ok(())
    }
}

impl Spark {
    pub(super) fn open_board(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sending || self.action_pending || self.panel_is(Panel::Board) {
            return;
        }
        let path = if self.overview.resume_board && self.board.registered_in(&self.projects) {
            None
        } else {
            let Some(path) = self
                .selected()
                .map(|(_, c)| &c.project_path)
                .filter(|path| self.projects.iter().any(|p| &p.project_path == *path))
                .or_else(|| {
                    sidebar::order_projects(&self.projects)
                        .first()
                        .map(|p| &p.project_path)
                })
                .cloned()
            else {
                return;
            };
            Some(path)
        };
        self.leave_overlays(cx);
        self.overview.resume_board = false;
        self.overlay = Some(Overlay::Board);
        if let Some(path) = path {
            self.select_board_project(path, window, cx);
        } else {
            self.picker_focus.focus(window, cx);
            self.refresh_board(cx);
        }
    }

    pub(super) fn close_board(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.board.posting {
            return;
        }
        self.board.hide();
        if self.overlay == Some(Overlay::Board) {
            self.overlay = None;
        }
        self.return_from_panel(window, cx);
    }

    pub(super) fn select_board_project(
        &mut self,
        path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.panel_is(Panel::Board) || self.board.posting {
            return;
        }
        let Some(project) = self.projects.iter().find(|p| p.project_path == path) else {
            return;
        };
        let b = &mut self.board;
        b.project_path = path;
        b.registered = project.created_at.clone();
        b.choosing = false;
        b.page = Page::List;
        b.access = None;
        b.topics.clear();
        b.more = false;
        b.thread = None;
        b.query.clear();
        b.search.update(cx, |s, cx| s.set_value("", window, cx));
        b.notice = None;
        self.picker_focus.focus(window, cx);
        self.refresh_board(cx);
    }

    pub(super) fn board_page(
        &mut self,
        page: Page,
        epoch: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.panel_is(Panel::Board) || self.board.posting || epoch != self.board.epoch {
            return;
        }
        let b = &mut self.board;
        match page {
            Page::Topic(id) if !b.topics.iter().any(|t| t.id == id) => return,
            Page::New if !b.can_post() => return,
            _ => {}
        }
        b.choosing = false;
        b.notice = None;
        b.thread = None;
        b.page = page;
        self.picker_focus.focus(window, cx);
        if page == Page::New {
            b.epoch += 1;
            if let Some(input) = self.board_editor(window, cx).and_then(|e| e.subject) {
                input.update(cx, |s, cx| s.focus(window, cx));
            }
            cx.notify();
        } else {
            self.refresh_board(cx);
        }
    }

    pub(super) fn search_board(&mut self, cx: &mut Context<Self>) {
        if !self.panel_is(Panel::Board)
            || self.board.page != Page::List
            || self.board.posting
            || self.board.choosing
        {
            return;
        }
        let b = &mut self.board;
        let query = b.search.read(cx).value().trim().to_owned();
        if query.chars().count() > 160 || query.contains('\0') {
            b.error = Some("Use up to 160 characters for search.".into());
            cx.notify();
            return;
        }
        b.query = query;
        b.topics.clear();
        b.more = false;
        self.refresh_board(cx);
    }

    pub(super) fn refresh_board(&mut self, cx: &mut Context<Self>) {
        self.read_board(None, cx);
    }

    pub(super) fn older_board(&mut self, cx: &mut Context<Self>) {
        if !self.board.loading
            && let Some(cursor) = self.board.cursor()
        {
            self.read_board(Some(cursor), cx);
        }
    }

    fn read_board(&mut self, before: Option<u64>, cx: &mut Context<Self>) {
        if !self.panel_is(Panel::Board) || self.board.posting {
            return;
        }
        let b = &mut self.board;
        if !b.registered_in(&self.projects) {
            b.check_project(&self.projects);
            cx.notify();
            return;
        }
        b.epoch += 1;
        b.error = None;
        b.loading = true;
        let binding = self.api.board_binding(&b.project_path);
        let page = (b.page != Page::New).then(|| {
            self.api
                .board_page(&b.project_path, b.page.topic(), &b.query, before)
        });
        // Replacing this task cancels both binding and page reads on navigation.
        b.read = Some(cx.spawn(async move |this, cx| {
            let result: Result<()> = async {
                let access = Access::read(&api::json(binding).await?)?;
                this.update(cx, |v, _| v.board.bind(access))??;
                if let Some(page) = page {
                    let data = api::json(page).await?;
                    this.update(cx, |v, _| v.board.apply_page(data, before))??;
                }
                Ok(())
            }
            .await;
            let _ = this.update(cx, |v, cx| {
                v.board.loading = false;
                v.board.error = result.err().map(|e| format!("Board unavailable. {e}"));
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn board_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Editor> {
        let b = &mut self.board;
        let target = b.target()?;
        if !b.can_post() {
            return b.drafts.get(&target).cloned();
        }
        Some(
            b.drafts
                .entry(target)
                .or_insert_with(|| Editor::new(b.page == Page::New, window, cx))
                .clone(),
        )
    }

    pub(super) fn post_board(&mut self, epoch: u64, cx: &mut Context<Self>) {
        if !self.panel_is(Panel::Board)
            || epoch != self.board.epoch
            || self.sending
            || self.disconnected
            || !self.board.can_post()
        {
            return;
        }
        let b = &mut self.board;
        let Some(target) = b.target() else {
            return;
        };
        let Some(editor) = b.drafts.get_mut(&target) else {
            return;
        };
        let body = match editor.body(&target, cx) {
            Ok(body) => body,
            Err(e) => {
                b.notice = Some(e.to_string());
                cx.notify();
                return;
            }
        };
        let api = self.api.clone();
        b.notice = None;
        b.posting = true;
        self.sending = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let topic = target.page.topic();
            let mut dispatched = false;
            let result: Result<_> = async {
                // The server checks board_key on write, but has no registration precondition.
                let access = Access::read(&api::json(api.board_binding(&target.path)).await?)?;
                let projects: Vec<Project> =
                    serde_json::from_value(api::json(api.projects()).await?)?;
                this.update(cx, |v, _| {
                    let b = &v.board;
                    ensure!(
                        b.registered_in(&projects) && b.registered_in(&v.projects),
                        REMOVED
                    );
                    ensure!(
                        v.panel_is(Panel::Board)
                            && !v.disconnected
                            && b.epoch == epoch
                            && b.error.is_none()
                            && access.can_post
                            && b.access.as_ref() == Some(&access),
                        CHANGED
                    );
                    Ok::<_, anyhow::Error>(())
                })??;
                dispatched = true;
                let ack = api::json(api.publish(topic, &body)).await?;
                posted(&ack, topic)
            }
            .await;
            let _ = this.update(cx, |v, cx| {
                v.sending = false;
                let b = &mut v.board;
                b.posting = false;
                match result {
                    Ok((id, notice)) => {
                        b.drafts.remove(&target);
                        b.notice = Some(notice.into());
                        if b.epoch == epoch {
                            b.page = Page::Topic(id);
                            v.refresh_board(cx);
                        }
                    }
                    Err(e) if !dispatched => b.error = Some(format!("Not posted. {e}")),
                    Err(e) => b.notice = Some(format!("Post not confirmed. {e}")),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

fn posted(ack: &Value, topic: Option<u64>) -> Result<(u64, &'static str)> {
    let Some(id) = ack["id"].as_u64().filter(|id| *id > 0) else {
        anyhow::bail!("Missing post ID. Check the board before retrying.")
    };
    let Some(topic) = topic else {
        return Ok((id, "Topic posted."));
    };
    let notice = match ack["notification_errors"].as_array() {
        Some(errors) if errors.is_empty() => "Reply posted.",
        Some(errors) if errors.iter().all(Value::is_string) => {
            "Reply posted. Some notifications failed."
        }
        _ => "Reply posted. Check notifications on the host.",
    };
    Ok((topic, notice))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(
        cx: &mut gpui::TestAppContext,
        test: impl FnOnce(&mut Spark, &mut Window, &mut Context<Spark>),
    ) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|window, cx| {
            let app = cx.new(|cx| Spark::new(Api::offline(), window, cx));
            app.update(cx, |v, cx| {
                v.live = None;
                v.projects.push(Project {
                    project_path: "/east/Atlas".into(),
                    created_at: "first".into(),
                    ..Project::default()
                });
                v.open_board(window, cx);
                let b = &mut v.board;
                b.read = None;
                b.loading = false;
                b.bind(
                    Access::read(&json!({"board_key":"east","binding":null,"can_post":true}))
                        .unwrap(),
                )
                .unwrap();
                test(v, window, cx)
            });
        });
    }

    #[gpui::test]
    fn pages_are_scoped_to_the_binding_and_cursor(cx: &mut gpui::TestAppContext) {
        setup(cx, |v, _, _| {
            let b = &mut v.board;
            let topic = json!({"id":1,"subject":"First","author":"user","created_at":"t","updated_at":"t","reply_count":2,"last_id":9});
            let mut data = json!({"board_key":"east","binding":null,"can_post":true,"topics":[topic],"has_more":true});
            for (key, value) in [
                ("board_key", json!("west")),
                ("can_post", json!(false)),
                (
                    "binding",
                    json!({"environment_id":"remote","project_path":"/west"}),
                ),
            ] {
                let mut other = data.clone();
                other[key] = value;
                assert!(b.apply_page(other, None).is_err());
                assert!(b.topics.is_empty());
            }
            b.apply_page(data.clone(), None).unwrap();
            assert_eq!(b.cursor(), Some(9));
            assert!(b.apply_page(data.clone(), b.cursor()).is_err());
            data["topic"] = topic;
            data["message"] = json!("Hello");
            data["replies"] = json!([{"id":9,"author":"user","created_at":"t","message":"latest"}]);
            b.page = Page::Topic(2);
            assert!(b.apply_page(data.clone(), None).is_err());
            b.page = Page::Topic(1);
            b.apply_page(data.clone(), None).unwrap();
            assert_eq!(b.cursor(), Some(9));
            data["replies"][0]["id"] = json!(4);
            data["has_more"] = json!(false);
            b.apply_page(data, b.cursor()).unwrap();
            assert_eq!(b.cursor(), None);
            assert_eq!(
                b.thread
                    .as_ref()
                    .unwrap()
                    .replies
                    .iter()
                    .map(|r| r.id)
                    .collect::<Vec<_>>(),
                [4, 9]
            );
        });
    }

    #[gpui::test]
    fn board_retries_preserve_identity_and_reject_replaced_projects(cx: &mut gpui::TestAppContext) {
        setup(cx, |v, w, cx| {
            v.board_page(Page::New, v.board.epoch, w, cx);
            let editor = v.board_editor(w, cx).unwrap();
            editor
                .subject
                .unwrap()
                .update(cx, |s, cx| s.set_value("Meet", w, cx));
            let target = v.board.target().unwrap();
            let draft = v.board.drafts.get_mut(&target).unwrap();
            editor
                .message
                .update(cx, |s, cx| s.set_value("🗺".repeat(4097), w, cx));
            assert!(draft.body(&target, cx).is_err());
            editor
                .message
                .update(cx, |s, cx| s.set_value("At the bridge.", w, cx));
            let first = draft.body(&target, cx).unwrap();
            assert_eq!(first["project_path"], "/east/Atlas");
            assert_eq!(first["board_key"], "east");
            assert_eq!(first, draft.body(&target, cx).unwrap());
            editor
                .message
                .update(cx, |s, cx| s.set_value("At the lake.", w, cx));
            assert_ne!(
                first["client_post_id"],
                draft.body(&target, cx).unwrap()["client_post_id"]
            );
            v.board.access.as_mut().unwrap().can_post = false;
            v.post_board(v.board.epoch, cx);
            assert!(!v.sending);
            assert_eq!(v.board_editor(w, cx).unwrap().message, editor.message);
            v.board.access.as_mut().unwrap().can_post = true;
            let epoch = v.board.epoch;
            v.projects[0].created_at = "replacement".into();
            v.board.check_project(&v.projects);
            v.post_board(epoch, cx);
            assert!(!v.sending && !v.board.can_post());
            v.select_board_project(target.path, w, cx);
            assert_eq!(v.board.drafts.len(), 1);
            v.board.read = None;
            v.board.loading = false;
            v.board.access = Some(Access {
                board_key: "east".into(),
                binding: None,
                can_post: true,
            });
            v.board_page(Page::New, v.board.epoch, w, cx);
            assert!(
                v.board_editor(w, cx)
                    .unwrap()
                    .message
                    .read(cx)
                    .value()
                    .is_empty()
            );
            v.post_board(epoch, cx);
            assert!(!v.sending);
        });
    }

    #[test]
    fn reply_acknowledgements_keep_the_topic_and_separate_notification_errors() {
        assert!(posted(&json!({"id":0}), None).is_err());
        assert_eq!(
            posted(
                &json!({"id":91,"notification_errors":["dispatch failed"]}),
                Some(4)
            )
            .unwrap(),
            (4, "Reply posted. Some notifications failed.")
        );
        assert_eq!(
            posted(
                &json!({"id":91,"duplicate":true,"notification_errors":[]}),
                Some(4)
            )
            .unwrap()
            .0,
            4
        );
    }
}
