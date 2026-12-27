//! Folder navigation is read-only. Only Select can register a resolved path.
use super::*;

#[derive(Deserialize)]
pub(super) struct Entry {
    pub name: String,
    pub path: String,
    is_dir: bool,
}

#[derive(Deserialize)]
pub(super) struct Directory {
    pub current_path: String,
    pub parent_path: Option<String>,
    pub roots: Vec<String>,
    pub entries: Vec<Entry>,
}

// The server's OS can differ from the browser's.
pub(super) fn absolute(path: &str) -> bool {
    path.starts_with('/')
        || path.starts_with(r"\\")
        || matches!(
            path.as_bytes(),
            [b'A'..=b'Z' | b'a'..=b'z', b':', b'/' | b'\\', ..]
        )
}

// The API trims paths and represents non-UTF-8 names lossily. Sending
// either spelling back could open a different folder.
pub(super) fn exact(path: &str) -> bool {
    path.trim() == path
        && !path.contains(char::is_control)
        && !path.contains(char::REPLACEMENT_CHARACTER)
}

async fn browse(api: &Api, path: Option<&str>) -> Result<Directory> {
    let dir: Directory = serde_json::from_value(api::json(api.browse(path)).await?)?;
    ensure!(
        absolute(&dir.current_path)
            && exact(&dir.current_path)
            && dir
                .entries
                .iter()
                .all(|e| e.is_dir && !e.name.is_empty() && absolute(&e.path))
            && dir
                .parent_path
                .iter()
                .chain(&dir.roots)
                .all(|p| absolute(p)),
        "Invalid folder listing."
    );
    Ok(dir)
}

#[derive(Default)]
pub(super) struct Browser {
    pub epoch: u64,
    pub directory: Option<Directory>,
    read: Option<Task<()>>,
    notice: Option<&'static str>,
    pub submitting: bool,
    pub registered: Option<(gpui::AnyWindowHandle, Project)>,
}

impl Browser {
    pub fn edited(&mut self) {
        self.epoch += 1;
        self.read = None;
        self.notice = Some("Press Enter or Go to browse this path.");
    }
}

impl Spark {
    pub(super) fn add_project(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.can_create() || self.adding.is_some() {
            return;
        }
        self.leave_overlays(cx);
        self.adding = Some(Browser::default());
        self.load_folder(None, w, cx);
    }

    pub(super) fn cancel_browse(&mut self, epoch: u64, w: &mut Window, cx: &mut Context<Self>) {
        if self.adding.as_ref().is_some_and(|b| b.epoch == epoch) {
            self.adding = None;
            self.return_from_panel(w, cx);
        }
    }

    pub(super) fn browse_notice(&self, cx: &App) -> Option<&'static str> {
        let b = self.adding.as_ref()?;
        if b.submitting {
            return Some("Checking registration…");
        }
        if b.read.is_some() {
            return Some("Loading folders…");
        }
        let path = self.path.read(cx).value();
        if !exact(&path) {
            return Some("Check spaces and special characters in the path.");
        }
        if !absolute(&path) && (b.directory.is_some() || !path.is_empty()) {
            return Some("Enter an absolute folder path.");
        }
        if let Some(message) = b.notice {
            return Some(message);
        }
        if b.directory
            .as_ref()
            .is_none_or(|d| d.current_path != path.as_str())
        {
            return Some("Browse an absolute folder path first.");
        }
        if self.registering.contains(path.as_str()) {
            return Some("Checking registration…");
        }
        if !self.can_create() {
            return Some("Project list unavailable.");
        }
        self.projects
            .iter()
            .any(|p| p.project_path == path.as_str())
            .then_some("Already registered.")
    }

    pub(super) fn browse_to(
        &mut self,
        epoch: u64,
        path: Option<String>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .adding
            .as_ref()
            .is_none_or(|b| b.submitting || b.epoch != epoch)
        {
            return;
        }
        let path = path.unwrap_or_else(|| self.path.read(cx).value().to_string());
        if absolute(&path) && exact(&path) {
            self.load_folder(Some(path), w, cx);
        }
    }

    fn load_folder(&mut self, path: Option<String>, w: &mut Window, cx: &mut Context<Self>) {
        self.path.update(cx, |s, cx| {
            s.set_value(path.clone().unwrap_or_default(), w, cx);
            s.focus(w, cx)
        });
        let browser = self.adding.as_mut().unwrap();
        browser.epoch += 1;
        let api = self.api.clone();
        // Editing, navigating or leaving drops the obsolete read.
        browser.read = Some(cx.spawn_in(w, async move |this, cx| {
            let result = browse(&api, path.as_deref()).await;
            let _ = this.update_in(cx, |v, w, cx| {
                let Some(b) = v.adding.as_mut() else { return };
                b.read = None;
                b.epoch += 1;
                match result {
                    Ok(dir) => {
                        v.path
                            .update(cx, |s, cx| s.set_value(dir.current_path.clone(), w, cx));
                        b.directory = Some(dir);
                        b.notice = None;
                    }
                    Err(_) => {
                        b.notice = Some("Could not open folder. Check the path and permissions.")
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn register(&mut self, epoch: u64, w: &mut Window, cx: &mut Context<Self>) {
        if self.adding.as_ref().is_none_or(|b| b.epoch != epoch) || self.browse_notice(cx).is_some()
        {
            return;
        }
        let path = self.path.read(cx).value().to_string();
        let api = self.api.clone();
        self.registering.insert(path.clone());
        self.adding.as_mut().unwrap().submitting = true;
        self.picker_focus.focus(w, cx);
        cx.notify();
        cx.spawn_in(w, async move |this, cx| {
            // Register updates last_opened_at even for a duplicate. Recheck both
            // the registry and the target (a path may have become a symlink).
            let (registry, directory) =
                futures_util::join!(api.list_projects(), browse(&api, Some(&path)));
            let ready = registry.is_ok_and(|list| !list.iter().any(|p| p.project_path == path))
                && directory.is_ok_and(|d| d.current_path == path)
                && this
                    .update(cx, |v, _| {
                        !v.disconnected
                            && !v.removing_project(&path)
                            && !v.projects.iter().any(|p| p.project_path == path)
                    })
                    .unwrap_or(false);
            let project = if ready {
                api::json(api.register(&path))
                    .await
                    .ok()
                    .and_then(|data| serde_json::from_value::<Project>(data).ok())
                    .filter(|p| p.matches(&path, &p.created_at) && !p.is_default)
            } else {
                None
            };
            let _ = this.update_in(cx, |v, w, cx| {
                v.registering.remove(&path);
                // Only the browser that initiated this registration may open a draft.
                let browser = v.adding.as_mut().filter(|b| {
                    b.submitting
                        && b.directory
                            .as_ref()
                            .is_some_and(|dir| dir.current_path == path)
                });
                let error = if ready {
                    "Add not confirmed. Check projects before retrying."
                } else {
                    "Could not verify folder. Browse again."
                };
                match (browser, project) {
                    (Some(b), Some(project)) => b.registered = Some((w.window_handle(), project)),
                    (Some(b), None) => {
                        b.submitting = false;
                        b.notice = Some(error);
                    }
                    (None, None) => v.error = Some(format!("{path} · {error}")),
                    (None, Some(_)) => {}
                }
                v.load_projects(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn finish_registration(
        &mut self,
        p: Project,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.new_chat(p.project_path, &p.created_at, w, cx);
        if let Some(b) = &mut self.adding {
            b.submitting = false;
            b.notice = Some("Registration changed or unavailable. Check projects.");
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_paths_are_for_the_server() {
        assert!(exact("/trails/Atlas 1"));
        for name in ["/trails/Atlas ", "/trails/Atlas\t1", "/trails/Atlas�"] {
            assert!(!exact(name));
        }
        for s in ["/work/Map #1", r"C:\Work", "C:/Maps", r"\\server\share"] {
            assert!(absolute(s));
        }
        for s in ["", "~/work", "maps", r"C:maps", r"\maps"] {
            assert!(!absolute(s));
        }
    }

    #[gpui::test]
    fn only_the_displayed_folder_and_confirmed_registration_can_open_a_draft(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let view = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            view.update(cx, |v, cx| {
                v.live = None;
                v.overview.summaries = true;
                let path = "/east/Atlas";
                v.adding = Some(Browser {
                    directory: Some(Directory {
                        current_path: path.into(),
                        parent_path: None,
                        roots: vec![],
                        entries: vec![],
                    }),
                    ..Default::default()
                });
                v.path.update(cx, |s, cx| s.set_value("/west/Atlas", w, cx));
                v.register(0, w, cx);
                assert!(v.registering.is_empty());
                v.path.update(cx, |s, cx| s.set_value(path, w, cx));
                assert!(v.browse_notice(cx).is_none());
                v.registering.insert(path.to_owned());
                assert!(v.browse_notice(cx).is_some());
                v.registering.clear();
                v.adding.as_mut().unwrap().edited();
                v.register(1, w, cx);
                assert!(v.registering.is_empty());
                v.adding.as_mut().unwrap().notice = None;
                v.register(0, w, cx);
                assert!(v.registering.is_empty());
                let record = |stamp: &str| Project {
                    project_path: path.into(),
                    created_at: stamp.into(),
                    folder_exists: true,
                    ..Default::default()
                };
                v.projects.push(record("current"));
                v.register(1, w, cx);
                assert!(v.registering.is_empty());
                v.finish_registration(record("removed"), w, cx);
                assert!(v.active.is_none() && v.adding.is_some());
                v.finish_registration(record("current"), w, cx);
                v.live = None;
                let (_, chat) = v.selected().unwrap();
                assert!(v.adding.is_none() && v.chats.is_empty());
                assert_eq!(chat.registration.as_deref(), Some("current"));
                assert_eq!(chat.project_path, path);
            });
        });
    }
}
