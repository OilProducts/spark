//! Browser history follows the visible workspace. Navigating a link only uses
//! existing view actions, never a machine switch or a request to a URL in a link.
use super::*;
use wasm_bindgen::prelude::*;

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = window, js_name = sparkSignIn)]
    pub(super) async fn sign_in() -> JsValue;
}

#[wasm_bindgen(module = "/src/browser.mjs")]
extern "C" {
    fn watch(wake: JsValue);
    fn sync(
        view: &str,
        env: Option<&str>,
        project: Option<&str>,
        id: Option<&str>,
        applied: bool,
    ) -> Option<String>;
}

#[derive(Deserialize)]
struct Link {
    view: String,
    project: Option<String>,
    id: Option<String>,
}

pub(super) fn observe(home: bool, w: &mut Window, cx: &mut Context<Spark>) {
    if home {
        let root = cx.weak_entity();
        let mut app = w.to_async(cx);
        let wake = Closure::<dyn FnMut(bool)>::new(move |home_link| {
            let _ = root.update_in(&mut app, |v, w, cx| {
                if let Some(peer) = v.mounted_workspace() {
                    peer.update(cx, |_, cx| cx.notify());
                } else if v.suspended && home_link {
                    // A legacy reader has no workspace of its own to handle Back.
                    v.back_from_machines(w, cx);
                } else {
                    cx.notify();
                }
            });
        });
        watch(wake.into_js_value());
    }
    cx.observe_in(&cx.entity(), w, |v, _, w, cx| {
        if !v.suspended
            && v.peer_on_resume.is_none()
            && let Some(request) = v.browser_place(false)
            && let Ok(link) = serde_json::from_str(&request)
        {
            if w.has_active_dialog(cx) {
                w.close_dialog(cx);
            }
            if v.open_link(link, w, cx) {
                v.browser_place(true);
            }
        }
    })
    .detach();
}

impl Spark {
    fn browser_place(&self, applied: bool) -> Option<String> {
        let env = self.api.remote.as_ref().map(|r| r.machine.as_str());
        let (view, selection) = match self.visible_panel() {
            Panel::Board => ("board", None),
            Panel::Harnesses | Panel::Machines | Panel::ServerSettings(_) => ("settings", None),
            _ => match self.page {
                BasePage::Overview => ("overview", None),
                BasePage::Triggers => (
                    "triggers",
                    self.triggers
                        .selected
                        .as_ref()
                        .map(|(project, id)| (project.as_str(), id.as_str())),
                ),
                BasePage::Chat => (
                    "chats",
                    self.selected()
                        .filter(|(_, chat)| chat.registration.is_none())
                        .map(|(id, chat)| (chat.project_path.as_str(), id)),
                ),
            },
        };
        sync(
            view,
            env,
            selection.map(|s| s.0),
            selection.map(|s| s.1),
            applied,
        )
    }

    // False means the requested selection needs the initial server data.
    fn open_link(&mut self, link: Link, w: &mut Window, cx: &mut Context<Self>) -> bool {
        let project = |path: Option<String>| {
            path.or_else(|| self.selected().map(|(_, c)| c.project_path.clone()))
                .or_else(|| {
                    self.projects
                        .iter()
                        .find(|p| p.is_default)
                        .map(|p| p.project_path.clone())
                })
        };
        match link.view.as_str() {
            // A legacy role names a project, never a particular chat.
            "project" => {
                let Some(path) = project(link.project) else {
                    return false;
                };
                self.open_overview(w, cx);
                self.sidebar.reveal(&path);
                self.sidebar.open = narrow_browser(w);
            }
            "chats" => {
                if !self.overview.summaries {
                    return false;
                }
                let chat = if let Some(id) = link.id {
                    if self.deleting_chat(&id)
                        || !self.chats.get(&id).is_some_and(|c| {
                            c.local() && link.project.is_none_or(|p| p == c.project_path)
                        })
                    {
                        w.push_notification(Notification::warning("Chat unavailable."), cx);
                        return true;
                    }
                    Some(id)
                } else {
                    self.active.clone().or_else(|| self.first_chat_in(None))
                };
                if let Some(id) = chat {
                    self.leave_overlays(cx);
                    self.select(id, w, cx);
                    self.return_from_panel(w, cx);
                } else {
                    self.open_overview(w, cx);
                }
            }
            "board" => {
                if self.projects.is_empty() {
                    return false;
                }
                self.open_board(w, cx);
            }
            "triggers" => {
                let key = if let Some(id) = link.id {
                    let Some(path) = project(link.project) else {
                        return false;
                    };
                    Some((path, id))
                } else {
                    None
                };
                self.open_overview(w, cx);
                self.open_triggers(key, w, cx);
            }
            "settings" => {
                self.open_overview(w, cx);
                self.open_harnesses(w, cx);
            }
            _ => self.open_overview(w, cx),
        }
        true
    }
}
