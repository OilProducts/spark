//! The local project remains the API target even when another machine hosts its board.
use std::collections::HashSet;

use anyhow::Context as _;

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
    pub(super) fn local_key_matches(&self, path: &str) -> bool {
        self.board_key
            .split_once(':')
            .is_some_and(|(id, p)| !id.is_empty() && p == path)
    }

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

#[derive(Clone, Deserialize)]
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
    Sharing,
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

impl Target {
    // The server has no registration precondition. Check both snapshots before dispatch.
    fn check(&self, v: &Spark, projects: &[Project], binding: &Value) -> Result<()> {
        let registered = |list: &[Project]| {
            list.iter().any(|p| {
                p.project_path == self.path
                    && !self.registered.is_empty()
                    && p.created_at == self.registered
            })
        };
        ensure!(
            registered(projects) && registered(&v.projects) && !v.removing_project(&self.path),
            REMOVED
        );
        let access = Access::read(binding)?;
        ensure!(
            !v.disconnected
                && access.can_post
                && access.board_key == self.key
                && access.binding == self.host,
            CHANGED
        );
        Ok(())
    }
}

#[derive(Clone, Deserialize, PartialEq)]
pub(super) struct Link {
    pub environment_id: String,
    pub label: String,
    pub origin: String,
    pub link_revision: Option<String>,
    pub created_at: String,
    cert_sha256: Option<String>,
}

pub(super) fn parse_links(value: Value) -> Result<(String, Vec<Link>)> {
    #[derive(Deserialize)]
    struct Links {
        environment_id: String,
        links: Vec<Link>,
    }
    let mut data: Links = serde_json::from_value(value)?;
    ensure!(!data.environment_id.trim().is_empty(), CHANGED);
    let mut ids = HashSet::new();
    for link in &mut data.links {
        ensure!(
            !link.environment_id.is_empty()
                && link.environment_id.trim() == link.environment_id
                && link.environment_id != data.environment_id
                && ids.insert(&link.environment_id)
                && !link.origin.is_empty()
                && !link.created_at.is_empty(),
            "Invalid machine link."
        );
        if link.label.trim().is_empty() {
            link.label.clone_from(&link.environment_id);
        }
    }
    Ok((data.environment_id, data.links))
}

fn read_links(value: Value, key: &str, path: &str) -> Result<Vec<Link>> {
    let (id, links) = parse_links(value)?;
    ensure!(key == format!("{id}:{path}"), CHANGED);
    Ok(links)
}

async fn links(api: &Api, key: &str, path: &str) -> Result<Vec<Link>> {
    read_links(api::json(api.environment_links()).await?, key, path)
}

async fn check_link(api: &Api, target: &Target, link: &Link) -> Result<()> {
    ensure!(
        links(api, &target.key, &target.path).await?.contains(link),
        "The machine link changed. Refresh and check the host again."
    );
    Ok(())
}

pub(super) async fn inspect_projects(
    api: &Api,
    link: &Link,
    verify: impl AsyncFn() -> Result<()>,
) -> Result<Vec<String>> {
    verify().await?;
    let data = api::json(
        api.link_projects(&link.environment_id)?
            .header("Cache-Control", "no-cache"),
    )
    .await
    .map_err(|e| {
        // Peer error bodies can contain private details.
        let status = api::http_error(&e).map(|e| e.status.as_u16());
        e.context(match status {
            Some(401 | 403) => {
                "Access denied. Check the link in Settings > Machines and pair again if needed."
            }
            Some(503) => {
                "Host projects unavailable. Check that Spark is running on the other machine."
            }
            _ => "Could not load host projects. Check the machine link.",
        })
    });
    // The server may have repaired the link during the lookup.
    verify().await?;
    project_paths(data?)
}

fn project_paths(data: Value) -> Result<Vec<String>> {
    let rows = data
        .as_array()
        .context("Expected a list of host projects.")?;
    rows.iter()
        .map(|row| {
            let path = row["project_path"]
                .as_str()
                .filter(|p| browse::absolute(p) && browse::exact(p))
                .context("Invalid host project path.")?;
            Ok(path.to_owned())
        })
        .collect()
}

pub(super) enum Inspection {
    Closed,
    Loading,
    Paths(Vec<String>),
    Failed(String),
}

impl Inspection {
    pub(super) fn label(&self) -> &'static str {
        match self {
            Self::Closed => "Show projects",
            Self::Loading => "Cancel lookup",
            Self::Paths(_) => "Hide projects",
            Self::Failed(_) => "Retry lookup",
        }
    }

    pub(super) fn expanded(&self) -> bool {
        matches!(self, Self::Loading | Self::Paths(_))
    }
}

fn membership_ack(value: &Value, link: Option<&Link>, path: &str) -> Result<(Access, String)> {
    let access = Access::read(value)?;
    let message = match (link, &access.binding) {
        (Some(link), Some(host))
            if link.environment_id == host.environment_id
                && access.board_key == format!("{}:{}", host.environment_id, host.project_path) =>
        {
            format!("Joined {} · {}.", link.label, host.project_path)
        }
        (None, None) if access.local_key_matches(path) => "Returned to the local board.".into(),
        _ => anyhow::bail!(CHANGED),
    };
    Ok((access, message))
}

fn change_failure(dispatched: bool, e: &anyhow::Error) -> String {
    let reason = if !dispatched {
        "Board change cancelled."
    } else if matches!(
        api::http_error(e).map(|e| e.status.as_u16()),
        Some(400 | 401 | 403 | 404 | 409 | 422)
    ) {
        "Board change rejected."
    } else {
        "Board change not confirmed. Check the host before retrying."
    };
    format!("{reason} {e}")
}

pub(super) struct Join {
    pub selected: Option<Link>,
    pub project: Entity<InputState>,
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

struct CachedThread {
    path: String,
    registered: String,
    access: Access,
    thread: Thread,
}

pub(super) struct Board {
    pub project_path: String,
    registered: String,
    pub choosing: bool,
    pub access: Option<Access>,
    pub topics: Option<Vec<Topic>>,
    pub more: bool,
    pub query: String,
    pub search: Entity<InputState>,
    pub page: Page,
    thread: Option<CachedThread>,
    pub loading: bool,
    pub error: Option<String>,
    // Page::Sharing writes change membership for the whole project.
    posting: HashSet<Target>,
    pub links: Vec<Link>,
    pub inspection: Inspection,
    joins: HashMap<Target, Join>,
    change_errors: HashMap<(String, String), String>,
    notices: HashMap<Target, (bool, String)>,
    pub epoch: u64,
    read: Option<Task<()>>,
    drafts: HashMap<Target, Editor>,
}

const CHANGED: &str = "Board destination or permissions changed. Refresh or reselect the project.";
const REMOVED: &str = "Project removed or replaced. Select a registered project.";

impl Board {
    pub fn new(window: &mut Window, cx: &mut Context<Spark>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search topics"));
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
            topics: None,
            more: false,
            query: String::new(),
            search,
            page: Page::List,
            thread: None,
            loading: false,
            error: None,
            posting: HashSet::new(),
            links: Vec::new(),
            inspection: Inspection::Closed,
            joins: HashMap::new(),
            change_errors: HashMap::new(),
            notices: HashMap::new(),
            epoch: 0,
            read: None,
            drafts: HashMap::new(),
        }
    }

    pub fn cancel_read(&mut self) {
        self.read = None;
        self.inspection = Inspection::Closed;
        self.loading = false;
        self.epoch += 1;
    }

    pub fn close_inspection(&mut self) {
        if !matches!(self.inspection, Inspection::Closed) {
            self.cancel_read();
        }
    }

    fn registered_in(&self, projects: &[Project]) -> bool {
        projects
            .iter()
            .any(|p| p.project_path == self.project_path && p.created_at == self.registered)
    }

    pub fn check_project(&mut self, projects: &[Project]) {
        if !self.registered_in(projects) {
            self.cancel_read();
            self.topics = None;
            self.more = false;
            self.thread = None;
            self.error = Some(REMOVED.into());
        }
    }

    pub(super) fn visible_thread(&self, topic_id: u64) -> Option<&Thread> {
        let cached = self.thread.as_ref()?;
        (cached.path == self.project_path
            && cached.registered == self.registered
            && self.access.as_ref() == Some(&cached.access)
            && cached.thread.topic.id == topic_id)
            .then_some(&cached.thread)
    }

    fn view_target(&self) -> Option<Target> {
        let access = self.access.as_ref()?;
        Some(Target {
            path: self.project_path.clone(),
            registered: self.registered.clone(),
            key: access.board_key.clone(),
            host: access.binding.clone(),
            page: self.page,
        })
    }

    pub(super) fn writing_in(&self, path: &str) -> bool {
        self.posting.iter().any(|t| t.path == path)
    }

    pub(super) fn changing_in(&self, path: &str) -> bool {
        self.posting
            .iter()
            .any(|t| t.page == Page::Sharing && t.path == path)
    }

    pub(super) fn change_error(&self) -> Option<&String> {
        self.change_errors
            .get(&(self.project_path.clone(), self.registered.clone()))
    }

    pub(super) fn join(&self) -> Option<&Join> {
        self.joins.get(&self.view_target()?)
    }

    pub(super) fn selected_link(&self) -> Option<&Link> {
        self.join()?
            .selected
            .as_ref()
            .filter(|link| self.links.contains(link))
    }

    pub(super) fn selection(&self, cx: &App) -> Option<(&Link, String)> {
        let link = self.selected_link()?;
        let input = self.join()?.project.read(cx).value();
        let project = input.trim();
        (!project.is_empty()).then(|| (link, project.to_owned()))
    }

    pub(super) fn target_posting(&self) -> bool {
        self.target().is_some_and(|t| self.posting.contains(&t))
    }

    pub(super) fn notice(&self) -> Option<(bool, &str)> {
        let target = self.view_target()?;
        self.notices
            .get(&target)
            .map(|(err, msg)| (*err, msg.as_str()))
    }

    pub fn can_post(&self) -> bool {
        !self.choosing
            && !self.loading
            && !self.changing_in(&self.project_path)
            && !self.target_posting()
            && self.error.is_none()
            && self.access.as_ref().is_some_and(|a| a.can_post)
    }

    fn target(&self) -> Option<Target> {
        let access = self.access.as_ref()?;
        match self.page {
            Page::List | Page::Sharing => return None,
            Page::Topic(id) if self.visible_thread(id).is_none() => return None,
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

    fn cursor(&self, page: Page) -> Option<u64> {
        match page {
            Page::List if self.more => Some(self.topics.as_ref()?.last()?.last_id),
            Page::Topic(id) if self.visible_thread(id)?.has_more => {
                Some(self.visible_thread(id)?.replies.first()?.id)
            }
            _ => None,
        }
    }

    fn bind(&mut self, access: Access) -> Result<()> {
        if let Some(old) = &self.access
            && (old.board_key != access.board_key || old.binding != access.binding)
        {
            self.topics = None;
            self.more = false;
            self.thread = None;
            anyhow::bail!(CHANGED);
        }
        if self.thread.as_ref().is_some_and(|c| c.access != access) {
            self.thread = None;
        }
        self.access = Some(access);
        Ok(())
    }

    fn apply_page(&mut self, page: Page, data: Value, before: Option<u64>) -> Result<()> {
        let access = Access::read(&data)?;
        if self.access.as_ref() != Some(&access) {
            self.topics = None;
            self.more = false;
            self.thread = None;
            anyhow::bail!(CHANGED);
        }
        match page {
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
                    self.topics = Some(topics);
                } else {
                    self.topics
                        .as_mut()
                        .context("Missing first page of topics.")?
                        .extend(topics);
                }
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
                if before.is_some()
                    && let Some(current) = self.thread.as_mut().filter(|c| {
                        c.path == self.project_path
                            && c.registered == self.registered
                            && c.access == access
                            && c.thread.topic.id == id
                    })
                {
                    thread.replies.append(&mut current.thread.replies);
                }
                // Older topics returns only rows below the last one, so add only what it would miss.
                if before.is_none()
                    && let Some(topics) = &mut self.topics
                {
                    let topic = &thread.topic;
                    let listed = topics.iter().any(|t| t.id == id);
                    let in_window =
                        !self.more || topics.last().is_some_and(|t| topic.last_id > t.last_id);
                    if listed || (self.query.is_empty() && in_window) {
                        topics.retain(|t| t.id != id);
                        topics.push(topic.clone());
                        topics.sort_by_key(|t| std::cmp::Reverse(t.last_id));
                    }
                }
                self.thread = Some(CachedThread {
                    path: self.project_path.clone(),
                    registered: self.registered.clone(),
                    access,
                    thread,
                });
            }
            Page::New | Page::Sharing => {}
        }
        Ok(())
    }
}

impl Spark {
    pub(super) fn open_board(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel_is(Panel::Board) {
            self.clear_popovers();
            self.sidebar.open = false;
            self.return_from_panel(window, cx);
            return;
        }
        let resume = self.overview.resume_board && self.board.registered_in(&self.projects);
        let path = if resume {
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
            let same_clean = self.board.project_path == path
                && self.board.registered_in(&self.projects)
                && self.board.error.is_none()
                && self.board.access.is_some();
            if same_clean {
                self.board.choosing = false;
                self.board.page = Page::List;
                self.picker_focus.focus(window, cx);
                self.refresh_board(cx);
            } else {
                self.select_board_project(path, window, cx);
            }
        } else {
            self.picker_focus.focus(window, cx);
            self.refresh_board(cx);
        }
        self.sidebar.open = narrow_window(window) && self.board.page == Page::List;
    }

    pub(super) fn close_board(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.board.cancel_read();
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
        if !self.panel_is(Panel::Board) {
            return;
        }
        let Some(project) = self.projects.iter().find(|p| p.project_path == path) else {
            return;
        };
        let b = &mut self.board;
        b.cancel_read();
        b.error = None;
        b.project_path = path;
        b.registered = project.created_at.clone();
        b.choosing = false;
        b.page = Page::List;
        b.access = None;
        b.links.clear();
        b.topics = None;
        b.more = false;
        b.thread = None;
        b.query.clear();
        b.search.update(cx, |s, cx| s.set_value("", window, cx));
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
        if !self.panel_is(Panel::Board) || epoch != self.board.epoch {
            return;
        }
        let b = &self.board;
        match page {
            Page::Topic(id) if !b.topics.iter().flatten().any(|t| t.id == id) => return,
            Page::New if !b.can_post() => return,
            Page::Sharing if !self.can_share_board() => return,
            _ => {}
        }
        let b = &mut self.board;
        if let Some(target) = b.view_target()
            && b.notices.get(&target).is_some_and(|(err, _)| !*err)
        {
            b.notices.remove(&target);
        }
        if b.page == Page::List {
            b.change_errors
                .remove(&(b.project_path.clone(), b.registered.clone()));
        }
        b.choosing = false;
        b.page = page;
        self.sidebar.open = page == Page::List && narrow_window(window);
        self.picker_focus.focus(window, cx);
        if page == Page::Sharing
            && let Some(target) = b.view_target()
            && target.host.is_none()
        {
            b.joins.entry(target).or_insert_with(|| {
                let project =
                    cx.new(|cx| InputState::new(window, cx).placeholder("Name, ID or path"));
                cx.subscribe(&project, |_, _, _: &InputEvent, cx| cx.notify())
                    .detach();
                Join {
                    selected: None,
                    project,
                }
            });
        }
        if page == Page::New {
            b.cancel_read();
            if let Some(input) = self.board_editor(window, cx).and_then(|e| e.subject) {
                input.update(cx, |s, cx| s.focus(window, cx));
            }
            cx.notify();
        } else {
            self.refresh_board(cx);
        }
    }

    pub(super) fn search_board(&mut self, cx: &mut Context<Self>) {
        if !self.panel_is(Panel::Board) || self.board.loading || self.board.choosing {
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
        b.topics = None;
        b.more = false;
        self.read_board(Page::List, None, cx);
    }

    pub(super) fn refresh_board(&mut self, cx: &mut Context<Self>) {
        self.read_board(self.board.page, None, cx);
    }

    pub(super) fn older_board(&mut self, page: Page, cx: &mut Context<Self>) {
        if !self.board.loading
            && let Some(cursor) = self.board.cursor(page)
        {
            self.read_board(page, Some(cursor), cx);
        }
    }

    pub(super) fn read_board(&mut self, page: Page, before: Option<u64>, cx: &mut Context<Self>) {
        if !self.panel_is(Panel::Board) {
            return;
        }
        let b = &mut self.board;
        if !b.registered_in(&self.projects) {
            b.check_project(&self.projects);
            cx.notify();
            return;
        }
        if b.changing_in(&b.project_path) {
            cx.notify();
            return;
        }
        b.cancel_read();
        let read_epoch = b.epoch;
        b.error = None;
        b.loading = true;
        let binding = self.api.board_binding(&b.project_path);
        let joining =
            b.page == Page::Sharing && b.access.as_ref().is_some_and(|a| a.binding.is_none());
        let api = self.api.clone();
        let path = b.project_path.clone();
        let query = b.query.clone();
        let missing_topics = b.topics.is_none();
        // Replacing this task cancels both binding and page reads on navigation.
        b.read = Some(cx.spawn(async move |this, cx| {
            let result: Result<()> = async {
                let access = Access::read(&api::json(binding).await?)?;
                let machines = if joining && access.binding.is_none() {
                    links(&api, &access.board_key, &path).await?
                } else {
                    Vec::new()
                };
                let ok = this.update(cx, |v, _| {
                    if !v.panel_is(Panel::Board) || v.board.epoch != read_epoch {
                        return Ok(false);
                    }
                    v.board.bind(access)?;
                    v.board.links = machines;
                    Ok::<_, anyhow::Error>(true)
                })??;
                if !ok {
                    return Ok(());
                }
                let mut pages = Vec::new();
                if matches!(page, Page::List | Page::Topic(_)) {
                    pages.push((page, before));
                }
                // Leaving a shared board must work even when the host cannot serve topics.
                if missing_topics && !matches!(page, Page::List | Page::Sharing) {
                    pages.push((Page::List, None));
                }
                for (page, before) in pages {
                    let data =
                        api::json(api.board_page(&path, page.topic(), &query, before)).await?;
                    this.update(cx, |v, _| {
                        if v.panel_is(Panel::Board) && v.board.epoch == read_epoch {
                            v.board.apply_page(page, data, before)?;
                        }
                        Ok::<_, anyhow::Error>(())
                    })??;
                }
                Ok(())
            }
            .await;
            let _ = this.update(cx, |v, cx| {
                if !v.panel_is(Panel::Board) || v.board.epoch != read_epoch {
                    return;
                }
                v.board.loading = false;
                v.board.error = result.err().map(|e| format!("Board unavailable. {e}"));
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn choose_link(
        &mut self,
        link: &Link,
        epoch: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.panel_is(Panel::Board) {
            return;
        }
        let b = &mut self.board;
        if b.epoch == epoch
            && !b.choosing
            && !b.loading
            && b.links.contains(link)
            && let Some(target) = b.view_target()
            && let Some(join) = b.joins.get_mut(&target)
        {
            join.project.update(cx, |s, cx| s.focus(window, cx));
            if join.selected.as_ref() != Some(link) {
                join.selected = Some(link.clone());
                b.cancel_read();
            }
            cx.notify();
        }
    }

    pub(super) fn toggle_projects(&mut self, epoch: u64, cx: &mut Context<Self>) {
        if self.board.epoch != epoch || !self.can_share_board() || self.board.error.is_some() {
            return;
        }
        let b = &mut self.board;
        let (Some(target), Some(link)) = (b.view_target(), b.selected_link().cloned()) else {
            return;
        };
        let close = b.inspection.expanded();
        b.cancel_read();
        cx.notify();
        if close {
            return;
        }
        let api = self.api.clone();
        let epoch = b.epoch;
        b.inspection = Inspection::Loading;
        b.read = Some(cx.spawn(async move |this, cx| {
            let result = inspect_projects(&api, &link, || check_link(&api, &target, &link)).await;
            let _ = this.update(cx, |v, cx| {
                let b = &mut v.board;
                if b.epoch == epoch && b.selected_link() == Some(&link) {
                    b.inspection = match result {
                        Ok(paths) => Inspection::Paths(paths),
                        Err(e) => Inspection::Failed(e.to_string()),
                    };
                    cx.notify();
                }
            });
        }));
    }

    pub(super) fn use_project_path(
        &mut self,
        epoch: u64,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let b = &self.board;
        if b.epoch == epoch
            && self.can_share_board()
            && b.error.is_none()
            && let Inspection::Paths(paths) = &b.inspection
            && paths.iter().any(|p| p == path)
            && let Some(join) = b.join()
        {
            join.project.update(cx, |s, cx| {
                s.set_value(path.to_owned(), window, cx);
                s.focus(window, cx);
            });
            self.board.cancel_read();
            cx.notify();
        }
    }

    // A local binding can still be left when fetching remote topics failed.
    pub(super) fn can_share_board(&self) -> bool {
        let b = &self.board;
        self.api.remote.is_none()
            && self.panel_is(Panel::Board)
            && !b.choosing
            && !b.loading
            && b.access.as_ref().is_some_and(|a| a.can_post)
            && !self.disconnected
            && !self.removing_project(&b.project_path)
            && !b.registered.is_empty()
            && b.registered_in(&self.projects)
    }

    pub(super) fn sharing_ready(&self, cx: &App) -> bool {
        let b = &self.board;
        b.page == Page::Sharing
            && self.can_share_board()
            && b.error.is_none()
            && !b.writing_in(&b.project_path)
            && !self.schedule.saving_board_in(&b.project_path)
            && (b.access.as_ref().is_some_and(|a| a.binding.is_some()) || b.selection(cx).is_some())
    }

    pub(super) fn change_membership(
        &mut self,
        epoch: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.board.epoch != epoch || !self.sharing_ready(cx) {
            return;
        }
        let b = &mut self.board;
        let Some(target) = b.view_target() else {
            return;
        };
        let join = match &target.host {
            Some(_) => None,
            None => {
                let Some((link, project)) = b.selection(cx) else {
                    return;
                };
                Some((link.clone(), project))
            }
        };
        let project = (target.path.clone(), target.registered.clone());
        b.posting.insert(target.clone());
        // Never send a search from the old board to the new destination.
        self.select_board_project(target.path.clone(), window, cx);
        let api = self.api.clone();
        cx.spawn(async move |this, cx| {
            let mut dispatched = false;
            let result: Result<_> = async {
                if let Some((link, _)) = &join {
                    check_link(&api, &target, link).await?;
                }
                let (binding, projects) = futures_util::try_join!(
                    api::json(api.board_binding(&target.path)),
                    api.list_projects()
                )?;
                this.update(cx, |v, _| target.check(v, &projects, &binding))??;
                let request = api.change_board(
                    &target.path,
                    &target.key,
                    join.as_ref()
                        .map(|(l, p)| (l.environment_id.as_str(), p.as_str())),
                );
                dispatched = true;
                // Joining can take two sequential peer requests (20 s each) plus link repair.
                let ack = api::json_with_timeout(request, 60).await?;
                membership_ack(&ack, join.as_ref().map(|(link, _)| link), &target.path)
            }
            .await;
            let _ = this.update(cx, |v, cx| {
                let b = &mut v.board;
                b.posting.remove(&target);
                match result {
                    Ok((access, message)) => {
                        b.joins.remove(&target);
                        b.notices.insert(
                            Target {
                                page: Page::List,
                                key: access.board_key,
                                host: access.binding,
                                ..target.clone()
                            },
                            (false, message),
                        );
                    }
                    Err(e) => {
                        b.change_errors
                            .insert(project, change_failure(dispatched, &e));
                    }
                }
                // Reads on this path waited for the write, even if it was re-registered.
                if b.project_path == target.path {
                    v.refresh_board(cx);
                }
                cx.notify();
            });
        })
        .detach();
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
            || self.disconnected
            || !self.board.can_post()
            || self.removing_project(&self.board.project_path)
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
                b.notices.insert(target, (true, e.to_string()));
                cx.notify();
                return;
            }
        };
        let api = self.api.clone();
        b.notices.remove(&target);
        b.posting.insert(target.clone());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let topic = target.page.topic();
            let mut dispatched = false;
            let result: Result<_> = async {
                let (binding, projects) = futures_util::try_join!(
                    api::json(api.board_binding(&target.path)),
                    api.list_projects()
                )?;
                this.update(cx, |v, _| target.check(v, &projects, &binding))??;
                dispatched = true;
                let ack = api::json(api.publish(topic, &body)).await?;
                posted(&ack, topic)
            }
            .await;
            let _ = this.update(cx, |v, cx| {
                let on_board = v.panel_is(Panel::Board);
                let b = &mut v.board;
                b.posting.remove(&target);
                match result {
                    Ok((id, notice)) => {
                        b.drafts.remove(&target);
                        let dest = Target {
                            page: Page::Topic(id),
                            ..target.clone()
                        };
                        b.notices.insert(dest.clone(), (false, notice.into()));
                        let viewing_same_board = on_board
                            && !b.choosing
                            && b.project_path == target.path
                            && b.registered == target.registered
                            && b.access.as_ref().is_some_and(|a| {
                                a.board_key == target.key && a.binding == target.host
                            });
                        if viewing_same_board && b.page == target.page {
                            b.page = Page::Topic(id);
                            v.refresh_board(cx);
                        } else if viewing_same_board && b.page == Page::Topic(id) {
                            v.refresh_board(cx);
                        } else if viewing_same_board && b.page == Page::List {
                            if target.page == Page::New {
                                b.notices.insert(
                                    Target {
                                        page: Page::List,
                                        ..target.clone()
                                    },
                                    (false, notice.into()),
                                );
                            }
                            v.refresh_board(cx);
                        }
                    }
                    Err(e) if !dispatched => {
                        b.notices.insert(target, (true, format!("Not posted. {e}")));
                    }
                    Err(e) => {
                        b.notices
                            .insert(target, (true, format!("Post not confirmed. {e}")));
                    }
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

    #[test]
    fn joins_use_the_selected_link_and_verify_the_resolved_destination() {
        let row = json!({"environment_id":"pine","label":"Studio","origin":"https://studio.example","created_at":"first"});
        let list = json!({"environment_id":"east","links":[row]});
        let path = "/local";
        assert!(read_links(list.clone(), "west:/local", path).is_err());
        let mut duplicate = list.clone();
        duplicate["links"] = json!([row, row]);
        assert!(read_links(duplicate, "east:/local", path).is_err());
        let links = read_links(list, "east:/local", path).unwrap();
        let link = &links[0];
        let request = Api::offline()
            .change_board(path, "east:/local", Some((&link.environment_id, "Atlas")))
            .build()
            .unwrap();
        assert_eq!(request.method(), reqwest::Method::PUT);
        assert_eq!(
            serde_json::from_slice::<Value>(request.body().unwrap().as_bytes().unwrap()).unwrap(),
            json!({"project_path":path,"environment":"pine","project":"Atlas"})
        );

        let mut host = json!({"board_key":"pine:/maps/Atlas","can_post":true,
            "binding":{"environment_id":"pine","project_path":"/maps/Atlas"}});
        let local = json!({"board_key":"east:/local","can_post":true,"binding":null});
        assert!(membership_ack(&host, Some(link), path).is_ok());
        assert!(membership_ack(&local, None, path).is_ok());
        assert!(membership_ack(&host, None, path).is_err());
        assert!(membership_ack(&local, None, "/other").is_err());
        host["board_key"] = json!("lake:/maps/Atlas");
        assert!(membership_ack(&host, Some(link), path).is_err());
        host["binding"]["environment_id"] = json!("lake");
        assert!(membership_ack(&host, Some(link), path).is_err());
    }

    #[test]
    fn host_projects_use_a_scoped_get_and_preserve_the_hosts_paths() {
        let api = Api::offline();
        let req = api.link_projects("lab/a").unwrap().build().unwrap();
        assert_eq!(req.method(), reqwest::Method::GET);
        assert_eq!(req.url().path(), "/environments/links/lab%2Fa/projects");
        assert!(req.url().query().is_none() && req.body().is_none());
        assert!(api.link_projects("..").is_err());
        let paths = project_paths(json!([
            {"project_path":"/maps/Atlas", "display_name":"Atlas"},
            {"project_path":r"D:\Field notes\Atlas"}
        ]))
        .unwrap();
        assert_eq!(paths, ["/maps/Atlas", r"D:\Field notes\Atlas"]);
        assert!(project_paths(json!([])).unwrap().is_empty());
        for invalid in [
            json!({}),
            json!([{"project_path":"/ok"},{}]),
            json!([{"project_path":"Atlas"}]),
            json!([{"project_path":"/maps/Atlas "}]),
        ] {
            assert!(project_paths(invalid).is_err());
        }
    }

    #[gpui::test]
    fn refreshing_a_replaced_host_keeps_edits_in_the_join_form(cx: &mut gpui::TestAppContext) {
        setup(cx, |v, w, cx| {
            let mut link: Link = serde_json::from_value(json!({"environment_id":"pine",
                "label":"Studio","origin":"https://studio.example","created_at":"first"}))
            .unwrap();
            v.board_page(Page::Sharing, v.board.epoch, w, cx);
            v.board.cancel_read();
            let input = v.board.join().unwrap().project.clone();
            input.update(cx, |s, cx| s.set_value("Manual", w, cx));
            v.board.links = vec![link.clone()];
            v.choose_link(&link, v.board.epoch, w, cx);
            assert_eq!(v.board.selection(cx).unwrap().1, "Manual");

            v.toggle_projects(v.board.epoch, cx);
            v.refresh_board(cx);
            assert!(matches!(v.board.inspection, Inspection::Closed));
            v.connect(cx);
            assert!(v.board.loading && v.board.read.is_some());
            v.board.cancel_read();
            link.origin = "https://moved.example".into();
            v.board.links = vec![link.clone()];
            assert!(!v.sharing_ready(cx));
            assert_eq!(input.read(cx).value(), "Manual");
            input.update(cx, |s, cx| s.set_value("NewTarget", w, cx));
            v.choose_link(&link, v.board.epoch, w, cx);
            assert_eq!(v.board.selection(cx).unwrap().1, "NewTarget");
        });
    }

    #[gpui::test]
    fn inspection_is_scoped_to_the_current_host_and_never_submits(cx: &mut gpui::TestAppContext) {
        setup(cx, |v, w, cx| {
            let pine: Link = serde_json::from_value(json!({"environment_id":"pine",
                "label":"Studio","origin":"https://studio.example","created_at":"first"}))
            .unwrap();
            let lake = Link {
                environment_id: "lake".into(),
                ..pine.clone()
            };
            v.board_page(Page::Sharing, v.board.epoch, w, cx);
            v.board.cancel_read();
            v.board.links = vec![pine.clone(), lake.clone()];
            v.choose_link(&pine, v.board.epoch, w, cx);
            let input = v.board.join().unwrap().project.clone();
            input.update(cx, |s, cx| s.set_value("Manual", w, cx));
            v.toggle_projects(v.board.epoch, cx);
            assert!(v.sharing_ready(cx));
            assert!(matches!(v.board.inspection, Inspection::Loading));
            v.toggle_projects(v.board.epoch, cx);
            assert!(matches!(v.board.inspection, Inspection::Closed) && v.board.read.is_none());
            v.board.inspection = Inspection::Failed("Unavailable".into());
            v.toggle_projects(v.board.epoch, cx);
            assert!(matches!(v.board.inspection, Inspection::Loading));
            let epoch = v.board.epoch;
            let path = "/maps/Atlas";
            v.board.inspection = Inspection::Paths(vec![path.into()]);
            v.choose_link(&lake, epoch, w, cx);
            assert!(matches!(v.board.inspection, Inspection::Closed) && v.board.read.is_none());
            v.board.inspection = Inspection::Paths(vec![path.into()]);
            v.use_project_path(epoch, path, w, cx);
            v.use_project_path(v.board.epoch, "/unlisted", w, cx);
            assert_eq!(v.board.selection(cx).unwrap().1, "Manual");
            v.use_project_path(v.board.epoch, path, w, cx);
            let (link, project) = v.board.selection(cx).unwrap();
            assert_eq!(link.environment_id, "lake");
            assert_eq!(project, path);
            assert!(v.sharing_ready(cx) && v.board.posting.is_empty());
            v.toggle_projects(v.board.epoch, cx);
            v.connect(cx);
            assert!(matches!(v.board.inspection, Inspection::Closed));
            assert_eq!(input.read(cx).value(), path);
        });
    }

    #[test]
    fn a_missing_reply_is_not_a_rejection() {
        let failure = |status| {
            api::HttpError {
                status: reqwest::StatusCode::from_u16(status).unwrap(),
                detail: "test".into(),
            }
            .into()
        };
        assert!(change_failure(false, &failure(409)).contains("cancelled"));
        assert!(change_failure(true, &failure(409)).contains("rejected"));
        for status in [408, 503] {
            assert!(change_failure(true, &failure(status)).contains("not confirmed"));
        }
    }

    #[gpui::test]
    fn sharing_requires_current_access_and_list_errors_clear_on_navigation(
        cx: &mut gpui::TestAppContext,
    ) {
        setup(cx, |v, w, cx| {
            let key = (v.board.project_path.clone(), v.board.registered.clone());
            v.board.change_errors.insert(key, "Rejected".into());
            v.board.access.as_mut().unwrap().can_post = false;
            v.board_page(Page::Sharing, v.board.epoch, w, cx);
            assert_eq!(v.board.page, Page::List);
            assert!(v.board.change_error().is_some());
            v.board.access.as_mut().unwrap().can_post = true;
            v.board_page(Page::New, v.board.epoch, w, cx);
            assert_eq!(v.board.page, Page::New);
            assert!(v.board.change_error().is_none());
            v.board_page(Page::List, v.board.epoch, w, cx);
            v.board.cancel_read();
            v.projects[0].created_at = "next".into();
            v.board_page(Page::Sharing, v.board.epoch, w, cx);
            assert_eq!(v.board.page, Page::List);
        });
    }

    #[gpui::test]
    fn joining_requires_a_current_link_and_isolates_pending_work(cx: &mut gpui::TestAppContext) {
        setup(cx, |v, w, cx| {
            let link: Link =
                serde_json::from_value(json!({"environment_id":"pine", "label":"Studio",
                "origin":"https://studio.example", "created_at":"first"}))
                .unwrap();
            v.board_page(Page::New, v.board.epoch, w, cx);
            let editor = v.board_editor(w, cx).unwrap();
            let post = v.board.target().unwrap();
            editor
                .message
                .update(cx, |s, cx| s.set_value("Local only", w, cx));
            v.board_page(Page::List, v.board.epoch, w, cx);
            v.board.cancel_read();
            v.board.query = "Private search".into();
            v.board_page(Page::Sharing, v.board.epoch, w, cx);
            assert!(!v.sharing_ready(cx));
            v.board.cancel_read();
            v.board.links.push(link.clone());
            v.choose_link(&link, v.board.epoch, w, cx);
            assert!(!v.sharing_ready(cx));
            let input = v.board.join().unwrap().project.clone();
            input.update(cx, |s, cx| s.set_value("Atlas", w, cx));
            assert!(v.sharing_ready(cx));
            v.board.links[0].created_at = "replacement".into();
            assert!(!v.sharing_ready(cx));
            v.board.links[0] = link;
            v.board.posting.insert(post.clone());
            assert!(!v.sharing_ready(cx));
            v.board.posting.remove(&post);
            let change = v.board.view_target().unwrap();
            v.board.posting.insert(change);
            assert!(!v.sharing_ready(cx));
            v.select_board_project(post.path.clone(), w, cx);
            assert!(v.board.query.is_empty() && v.board.access.is_none() && !v.board.loading);
            assert!(v.project_writing("/east/Atlas") && !v.project_writing("/west"));
            assert_eq!(v.board.drafts[&post].message.read(cx).value(), "Local only");
            v.close_board(w, cx);
            assert!(v.board.changing_in("/east/Atlas"));
            v.projects[0].folder_exists = true;
            v.overview.summaries = true;
            v.triggers.apply(Ok(json!([])));
            v.open_triggers(None, w, cx);
            for action in [
                schedule::Action::New(schedule::Source::BoardReply),
                schedule::Action::Project(post.path),
            ] {
                v.schedule_action(v.schedule.epoch, action, w, cx);
            }
            assert_eq!(v.schedule_block(), Some("Board membership is changing."));
        });
    }

    #[gpui::test]
    fn leaving_requires_confirmation_and_the_same_registration_and_host(
        cx: &mut gpui::TestAppContext,
    ) {
        setup(cx, |v, w, cx| {
            let host = json!({"board_key":"pine:/West + #1", "can_post":true,
                "binding":{"environment_id":"pine","project_path":"/West + #1"}});
            v.board.access = Some(Access::read(&host).unwrap());
            v.board.error = Some("Host offline".into());
            v.board_page(Page::Sharing, v.board.epoch, w, cx);
            v.board.cancel_read();
            let epoch = v.board.epoch;
            let target = v.board.view_target().unwrap();
            assert!(v.sharing_ready(cx) && target.check(v, &v.projects, &host).is_ok());
            let mut other = host.clone();
            other["binding"]["environment_id"] = json!("lake");
            assert!(target.check(v, &v.projects, &other).is_err());
            let mut denied = host.clone();
            denied["can_post"] = json!(false);
            assert!(target.check(v, &v.projects, &denied).is_err());
            let req = v
                .api
                .change_board(&target.path, &target.key, None)
                .build()
                .unwrap();
            assert_eq!(req.method(), reqwest::Method::DELETE);
            assert!(
                req.url()
                    .query_pairs()
                    .any(|(k, v)| k == "board_key" && v == target.key)
            );
            v.board_page(Page::List, epoch, w, cx);
            v.change_membership(epoch, w, cx);
            assert!(!v.board.changing_in(&target.path));
            v.projects[0].created_at = "next".into();
            assert!(target.check(v, &v.projects, &host).is_err());
        });
    }

    #[gpui::test]
    fn board_thread_exposes_post_and_replies_in_order(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let window = cx.open_window(size(px(1100.), px(780.)), |w, cx| {
            let app = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            app.update(cx, |v, cx| {
                v.live = None;
                v.projects.push(Project {
                    project_path: "/Atlas".into(),
                    ..Default::default()
                });
                v.open_board(w, cx);
                let b = &mut v.board;
                b.cancel_read();
                b.page = Page::Topic(1);
                let data = json!({
                    "board_key":"east", "binding":null, "can_post":true, "has_more":false,
                    "topic":{"id":1,"subject":"Maps","author":"user","created_at":"t",
                             "updated_at":"t","reply_count":2,"last_id":3},
                    "message":"Where?",
                    "replies":[{"id":2,"author":"pine","created_at":"u","message":"Here."},
                               {"id":3,"author":"user","created_at":"v","message":"Thanks."}]
                });
                b.bind(Access::read(&data).unwrap()).unwrap();
                b.apply_page(
                    Page::List,
                    json!({
                        "board_key":"east", "binding":null, "can_post":true, "has_more":false,
                        "topics":[data["topic"]]
                    }),
                    None,
                )
                .unwrap();
                b.apply_page(b.page, data, None).unwrap();
            });
            Root::new(app, w, cx)
        });
        let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
        cx.simulate_accessibility_activation();
        cx.run_until_parked();
        let tree: Value =
            serde_json::from_str(&cx.update(|w, _| w.debug_a11y_tree_json().unwrap())).unwrap();
        let labels = tree.to_string();
        for label in [
            "New board topic",
            "Change board project",
            "Search topics in",
            "Open topic #1",
            "Post reply to #1",
        ] {
            assert!(labels.contains(label), "{label}");
        }
        assert!(!labels.contains("Add project"));
        let nodes = tree["nodes"].as_object().unwrap();
        assert!(
            nodes
                .values()
                .filter_map(|node| node["children"].as_array())
                .any(|children| {
                    children
                        .iter()
                        .map(|id| &nodes[id.as_str().unwrap()]["aria"])
                        .filter(|aria| aria["role"] == "Group")
                        .filter_map(|aria| aria["label"].as_str())
                        .eq([
                            "Maps. Topic ID 1 · User · t. Where?",
                            "pine · u. Here.",
                            "User · v. Thanks.",
                        ])
                }),
            "{tree}"
        );
    }

    #[gpui::test]
    fn board_sidebar_search_keeps_detail_and_drafts_and_drawer_selects(
        cx: &mut gpui::TestAppContext,
    ) {
        setup(cx, |v, w, cx| {
            let topic = json!({"id":1,"subject":"First","author":"user","created_at":"t","updated_at":"t","reply_count":0,"last_id":1});
            let list = json!({"board_key":"east","binding":null,"can_post":true,"topics":[topic],"has_more":false});
            v.board.apply_page(Page::List, list.clone(), None).unwrap();
            v.sidebar.open = true;
            v.board_page(Page::Topic(1), v.board.epoch, w, cx);
            assert!(!v.sidebar.open);
            v.board.cancel_read();
            let thread = json!({"board_key":"east","binding":null,"can_post":true,"topic":topic,"message":"hello","replies":[],"has_more":false});
            v.board
                .apply_page(Page::Topic(1), thread.clone(), None)
                .unwrap();
            let draft = v.board_editor(w, cx).unwrap().message;
            draft.update(cx, |s, cx| s.set_value("Keep", w, cx));
            v.board
                .search
                .update(cx, |s, cx| s.set_value("Other", w, cx));
            v.search_board(cx);
            v.board.cancel_read();
            // A thread refresh after an interrupted search cannot supply its results.
            v.board.apply_page(Page::Topic(1), thread, None).unwrap();
            assert!(v.board.topics.is_none());
            let mut filtered = list;
            filtered["topics"] = json!([]);
            v.board.apply_page(Page::List, filtered, None).unwrap();
            assert_eq!(v.board.query, "Other");
            assert!(v.board.topics.as_ref().unwrap().is_empty());
            assert_eq!(v.board.page, Page::Topic(1));
            assert_eq!(
                v.board_editor(w, cx).unwrap().message.read(cx).value(),
                "Keep"
            );
            v.board_page(Page::Sharing, v.board.epoch, w, cx);
            assert_eq!(v.board.page, Page::Sharing);
            v.board.cancel_read();
            v.sidebar.open = true;
            v.board_page(Page::New, v.board.epoch, w, cx);
            assert!(!v.sidebar.open);
            assert_eq!(v.board.page, Page::New);
        });
    }

    #[gpui::test]
    fn topic_refresh_respects_the_loaded_page_window(cx: &mut gpui::TestAppContext) {
        setup(cx, |v, _, _| {
            let b = &mut v.board;
            let topic = |id: u64| json!({"id":id,"subject":"Trail","author":"user","created_at":"t","updated_at":"t","reply_count":0,"last_id":id});
            let page = |topics: Value, more: bool| json!({"board_key":"east","binding":null,"can_post":true,"topics":topics,"has_more":more});
            let thread = |id| json!({"board_key":"east","binding":null,"can_post":true,"topic":topic(id),"message":"hello","replies":[],"has_more":false});
            let ids = |b: &Board| {
                b.topics
                    .as_ref()
                    .unwrap()
                    .iter()
                    .map(|t| t.id)
                    .collect::<Vec<_>>()
            };
            b.apply_page(Page::Topic(10), thread(10), None).unwrap();
            assert!(b.topics.is_none());
            b.apply_page(Page::List, page(json!([topic(30), topic(20)]), true), None)
                .unwrap();
            b.apply_page(Page::Topic(10), thread(10), None).unwrap();
            assert_eq!(ids(b), [30, 20]);
            b.apply_page(Page::Topic(25), thread(25), None).unwrap();
            assert_eq!(ids(b), [30, 25, 20]);
            b.apply_page(
                Page::List,
                page(json!([topic(10)]), false),
                b.cursor(Page::List),
            )
            .unwrap();
            assert_eq!(ids(b), [30, 25, 20, 10]);
            b.apply_page(Page::List, page(json!([]), false), None)
                .unwrap();
            b.apply_page(Page::Topic(10), thread(10), None).unwrap();
            assert_eq!(ids(b), [10]);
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
                assert!(b.apply_page(b.page, other, None).is_err());
                assert!(b.topics.is_none());
            }
            b.apply_page(b.page, data.clone(), None).unwrap();
            assert_eq!(b.cursor(b.page), Some(9));
            assert!(
                b.apply_page(b.page, data.clone(), b.cursor(b.page))
                    .is_err()
            );
            data["topic"] = topic;
            data["message"] = json!("Hello");
            data["replies"] = json!([{"id":9,"author":"user","created_at":"t","message":"latest"}]);
            b.page = Page::Topic(2);
            assert!(b.apply_page(b.page, data.clone(), None).is_err());
            b.page = Page::Topic(1);
            b.apply_page(b.page, data.clone(), None).unwrap();
            assert_eq!(b.cursor(b.page), Some(9));
            data["replies"][0]["id"] = json!(4);
            data["has_more"] = json!(false);
            b.apply_page(b.page, data, b.cursor(b.page)).unwrap();
            assert_eq!(b.cursor(b.page), None);
            assert_eq!(
                b.visible_thread(1)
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
            assert!(v.board.posting.is_empty());
            assert_eq!(v.board_editor(w, cx).unwrap().message, editor.message);
            v.board.access.as_mut().unwrap().can_post = true;
            let epoch = v.board.epoch;
            v.projects[0].created_at = "replacement".into();
            v.board.check_project(&v.projects);
            v.post_board(epoch, cx);
            assert!(v.board.posting.is_empty() && !v.board.can_post());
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
            assert!(v.board.posting.is_empty());
        });
    }

    #[gpui::test]
    fn board_reuses_matching_thread_and_scopes_posts_without_blocking_navigation(
        cx: &mut gpui::TestAppContext,
    ) {
        setup(cx, |v, w, cx| {
            let topic = json!({"id":1,"subject":"First","author":"user","created_at":"t","updated_at":"t","reply_count":1,"last_id":9});
            let list = json!({"board_key":"east","binding":null,"can_post":true,"topics":[topic],"has_more":false});
            v.board
                .apply_page(v.board.page, list.clone(), None)
                .unwrap();
            v.board_page(Page::Topic(1), v.board.epoch, w, cx);
            v.board.read = None;
            v.board.loading = false;
            let thread = json!({
                "board_key":"east","binding":null,"can_post":true,
                "topic":topic,"message":"Hello","replies":[{"id":9,"author":"user","created_at":"t","message":"latest"}],"has_more":false
            });
            v.board.apply_page(v.board.page, thread, None).unwrap();
            assert!(v.board.visible_thread(1).is_some());

            // Navigating to List and back keeps the matching thread while refreshing, with posting disabled.
            v.board_page(Page::List, v.board.epoch, w, cx);
            v.board.read = None;
            v.board.loading = false;
            v.board_page(Page::Topic(1), v.board.epoch, w, cx);
            assert!(v.board.loading && !v.board.can_post());
            assert_eq!(v.board.visible_thread(1).unwrap().message, "Hello");

            // Changing permissions or board key immediately invalidates cached thread provenance.
            v.board.access.as_mut().unwrap().can_post = false;
            assert!(v.board.visible_thread(1).is_none());
            v.board.access.as_mut().unwrap().can_post = true;
            assert!(v.board.visible_thread(1).is_some());

            // Closing and reopening the same registered project keeps topics and matching thread while refreshing.
            v.board.read = None;
            v.board.loading = false;
            v.close_board(w, cx);
            v.open_board(w, cx);
            assert!(v.board.loading && !v.board.can_post() && v.board.page == Page::List);
            assert_eq!(v.board.topics.as_ref().unwrap().len(), 1);
            assert!(v.board.visible_thread(1).is_some());

            // A post in flight for Topic(1) only blocks Topic(1), never navigation or Close.
            v.board.read = None;
            v.board.loading = false;
            v.board_page(Page::Topic(1), v.board.epoch, w, cx);
            v.board.read = None;
            v.board.loading = false;
            let target = v.board.target().unwrap();
            v.board.posting.insert(target.clone());
            assert!(v.board.target_posting() && !v.board.can_post());
            v.board_page(Page::List, v.board.epoch, w, cx);
            assert_eq!(v.board.page, Page::List);
            v.close_board(w, cx);
            assert!(!v.panel_is(Panel::Board));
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
