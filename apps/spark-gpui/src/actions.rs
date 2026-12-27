//! Local owner actions. Live summaries own chat state, including tombstones.
use super::*;
use std::collections::HashSet;

#[derive(Clone, PartialEq)]
pub(super) enum Target {
    Chat(String),
    // Project IDs are path-derived. A new registration can reuse both.
    Project(String, String),
}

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
const UNCERTAIN_TITLE: &str = "Title change not confirmed. Check the current chat title.";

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

impl Spark {
    // Unlike turn submission, management allows editing and visiting another chat.
    // Keep the command with its source draft until we have verified the result.
    pub(super) fn chat_command(&mut self, action: Action, w: &mut Window, cx: &mut Context<Self>) {
        let Some((id, chat)) = self.selected() else {
            return;
        };
        let id = id.to_owned();
        let path = chat.project_path.clone();
        let created = chat.created_at.clone();
        let handle = chat.handle.clone();
        let title = chat.title.clone();
        let revision = chat.metadata.revision;
        let manual = chat.metadata.manual_title;
        let fork = matches!(action, Action::Fork);
        let Some(generation) = self.history.generation.clone() else {
            return;
        };
        let epoch = self.slash.epoch;
        let watermark = self.summary_revision;
        let api = self.api.clone();
        let Some(request) = api.management_request(&Target::Chat(id.clone()), &path, &action)
        else {
            return;
        };
        self.action_pending = true;
        self.error = None;
        cx.notify();
        cx.spawn_in(w, async move |this, cx| {
            let source = |c: &Chat| {
                c.local() && c.handle == handle && c.project_path == path && c.created_at == created
            };
            let unchanged = |c: &Chat| {
                source(c)
                    && c.title == title
                    && c.metadata.manual_title == manual
                    && (!fork
                        || (!c.running && !c.needs_attention && c.metadata.revision == revision))
            };
            let here = |v: &Spark| {
                v.active.as_ref() == Some(&id)
                    && v.slash.epoch == epoch
                    && v.history.generation.as_ref() == Some(&generation)
                    && v.chat_visible()
                    && !v.disconnected
                    && v.chats.get(&id).is_some_and(source)
            };
            let result = async {
                let fresh = api.read_chat(&id, &path).await;
                if !fresh.is_some_and(|(g, c)| g == generation && unchanged(&c))
                    || !this
                        .update(cx, |v, cx| {
                            here(v) && unchanged(&v.chats[&id]) && !v.sending && v.ready_to_send(cx)
                        })
                        .unwrap_or(false)
                {
                    return Err("Nothing sent. Check the chat and try again.");
                }
                let data = api::json(request).await.map_err(|e| {
                    match e.to_string().split_whitespace().next() {
                        Some("400" | "403" | "404" | "409" | "422") if fork => {
                            "Fork rejected. Check the chat is idle before retrying."
                        }
                        Some("400" | "403" | "404" | "409" | "422") => {
                            "Rename rejected. Check the chat and title."
                        }
                        _ if fork => UNCERTAIN_FORK,
                        _ => UNCERTAIN_TITLE,
                    }
                })?;
                if let Action::Rename(name) = &action {
                    let saved = renamed(data, &generation, &id, name)
                        .filter(|c| source(c) && c.metadata.revision >= revision)
                        .ok_or(UNCERTAIN_TITLE)?;
                    let current = api.read_chat(&id, &path).await;
                    if !current.is_some_and(|(g, c)| {
                        g == generation
                            && source(&c)
                            && c.title == *name
                            && c.metadata.manual_title
                            && c.metadata.revision >= saved.metadata.revision
                    }) {
                        return Err(UNCERTAIN_TITLE);
                    }
                    return Ok((saved, None));
                }
                // No source ID or idempotency key is echoed by the fork endpoint.
                // Verify a fresh same-project chat, including its creation revision.
                let dest = data["conversation_id"]
                    .as_str()
                    .filter(|s| !s.is_empty() && *s != id && !matches!(*s, "." | ".."))
                    .ok_or(UNCERTAIN_FORK)?;
                let rev = data["revision"]
                    .as_u64()
                    .filter(|r| *r > watermark)
                    .ok_or(UNCERTAIN_FORK)?;
                if data["project_path"] != path {
                    return Err(UNCERTAIN_FORK);
                }
                let (g, copy) = api.read_chat(dest, &path).await.ok_or(UNCERTAIN_FORK)?;
                if g != generation
                    || !copy.local()
                    || copy.project_path != path
                    || copy.handle.is_empty()
                    || copy.handle == handle
                    || data["conversation_handle"] != copy.handle
                    || copy.metadata.revision as u64 != rev
                    || copy.title
                        != format!("Fork of {title}")
                            .chars()
                            .take(160)
                            .collect::<String>()
                {
                    return Err(UNCERTAIN_FORK);
                }
                Ok((copy, Some(data)))
            }
            .await;
            let _ = this.update_in(cx, |v, w, cx| {
                v.action_pending = false;
                cx.notify();
                let current = here(v);
                let outcome = match result {
                    Ok((_, Some(data))) if current && v.can_send(cx) => v
                        .open_created(&path, Some(&id), data, w, cx)
                        .map_err(|_| UNCERTAIN_FORK),
                    Ok((_, Some(_))) => Err(FORK_CREATED),
                    Ok((saved, None)) if current => {
                        let live = v.chats.get_mut(&id).unwrap();
                        if live.metadata.revision > saved.metadata.revision
                            && live.title != saved.title
                        {
                            Err(UNCERTAIN_TITLE)
                        } else {
                            live.title = saved.title;
                            live.metadata.manual_title = true;
                            Ok(())
                        }
                    }
                    Ok(_) => return,
                    Err(error) => Err(error),
                };
                match outcome {
                    Ok(()) if fork => {
                        // select() has stored the old composer in the source draft.
                        if let Some(draft) = v.drafts.get_mut(&id) {
                            draft.text.clear();
                            draft.composed_in = None;
                        }
                    }
                    Ok(()) => {
                        v.composer.update(cx, |s, cx| {
                            s.set_value("", w, cx);
                            s.focus(w, cx)
                        });
                        v.track_draft_mode(cx);
                    }
                    Err(error @ (UNCERTAIN_FORK | FORK_CREATED)) => {
                        if let Some(d) = v.drafts.get_mut(&id) {
                            d.fork_notice = Some(error);
                        }
                    }
                    Err(error) if current => v.error = Some(error.into()),
                    _ => {}
                }
            });
        })
        .detach();
    }

    pub(super) fn manage(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        if self.sending || self.action_pending || self.disconnected || target.path(self).is_none() {
            return;
        }
        self.board.hide();
        self.leave_chat_tools();
        self.graph.open = false;
        self.inbox.open = false;
        self.adding = false;
        self.auth = None;
        self.picker = None;
        self.target = Some(target);
        self.management = Default::default();
        self.picker_focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn clear_management(&mut self) {
        self.target = None;
        self.management = Default::default();
    }

    pub(super) fn close_management(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_management();
        if !self.overview.open && self.selected().is_some() {
            self.composer
                .update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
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
        if self.sending
            || self.action_pending
            || self.disconnected
            || self.target.as_ref() != Some(target)
            || self.management.confirm != matches!(action, Action::Delete | Action::Remove)
        {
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
        self.action_pending = true;
        self.error = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = async {
                // Check the server's current binding, then the still-open panel.
                // These routes have no atomic registration/version precondition.
                if matches!(target, Target::Project(..)) || matches!(action, Action::Delete) {
                    let summary = api::json(api.summaries(&path)).await?;
                    ensure!(summary["project_path"] == path, "The project path changed.");
                    let rows: Batch = serde_json::from_value(summary)?;
                    if matches!(target, Target::Project(..)) {
                        let projects: Vec<Project> =
                            serde_json::from_value(api::json(api.projects()).await?)?;
                        ensure!(
                            target.project(&projects).is_some(),
                            "The project registration changed."
                        );
                    }
                    let current = this.update(cx, |v, _| {
                        v.target.as_ref() == Some(&target)
                            && !v.disconnected
                            && v.matches_summary(&target, &action, &rows)
                    })?;
                    if !current {
                        return Ok(None);
                    }
                }
                Ok::<_, anyhow::Error>(Some(api::json(request).await?))
            }
            .await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.action_pending = false;
                let current = view.target.as_ref() == Some(&target);
                if matches!(target, Target::Project(..)) {
                    view.load_projects(cx);
                }
                let applied = result.and_then(|reply| {
                    let Some(data) = reply else {
                        ensure!(
                            !current,
                            "The affected chats changed. Check the target again."
                        );
                        return Ok(());
                    };
                    match (&target, action) {
                        (Target::Chat(id), Action::Fork) if current => {
                            view.open_created(&path, Some(id), data, window, cx)?;
                        }
                        (Target::Chat(id), Action::Delete) => ensure!(
                            data["status"] == "deleted"
                                && data["conversation_id"] == *id
                                && data["project_path"] == path,
                            "Unexpected chat deletion response."
                        ),
                        (Target::Chat(id), Action::Rename(_)) => ensure!(
                            data["changes"]["rows"].as_array().is_some_and(|rows| rows
                                .iter()
                                .any(|r| r["conversation_id"] == *id)),
                            "Unexpected chat title response."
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
                    view.error = Some(format!("Change not confirmed. {error}"));
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn matches_summary(&self, target: &Target, action: &Action, batch: &Batch) -> bool {
        match target {
            Target::Chat(id) => self.chats.get(id).is_some_and(|c| {
                batch.rows.iter().any(|r| {
                    r.id == *id
                        && !r.deleted
                        && r.payload["title"] == c.title
                        && r.payload["handle"] == c.handle
                })
            }),
            Target::Project(path, _) => {
                if !matches!(action, Action::Remove) {
                    return true;
                }
                let local: HashSet<_> = self
                    .chats
                    .iter()
                    .filter(|(_, c)| c.project_path == *path)
                    .map(|(id, _)| id)
                    .collect();
                local
                    == batch
                        .rows
                        .iter()
                        .filter(|r| !r.deleted)
                        .map(|r| &r.id)
                        .collect()
            }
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
    fn fork_requires_idle_and_an_uncertain_copy_blocks_resubmission(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            cx.new(|cx| Spark::new(Api::offline(), w, cx))
                .update(cx, |v, cx| {
                    v.active = Some("a".into());
                    v.overview.open = false;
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
                        .update(cx, |s, cx| s.set_value("/rename Trail", w, cx));
                    assert!(v.can_send(cx));
                    v.composer.update(cx, |s, cx| s.set_value("/fork", w, cx));
                    assert!(!v.can_send(cx));
                    v.chats.get_mut("a").unwrap().running = false;
                    assert!(v.can_send(cx));
                    v.action_pending = true;
                    assert!(!v.can_send(cx));
                    v.action_pending = false;
                    v.drafts.get_mut("a").unwrap().fork_notice = Some(UNCERTAIN_FORK);
                    assert!(!v.can_send(cx));
                    v.composer.update(cx, |s, cx| s.set_value("", w, cx));
                    v.track_draft_mode(cx);
                    assert!(v.drafts["a"].fork_notice.is_none());
                });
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
                assert!(!v.action_pending);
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
                assert!(!v.action_pending);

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
}
