//! Chat and project actions. Live summaries own chat state, including tombstones.
use super::*;
use std::collections::HashSet;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Target {
    Chat(String),
    // Project IDs are path-derived. A new registration can reuse both.
    Project(String, String),
}

#[derive(Clone)]
pub(super) enum Action {
    Rename(String),
    Fork,
    Delete,
    Pin(bool),
    Remove,
}

impl Target {
    pub(super) fn project<'a>(&self, projects: &'a [Project]) -> Option<&'a Project> {
        let Self::Project(path, created) = self else {
            return None;
        };
        projects.iter().find(|p| {
            !p.is_default
                && !created.is_empty()
                && p.project_path == *path
                && p.created_at == *created
        })
    }

    pub(super) fn path<'a>(&self, view: &'a Spark) -> Option<&'a str> {
        match self {
            Self::Chat(id) => Some(&view.chats.get(id)?.project_path),
            Self::Project(..) => Some(&self.project(&view.projects)?.project_path),
        }
    }
}

const UNCERTAIN_FORK: &str =
    "A copy may exist. Check the sidebar, then clear /fork before trying again.";
const FORK_CREATED: &str = "Copy created. Check the sidebar and clear /fork before making another.";
const MANAGE_UNCERTAIN_FORK: &str = "A copy may exist. Check the sidebar before trying again.";
const MANAGE_FORK_CREATED: &str = "Copy created. Check the sidebar before making another.";
const UNCERTAIN_TITLE: &str = "Title change not confirmed. Check the current chat title.";
const NOT_SENT: &str = "Nothing sent. Check the chat and try again.";

#[derive(Clone)]
struct ChatSnapshot {
    id: String,
    path: String,
    created: String,
    handle: String,
    title: String,
    revision: i64,
    manual: bool,
    generation: String,
    watermark: u64,
}

impl ChatSnapshot {
    fn matches_source(&self, chat: &Chat) -> bool {
        chat.local()
            && chat.handle == self.handle
            && chat.project_path == self.path
            && chat.created_at == self.created
    }

    fn unchanged(&self, chat: &Chat, fork: bool) -> bool {
        self.matches_source(chat)
            && chat.title == self.title
            && chat.metadata.manual_title == self.manual
            && (!fork
                || (!chat.running
                    && !chat.needs_attention
                    && chat.metadata.revision == self.revision))
    }
}

enum ChatOutcome {
    Renamed { title: String, revision: i64 },
    Forked(Value),
}

#[derive(Debug, PartialEq)]
enum CommandError {
    NotSent,
    Rejected(&'static str),
    UncertainTitle,
    UncertainFork,
}

enum CommandEntry {
    Slash { epoch: u64, text: String },
    Manage,
}

fn classify_command_error(error: &anyhow::Error, fork: bool) -> CommandError {
    match api::http_error(error).map(|e| e.status.as_u16()) {
        Some(403) => CommandError::Rejected(api::FORBIDDEN),
        Some(400 | 404 | 409 | 422) if fork => {
            CommandError::Rejected("Fork rejected. Check the chat is idle before retrying.")
        }
        Some(400 | 404 | 409 | 422) => {
            CommandError::Rejected("Rename rejected. Check the chat and title.")
        }
        _ if fork => CommandError::UncertainFork,
        _ => CommandError::UncertainTitle,
    }
}

fn renamed(mut ack: Value, generation: &str, id: &str, title: &str) -> Option<Chat> {
    let revision = ack["revision"].as_str()?.parse::<i64>().ok()?;
    let batch: Batch = serde_json::from_value(ack["changes"].take()).ok()?;
    if batch.generation != generation || ack["generation"] != generation {
        return None;
    }
    let payload = batch.conversation(id)?;
    if payload["metadata"]["conversation_id"] != id || payload["metadata"]["title"] != title {
        return None;
    }
    let chat: Chat = serde_json::from_value(payload).ok()?;
    (chat.local()
        && chat.metadata.manual_title
        && chat.title == title
        && chat.metadata.revision == revision)
        .then_some(chat)
}

fn verify_fork_ack<'a>(snap: &ChatSnapshot, data: &'a Value) -> Option<(&'a str, u64)> {
    // No source ID or idempotency key is echoed by the fork endpoint.
    // Verify a fresh same-project chat, including its creation revision.
    let dest = data["conversation_id"]
        .as_str()
        .filter(|s| !s.is_empty() && *s != snap.id && !matches!(*s, "." | ".."))?;
    let rev = data["revision"].as_u64().filter(|r| *r > snap.watermark)?;
    if data["project_path"] != snap.path {
        return None;
    }
    Some((dest, rev))
}

fn verify_fork_copy(
    snap: &ChatSnapshot,
    data: &Value,
    rev: u64,
    generation: &str,
    copy: &Chat,
) -> bool {
    let expected_title: String = format!("Fork of {}", snap.title)
        .chars()
        .take(160)
        .collect();
    generation == snap.generation
        && copy.local()
        && copy.project_path == snap.path
        && !copy.handle.is_empty()
        && copy.handle != snap.handle
        && data["conversation_handle"] == copy.handle
        && copy.metadata.revision as u64 == rev
        && copy.title == expected_title
}

fn apply_renamed(live: &mut Chat, title: String, revision: i64) -> Result<(), &'static str> {
    if live.metadata.revision > revision && live.title != title {
        Err(UNCERTAIN_TITLE)
    } else {
        live.title = title;
        live.metadata.manual_title = true;
        Ok(())
    }
}

impl Spark {
    pub(super) fn removing_project(&self, path: &str) -> bool {
        self.pending_actions.iter().any(|(target, action)| {
            matches!((target, action), (Target::Project(p, _), Action::Remove) if p == path)
        })
    }

    fn chat_project(&self, id: &str) -> Option<&str> {
        self.chats
            .get(id)
            .or_else(|| self.drafts.get(id)?.blank.as_deref())
            .map(|c| c.project_path.as_str())
    }

    pub(super) fn deleting_chat(&self, id: &str) -> bool {
        self.pending_actions
            .iter()
            .any(|(target, action)| match target {
                Target::Chat(chat) => chat == id && matches!(action, Action::Delete),
                Target::Project(path, _) => {
                    matches!(action, Action::Remove) && self.chat_project(id) == Some(path)
                }
            })
    }

    pub(super) fn chat_action_pending(&self, id: &str) -> bool {
        self.deleting_chat(id)
            || self
                .pending_actions
                .keys()
                .any(|t| matches!(t, Target::Chat(chat) if chat == id))
    }

    fn writing_chat(&self, id: &str) -> bool {
        self.chat_write_pending(id)
            || self.drafts.get(id).is_some_and(|d| {
                d.attachments.pending()
                    || d.instructions.as_ref().is_some_and(|e| e.busy)
                    || d.answer_pending()
            })
    }

    pub(super) fn target_busy(&self, target: &Target) -> bool {
        match target {
            Target::Chat(id) => self.chat_action_pending(id) || self.writing_chat(id),
            Target::Project(path, _) => self
                .pending_actions
                .keys()
                .any(|t| matches!(t, Target::Project(p, _) if p == path)),
        }
    }

    pub(super) fn project_writing(&self, path: &str) -> bool {
        self.board.writing_in(path)
            || self.schedule.saving_in(path)
            || self
                .pending_actions
                .keys()
                .any(|t| matches!(t, Target::Chat(id) if self.chat_project(id) == Some(path)))
            || self
                .drafts
                .keys()
                .any(|id| self.chat_project(id) == Some(path) && self.writing_chat(id))
    }

    fn chat_snapshot(&self, id: &str, generation: Option<String>) -> Option<ChatSnapshot> {
        let chat = self.chats.get(id)?;
        let generation = generation?;
        Some(ChatSnapshot {
            id: id.to_owned(),
            path: chat.project_path.clone(),
            created: chat.created_at.clone(),
            handle: chat.handle.clone(),
            title: chat.title.clone(),
            revision: chat.metadata.revision,
            manual: chat.metadata.manual_title,
            generation,
            watermark: self.summary_revision,
        })
    }

    fn command_source(&self, snap: &ChatSnapshot) -> Option<&Chat> {
        let generation = self
            .summary_generation
            .as_ref()
            .or(self.history.generation.as_ref())?;
        self.chats
            .get(&snap.id)
            .filter(|c| *generation == snap.generation && snap.matches_source(c))
    }

    // Keep the command with its source draft until we have verified the result.
    pub(super) fn chat_command(&mut self, action: Action, w: &mut Window, cx: &mut Context<Self>) {
        let Some((id, _)) = self.selected() else {
            return;
        };
        let id = id.to_owned();
        let entry = CommandEntry::Slash {
            epoch: self.slash.epoch,
            text: self.composer.read(cx).value().to_string(),
        };
        self.run_chat_command(&id, action, entry, w, cx);
    }

    fn run_chat_command(
        &mut self,
        id: &str,
        action: Action,
        entry: CommandEntry,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(action, Action::Rename(_) | Action::Fork)
            || self.target_busy(&Target::Chat(id.to_owned()))
        {
            return;
        }
        let generation = match entry {
            CommandEntry::Slash { .. } => self.history.generation.clone(),
            CommandEntry::Manage => self
                .summary_generation
                .clone()
                .or_else(|| self.history.generation.clone()),
        };
        let Some(snap) = self.chat_snapshot(id, generation) else {
            return;
        };
        let fork = matches!(action, Action::Fork);
        let api = self.api.clone();
        let Some(request) =
            api.management_request(&Target::Chat(snap.id.clone()), &snap.path, &action)
        else {
            return;
        };
        self.pending_actions
            .insert(Target::Chat(id.to_owned()), action.clone());
        if let Some(draft) = self.drafts.get_mut(id) {
            draft.error = None;
        }
        self.error = None;
        cx.notify();
        cx.spawn_in(w, async move |this, cx| {
            let result = async {
                let fresh = api.read_chat(&snap.id, &snap.path).await;
                if !fresh.is_some_and(|(g, c)| g == snap.generation && snap.unchanged(&c, fork))
                    || !this
                        .update(cx, |v, _| {
                            !v.disconnected
                                && v.command_source(&snap)
                                    .is_some_and(|c| snap.unchanged(c, fork))
                        })
                        .unwrap_or(false)
                {
                    return Err(CommandError::NotSent);
                }
                let data = api::json(request)
                    .await
                    .map_err(|e| classify_command_error(&e, fork))?;
                match action {
                    Action::Rename(name) => {
                        let saved = renamed(data, &snap.generation, &snap.id, &name)
                            .filter(|c| {
                                snap.matches_source(c) && c.metadata.revision >= snap.revision
                            })
                            .ok_or(CommandError::UncertainTitle)?;
                        // The acknowledgement carries the committed row and its revision.
                        Ok(ChatOutcome::Renamed {
                            title: saved.title,
                            revision: saved.metadata.revision,
                        })
                    }
                    Action::Fork => {
                        let (dest, rev) =
                            verify_fork_ack(&snap, &data).ok_or(CommandError::UncertainFork)?;
                        let (g, copy) = api
                            .read_chat(dest, &snap.path)
                            .await
                            .ok_or(CommandError::UncertainFork)?;
                        if !verify_fork_copy(&snap, &data, rev, &g, &copy) {
                            return Err(CommandError::UncertainFork);
                        }
                        Ok(ChatOutcome::Forked(data))
                    }
                    _ => unreachable!(),
                }
            }
            .await;
            let _ = this.update_in(cx, |v, w, cx| {
                v.finish_chat_command(&snap, &entry, result, w, cx);
            });
        })
        .detach();
    }

    fn finish_chat_command(
        &mut self,
        snap: &ChatSnapshot,
        entry: &CommandEntry,
        result: Result<ChatOutcome, CommandError>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_actions.remove(&Target::Chat(snap.id.clone()));
        cx.notify();
        let slash = matches!(entry, CommandEntry::Slash { .. });
        if self.command_source(snap).is_none() {
            let warning = match result {
                Ok(ChatOutcome::Forked(_)) | Err(CommandError::UncertainFork) => {
                    MANAGE_UNCERTAIN_FORK
                }
                Err(CommandError::NotSent) => NOT_SENT,
                Err(CommandError::Rejected(message)) => message,
                _ => UNCERTAIN_TITLE,
            };
            self.error = Some(format!("@{} · {warning}", snap.handle));
            return;
        }
        let current = match entry {
            CommandEntry::Slash { epoch, .. } => {
                self.active.as_ref() == Some(&snap.id)
                    && self.slash.epoch == *epoch
                    && self.chat_visible()
                    && self.history_ready()
                    && !self.disconnected
            }
            CommandEntry::Manage => self.target.as_ref() == Some(&Target::Chat(snap.id.clone())),
        };
        let report = |v: &mut Self, message: &str| {
            if current {
                v.error = Some(message.to_owned());
            } else {
                v.drafts.entry(snap.id.clone()).or_default().error = Some(message.to_owned());
            }
        };
        let clear_manage = |v: &mut Self| {
            if !slash && current {
                v.clear_management();
            }
        };
        let warn_fork = |v: &mut Self, slash_msg, manage_msg: &str| {
            if slash {
                if let Some(d) = v.drafts.get_mut(&snap.id) {
                    d.fork_notice = Some(slash_msg);
                }
            } else {
                clear_manage(v);
                report(v, manage_msg);
            }
        };
        match result {
            Ok(ChatOutcome::Forked(data))
                if current
                    && if slash {
                        self.can_send(cx)
                    } else {
                        !self.disconnected
                    } =>
            {
                match self.open_created(&snap.path, Some(&snap.id), data, w, cx) {
                    Ok(()) if slash => {
                        // select() has stored the old composer in the source draft.
                        if let Some(draft) = self.drafts.get_mut(&snap.id) {
                            draft.text.clear();
                            draft.composed_in = None;
                        }
                    }
                    Ok(()) => {}
                    Err(_) => warn_fork(self, UNCERTAIN_FORK, MANAGE_UNCERTAIN_FORK),
                }
            }
            Ok(ChatOutcome::Forked(_)) => warn_fork(self, FORK_CREATED, MANAGE_FORK_CREATED),
            Ok(ChatOutcome::Renamed { title, revision }) => {
                clear_manage(self);
                let applied = apply_renamed(self.chats.get_mut(&snap.id).unwrap(), title, revision);
                if let Err(err) = applied {
                    report(self, err);
                } else if let CommandEntry::Slash { text, .. } = entry {
                    if self.active.as_ref() == Some(&snap.id) {
                        if self.composer.read(cx).value().as_ref() == text {
                            self.composer.update(cx, |s, cx| {
                                s.set_value("", w, cx);
                                if current {
                                    s.focus(w, cx);
                                }
                            });
                            self.track_draft_mode(cx);
                        }
                    } else if let Some(d) = self.drafts.get_mut(&snap.id)
                        && d.text == *text
                    {
                        d.text.clear();
                        if !d.attachments.has_files() {
                            d.composed_in = None;
                        }
                    }
                }
            }
            Err(CommandError::UncertainFork) => {
                warn_fork(self, UNCERTAIN_FORK, MANAGE_UNCERTAIN_FORK);
            }
            Err(CommandError::UncertainTitle) => {
                clear_manage(self);
                report(self, UNCERTAIN_TITLE);
            }
            Err(CommandError::NotSent) => report(self, NOT_SENT),
            Err(CommandError::Rejected(msg)) => report(self, msg),
        }
    }

    pub(super) fn manage(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending_actions.contains_key(&target)
            || self.disconnected
            || target.path(self).is_none()
        {
            return;
        }
        self.leave_overlays(cx);
        self.target = Some(target);
        self.picker_focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn clear_management(&mut self) {
        self.target = None;
        self.management = Default::default();
    }

    pub(super) fn close_management(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_management();
        self.return_from_panel(window, cx);
    }

    pub(super) fn check_management(&mut self, batch: &Batch) {
        let Some(target) = &self.target else { return };
        // Don't keep a confirmation open across a rename, tombstone, or
        // change to the set of chats the user was asked to remove.
        if batch.rows.iter().any(|row| {
            let old = self.chats.get(&row.id);
            match target {
                Target::Chat(id) => {
                    *id == row.id
                        && (row.deleted
                            || old.is_none_or(|c| {
                                row.payload["title"] != c.title
                                    || row.payload["project_path"] != c.project_path
                            }))
                }
                Target::Project(path, _) => {
                    old.is_some_and(|c| c.project_path == *path)
                        != (!row.deleted && row.payload["project_path"] == *path)
                }
            }
        }) {
            self.clear_management();
        }
    }

    pub(super) fn run_action(
        &mut self,
        target: &Target,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.target_busy(target)
            || (matches!(action, Action::Remove)
                && target.path(self).is_some_and(|p| self.project_writing(p)))
            || self.disconnected
            || (self.target.as_ref() != Some(target)
                && !matches!((target, &action), (Target::Project(..), Action::Pin(_))))
            || self.management.confirm != matches!(action, Action::Delete | Action::Remove)
        {
            return;
        }
        if let (Target::Chat(id), Action::Rename(_) | Action::Fork) = (target, &action) {
            self.run_chat_command(id, action, CommandEntry::Manage, window, cx);
            return;
        }
        let Some(path) = target.path(self).map(str::to_owned) else {
            return;
        };
        let Some(request) = self.api.management_request(target, &path, &action) else {
            return;
        };
        let target = target.clone();
        let api = self.api.clone();
        let generation = self.summary_generation.clone();
        let affected = self.affected_chats(&target, &action);
        self.pending_actions.insert(target.clone(), action.clone());
        self.error = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = async {
                // Pin only changes the registration. Destructive actions also check
                // the exact chats confirmed at click time, even after navigating.
                let registry = async {
                    if matches!(target, Target::Project(..)) {
                        let projects = api.list_projects().await?;
                        ensure!(
                            target.project(&projects).is_some(),
                            "The project registration changed."
                        );
                    }
                    Ok::<_, anyhow::Error>(())
                };
                let members = async {
                    if let Some(expected) = &affected {
                        let summary = api::json(api.summaries(&path)).await?;
                        ensure!(summary["project_path"] == path, "The project path changed.");
                        let rows: Batch = serde_json::from_value(summary)?;
                        ensure!(
                            generation.as_ref() == Some(&rows.generation)
                                && expected.matches(&rows),
                            "The affected chats changed. Check the target again."
                        );
                    }
                    Ok::<_, anyhow::Error>(())
                };
                futures_util::try_join!(registry, members)?;
                let current = this.update(cx, |v, _| {
                    !v.disconnected
                        && v.summary_generation == generation
                        && target.path(v) == Some(&path)
                        && v.affected_chats(&target, &action) == affected
                })?;
                ensure!(current, "The target changed. Check it again.");
                api::json(request).await
            }
            .await;
            let _ = this.update_in(cx, |view, _window, cx| {
                view.pending_actions.remove(&target);
                let current = view.target.as_ref() == Some(&target);
                if matches!(target, Target::Project(..)) {
                    view.load_projects(cx);
                }
                let applied = result.and_then(|data| {
                    match (&target, action) {
                        (Target::Chat(id), Action::Delete) => ensure!(
                            data["status"] == "deleted"
                                && data["conversation_id"] == *id
                                && data["project_path"] == path,
                            "Unexpected chat deletion response."
                        ),
                        (_, Action::Pin(pin)) => ensure!(
                            data["project_path"] == path && data["is_favorite"] == pin,
                            "Unexpected project pin response."
                        ),
                        (_, Action::Remove) => ensure!(
                            data["status"] == "deleted" && data["project_path"] == path,
                            "Unexpected project removal response."
                        ),
                        _ => {}
                    }
                    if current {
                        view.clear_management();
                    }
                    Ok(())
                });
                if let Err(error) = applied {
                    let name = match &target {
                        Target::Chat(id) => view.chats.get(id).map_or(id.as_str(), |c| &c.handle),
                        Target::Project(path, _) => path,
                    };
                    view.error = Some(format!("{name} · Change not confirmed. {error}"));
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn affected_chats(&self, target: &Target, action: &Action) -> Option<Affected> {
        match target {
            Target::Project(path, _) if matches!(action, Action::Remove) => {
                Some(Affected::Project(
                    self.chats
                        .iter()
                        .filter(|(_, c)| c.project_path == *path)
                        .map(|(id, _)| id.clone())
                        .collect(),
                ))
            }
            Target::Chat(id) => self.chats.get(id).map(|c| Affected::Chat {
                id: id.clone(),
                title: c.title.clone(),
                handle: c.handle.clone(),
                created: c.created_at.clone(),
            }),
            _ => None,
        }
    }
}

#[derive(PartialEq)]
enum Affected {
    Project(HashSet<String>),
    Chat {
        id: String,
        title: String,
        handle: String,
        created: String,
    },
}

impl Affected {
    fn matches(&self, batch: &Batch) -> bool {
        let mut rows = batch.rows.iter().filter(|r| !r.deleted);
        match self {
            Self::Chat {
                id,
                title,
                handle,
                created,
            } => rows.any(|r| {
                r.id == *id
                    && r.payload["title"] == *title
                    && r.payload["handle"] == *handle
                    && r.payload["created_at"] == *created
            }),
            Self::Project(ids) => *ids == rows.map(|r| r.id.clone()).collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rename_requires_the_manual_title_on_the_expected_chat() {
        let mut ack = json!({"generation":"one", "revision":"7", "changes":{
            "generation":"one", "rows":[{"kind":"conversation", "id":"a", "conversation_id":"a",
            "revision":"7", "deleted":false, "payload":{
            "metadata":{"revision":7,"conversation_id":"a","manual_title":true,"title":"Same"},
            "scope":"workspace","title":"Same","project_path":"Atlas","handle":"bay",
            "created_at":"first","updated_at":"now","preview":"","running":false,"needs_attention":false
        }}]}});
        assert!(renamed(ack.clone(), "one", "a", "Same").is_some());
        assert!(renamed(ack.clone(), "two", "a", "Same").is_none());
        assert!(renamed(ack.clone(), "one", "b", "Same").is_none());
        assert!(renamed(ack.clone(), "one", "a", "Other").is_none());
        ack["changes"]["rows"][0]["payload"]["metadata"]["manual_title"] = json!(false);
        assert!(renamed(ack, "one", "a", "Same").is_none());
    }

    #[gpui::test]
    fn local_and_linked_chat_commands_guard_running_and_uncertain_forks(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let link = serde_json::from_value(json!({
                "environment_id":"west","label":"Studio","origin":"https://example.test",
                "created_at":"today","link_revision":"first"
            }))
            .unwrap();
            for api in [
                Api::offline(),
                Api::offline().workspace(&link, "one".into()).unwrap(),
            ] {
                cx.new(|cx| Spark::new(api, w, cx)).update(cx, |v, cx| {
                    v.active = Some("a".into());
                    v.page = BasePage::Chat;
                    v.overview.summaries = true;
                    v.history.generation = Some("one".into());
                    let chat = v.chats.entry("a".into()).or_default();
                    chat.scope = "workspace".into();
                    chat.metadata.revision = 1;
                    chat.metadata.settings_revision = Some(0);
                    chat.metadata.chat_mode = Some(mode::Mode::Chat);
                    chat.running = true;
                    v.drafts.entry("a".into()).or_default();
                    v.composer
                        .update(cx, |s, cx| s.set_value("/instructions", w, cx));
                    assert!(v.can_send(cx));
                    v.send(w, cx);
                    assert!(v.instructions_editor().is_some());
                    v.return_from_panel(w, cx);
                    v.composer
                        .update(cx, |s, cx| s.set_value("/rename Trail", w, cx));
                    assert!(v.can_send(cx));
                    v.composer.update(cx, |s, cx| s.set_value("/fork", w, cx));
                    assert!(!v.can_send(cx));
                    v.chats.get_mut("a").unwrap().running = false;
                    assert!(v.can_send(cx));
                    v.pending_actions
                        .insert(Target::Chat("b".into()), Action::Fork);
                    assert!(v.can_send(cx));
                    v.pending_actions
                        .insert(Target::Chat("a".into()), Action::Fork);
                    assert!(!v.can_send(cx));
                    v.pending_actions.clear();
                    v.drafts.get_mut("a").unwrap().fork_notice = Some(UNCERTAIN_FORK);
                    assert!(!v.can_send(cx));
                    v.composer.update(cx, |s, cx| s.set_value("", w, cx));
                    v.track_draft_mode(cx);
                    assert!(v.drafts["a"].fork_notice.is_none());
                });
            }
        });
    }

    #[test]
    fn project_actions_bind_the_registration_and_pin_only_changes_the_star() {
        let path = "/tmp/North + Bay #9";
        let project = Target::Project(path.into(), "first".into());
        let mut registration = Project {
            project_path: path.into(),
            created_at: "first".into(),
            ..Default::default()
        };
        let matches = |p: &Project| project.project(std::slice::from_ref(p)).is_some();
        assert!(matches(&registration)); // missing folder can still be removed
        registration.is_default = true;
        assert!(!matches(&registration));
        registration.is_default = false;
        registration.created_at = "second".into();
        assert!(!matches(&registration));

        let api = Api::offline();
        let request = |action| {
            api.management_request(&project, path, &action)
                .unwrap()
                .build()
                .unwrap()
        };
        let pin = request(Action::Pin(true));
        let body: Value = serde_json::from_slice(pin.body().unwrap().as_bytes().unwrap()).unwrap();
        assert_eq!(body, json!({"project_path":path, "is_favorite":true}));
        let remove = request(Action::Remove);
        assert_eq!(remove.url().query_pairs().next().unwrap().1, path);
    }

    #[gpui::test]
    fn selection_invalidates_confirmation_and_late_fork_cannot_recreate_a_deleted_chat(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|window, cx| {
            let spark = cx.new(|cx| Spark::new(Api::offline(), window, cx));
            spark.update(cx, |v, cx| {
                for (id, path) in [
                    ("source", "Atlas"),
                    ("inactive", "Atlas"),
                    ("elsewhere", "Home"),
                ] {
                    v.chats.insert(
                        id.into(),
                        Chat {
                            project_path: path.into(),
                            ..Default::default()
                        },
                    );
                }
                v.select("source".into(), window, cx);
                v.composer
                    .update(cx, |s, cx| s.set_value("Source draft", window, cx));
                let target = Target::Chat("inactive".into());
                v.manage(target.clone(), window, cx);
                v.run_action(&target, Action::Delete, window, cx);
                assert!(v.pending_actions.is_empty());
                v.management.confirm = true;
                let fork = json!({"project_path":"Atlas","conversation_id":"fork","revision":4});
                let mut wrong = fork.clone();
                wrong["conversation_id"] = json!("elsewhere");
                assert!(
                    v.open_created("Atlas", Some("source"), wrong, window, cx)
                        .is_err()
                );
                assert_eq!(v.active.as_deref(), Some("source"));
                v.open_created("Atlas", Some("source"), fork.clone(), window, cx)
                    .unwrap();
                assert_eq!(v.active.as_deref(), Some("fork"));
                assert!(v.composer.read(cx).value().is_empty());
                assert!(v.target.is_none());
                v.run_action(&target, Action::Delete, window, cx);
                assert!(v.pending_actions.is_empty());

                let deleted = |id: &str| {
                    json!({"type":"conversations.changes","payload":{
                        "generation":"1", "watermark":"5", "rows":[{
                            "id":id, "conversation_id":id, "revision":"5",
                            "kind":"conversation_summary", "deleted":true, "payload":null
                        }]
                    }})
                };
                v.receive(deleted("inactive"), window, cx).unwrap();
                assert_eq!(v.active.as_deref(), Some("fork"));
                v.receive(deleted("fork"), window, cx).unwrap();
                assert_eq!(v.active.as_deref(), Some("source"));
                assert_eq!(v.composer.read(cx).value().as_ref(), "Source draft");
                assert!(
                    v.open_created("Atlas", Some("source"), fork, window, cx)
                        .is_err()
                );
                assert!(!v.chats.contains_key("fork"));
                v.receive(deleted("source"), window, cx).unwrap();
                assert_eq!(v.active.as_deref(), Some("elsewhere"));
                v.receive(deleted("elsewhere"), window, cx).unwrap();
                assert!(v.active.is_none() && v.drafts.is_empty());
                v.live = None;
            });
        });
    }

    #[test]
    fn command_error_and_fork_verification_use_typed_status_and_identity() {
        let http = |code| -> anyhow::Error {
            api::HttpError {
                status: reqwest::StatusCode::from_u16(code).unwrap(),
                detail: "nope".into(),
            }
            .into()
        };
        for fork in [false, true] {
            assert!(
                matches!(classify_command_error(&http(403), fork), CommandError::Rejected(message) if message.contains("permissions"))
            );
        }
        assert_eq!(
            classify_command_error(&http(409), true),
            CommandError::Rejected("Fork rejected. Check the chat is idle before retrying.")
        );
        assert_eq!(
            classify_command_error(&http(422), false),
            CommandError::Rejected("Rename rejected. Check the chat and title.")
        );
        assert_eq!(
            classify_command_error(&http(503), true),
            CommandError::UncertainFork
        );
        assert_eq!(
            classify_command_error(&anyhow::anyhow!("409 fake conflict text"), true),
            CommandError::UncertainFork
        );
        assert_eq!(
            classify_command_error(&anyhow::anyhow!("400 fake bad request"), false),
            CommandError::UncertainTitle
        );

        let snap = ChatSnapshot {
            id: "a".into(),
            path: "/east".into(),
            created: "t0".into(),
            handle: "bay".into(),
            title: "Trail".into(),
            revision: 3,
            manual: false,
            generation: "gen-1".into(),
            watermark: 10,
        };
        let ack = json!({
            "conversation_id": "b",
            "conversation_handle": "pine",
            "project_path": "/east",
            "revision": 11
        });
        assert_eq!(verify_fork_ack(&snap, &ack), Some(("b", 11)));
        let mut stale = ack.clone();
        stale["revision"] = json!(10);
        assert!(verify_fork_ack(&snap, &stale).is_none());
        let mut self_copy = ack.clone();
        self_copy["conversation_id"] = json!("a");
        assert!(verify_fork_ack(&snap, &self_copy).is_none());

        let mut copy = Chat {
            scope: "workspace".into(),
            title: "Fork of Trail".into(),
            handle: "pine".into(),
            project_path: "/east".into(),
            metadata: ChatMetadata {
                revision: 11,
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(verify_fork_copy(&snap, &ack, 11, "gen-1", &copy));
        assert!(!verify_fork_copy(&snap, &ack, 11, "gen-2", &copy));
        copy.title = "Other".into();
        assert!(!verify_fork_copy(&snap, &ack, 11, "gen-1", &copy));
    }

    #[gpui::test]
    fn shared_chat_command_completion_preserves_slash_and_manage_rules(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let spark = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            spark.update(cx, |v, cx| {
                v.live = None;
                v.disconnected = false;
                v.overview.summaries = true;
                v.summary_generation = Some("gen-1".into());
                v.summary_revision = 5;
                v.history.generation = Some("gen-1".into());
                v.chats.insert(
                    "a".into(),
                    Chat {
                        scope: "workspace".into(),
                        title: "Alpha".into(),
                        handle: "alpha".into(),
                        project_path: "/east".into(),
                        created_at: "t0".into(),
                        metadata: ChatMetadata {
                            revision: 5,
                            settings_revision: Some(0),
                            chat_mode: Some(mode::Mode::Chat),
                            ..Default::default()
                        },
                        ..Default::default()
                    },
                );
                v.chats.insert(
                    "b".into(),
                    Chat {
                        scope: "workspace".into(),
                        title: "Beta".into(),
                        handle: "beta".into(),
                        project_path: "/east".into(),
                        created_at: "t1".into(),
                        metadata: ChatMetadata {
                            revision: 4,
                            ..Default::default()
                        },
                        ..Default::default()
                    },
                );
                v.active = Some("a".into());
                v.page = BasePage::Chat;
                v.drafts.entry("a".into()).or_default();

                // 1. Slash rename updates title and clears composer.
                v.composer
                    .update(cx, |s, cx| s.set_value("/rename Ridge", w, cx));
                let snap_a = v.chat_snapshot("a", Some("gen-1".into())).unwrap();
                let entry_slash = CommandEntry::Slash {
                    epoch: v.slash.epoch,
                    text: v.composer.read(cx).value().to_string(),
                };
                v.pending_actions
                    .insert(Target::Chat("a".into()), Action::Fork);
                v.finish_chat_command(
                    &snap_a,
                    &entry_slash,
                    Ok(ChatOutcome::Renamed {
                        title: "Ridge".into(),
                        revision: 6,
                    }),
                    w,
                    cx,
                );
                assert!(v.pending_actions.is_empty());
                assert_eq!(v.chats["a"].title, "Ridge");
                assert!(v.chats["a"].metadata.manual_title);
                assert!(v.composer.read(cx).value().is_empty());

                // 2. Slash uncertain fork records draft.fork_notice (blocks resubmit).
                v.composer.update(cx, |s, cx| s.set_value("/fork", w, cx));
                v.finish_chat_command(
                    &snap_a,
                    &entry_slash,
                    Err(CommandError::UncertainFork),
                    w,
                    cx,
                );
                assert_eq!(v.drafts["a"].fork_notice, Some(UNCERTAIN_FORK));

                // 3. Manage rename works on inactive chat b without clearing active composer.
                v.composer
                    .update(cx, |s, cx| s.set_value("Keep active draft", w, cx));
                v.manage(Target::Chat("b".into()), w, cx);
                let snap_b = v.chat_snapshot("b", Some("gen-1".into())).unwrap();
                v.finish_chat_command(
                    &snap_b,
                    &CommandEntry::Manage,
                    Ok(ChatOutcome::Renamed {
                        title: "Peak".into(),
                        revision: 6,
                    }),
                    w,
                    cx,
                );
                assert_eq!(v.chats["b"].title, "Peak");
                assert!(v.target.is_none());
                assert_eq!(v.composer.read(cx).value().as_ref(), "Keep active draft");

                // 4. Manage fork opens created chat while preserving active source draft.
                v.manage(Target::Chat("a".into()), w, cx);
                let snap_a2 = v.chat_snapshot("a", Some("gen-1".into())).unwrap();
                let fork_ack = json!({
                    "conversation_id": "fork-1",
                    "conversation_handle": "pine",
                    "project_path": "/east",
                    "revision": 7
                });
                v.finish_chat_command(
                    &snap_a2,
                    &CommandEntry::Manage,
                    Ok(ChatOutcome::Forked(fork_ack.clone())),
                    w,
                    cx,
                );
                v.live = None;
                assert_eq!(v.active.as_deref(), Some("fork-1"));
                assert!(v.target.is_none());
                assert_eq!(v.drafts["a"].text, "Keep active draft");

                // Another chat's command can finish without taking the current composer.
                v.drafts.get_mut("a").unwrap().text = "/rename Ridge".into();
                v.pending_actions
                    .insert(Target::Chat("a".into()), Action::Rename("New".into()));
                assert!(!v.chat_action_pending("b"));
                assert!(v.project_writing("/east") && !v.project_writing("/west"));
                v.composer
                    .update(cx, |s, cx| s.set_value("Still typing", w, cx));
                v.finish_chat_command(
                    &snap_a2,
                    &entry_slash,
                    Ok(ChatOutcome::Renamed {
                        title: "New".into(),
                        revision: 8,
                    }),
                    w,
                    cx,
                );
                assert_eq!(v.chats["a"].title, "New");
                assert!(v.drafts["a"].text.is_empty());
                assert_eq!(v.composer.read(cx).value().as_ref(), "Still typing");
                assert!(v.pending_actions.is_empty());

                // 5. Manage fork preserves warnings even if Manage closed while in flight.
                v.error = None;
                v.finish_chat_command(
                    &snap_b,
                    &CommandEntry::Manage,
                    Err(CommandError::UncertainFork),
                    w,
                    cx,
                );
                assert_eq!(v.drafts["b"].error.as_deref(), Some(MANAGE_UNCERTAIN_FORK));
                v.error = None;
                v.finish_chat_command(
                    &snap_b,
                    &CommandEntry::Manage,
                    Ok(ChatOutcome::Forked(fork_ack)),
                    w,
                    cx,
                );
                assert_eq!(v.drafts["b"].error.as_deref(), Some(MANAGE_FORK_CREATED));

                // 6. Manage rejection keeps Manage open so user can review or retry.
                v.error = None;
                v.manage(Target::Chat("b".into()), w, cx);
                v.finish_chat_command(
                    &snap_b,
                    &CommandEntry::Manage,
                    Err(CommandError::Rejected(
                        "Rename rejected. Check the chat and title.",
                    )),
                    w,
                    cx,
                );
                assert_eq!(v.target, Some(Target::Chat("b".into())));
                assert_eq!(
                    v.error.as_deref(),
                    Some("Rename rejected. Check the chat and title.")
                );
            });
        });
    }
}
