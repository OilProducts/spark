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

impl Spark {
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
