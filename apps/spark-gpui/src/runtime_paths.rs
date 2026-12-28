//! Workspace runtime paths. The server resolves these on its next start.
use super::*;
use gpui_component::{h_flex, live_region::LiveRegion, v_flex};
use spark_common::settings::RuntimeSettings;
use ui::{ACCENT, MUTED, WARNING, action, card, heading, note};

pub(super) struct Snapshot {
    revision: String,
    stored: RuntimeSettings,
    ui_note: String,
    roots_note: String,
}

impl Snapshot {
    pub fn parse(data: &Value) -> Option<Self> {
        let view = &data["runtime"];
        let revision = view["revision"].as_str()?;
        let stored: RuntimeSettings = serde_json::from_value(view["stored"].clone()).ok()?;
        let active = &view["active_startup"];
        let current = |key: &str, value: &str| {
            let source = view["sources"][key].as_str()?.split(';').next()?;
            Some(format!("In use ({source})\n{value}"))
        };
        // One root per line must round-trip without splitting a stored filename.
        if view["scope"] != "workspace"
            || revision.trim().is_empty()
            || view["validation_errors"] != json!([])
            || json!(stored) != view["stored"]
            || active != &view["effective"]
            || stored
                .ui_dir
                .iter()
                .chain(&stored.project_roots)
                .any(|p| p.as_os_str().is_empty() || p.to_string_lossy().contains(char::is_control))
        {
            return None;
        }
        let ui = match active.get("ui_dir")? {
            Value::Null => "Not configured",
            path => path.as_str()?,
        };
        let roots: Vec<String> = serde_json::from_value(active["project_roots"].clone()).ok()?;
        Some(Self {
            revision: revision.into(),
            stored,
            ui_note: current("ui_dir", ui)?,
            roots_note: current(
                "project_roots",
                &if roots.is_empty() {
                    "Default roots".into()
                } else {
                    roots.join("\n")
                },
            )?,
        })
    }
}

pub(super) struct Editor {
    // The workspace revision covers every section. Only a change to this one conflicts.
    base: Value,
    ui: Entity<TextareaState>,
    roots: Entity<TextareaState>,
    saving: bool,
    notice: Option<String>,
}

impl Editor {
    fn new(snapshot: &Snapshot, window: &mut Window, cx: &mut Context<Spark>) -> Self {
        // A single-line input turns pasted line breaks into spaces.
        let mut field = |rows| {
            let input = cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(rows, 6)
                    .submit_on_enter(false)
            });
            cx.subscribe(&input, |v, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    if let Some(ed) = &mut v.overview.paths {
                        ed.notice = None;
                    }
                    cx.notify();
                }
            })
            .detach();
            input
        };
        let mut ed = Self {
            base: Value::Null,
            ui: field(1),
            roots: field(3),
            saving: false,
            notice: None,
        };
        ed.load(&snapshot.stored, window, cx);
        ed
    }

    fn load(&mut self, stored: &RuntimeSettings, window: &mut Window, cx: &mut App) {
        let ui = stored
            .ui_dir
            .as_deref()
            .and_then(|p| p.to_str())
            .unwrap_or_default();
        let roots = stored
            .project_roots
            .iter()
            .map(|p| p.to_string_lossy())
            .collect::<Vec<_>>()
            .join("\n");
        for (field, value) in [(&self.ui, ui), (&self.roots, roots.as_str())] {
            if field.read(cx).value().as_ref() != value {
                field.update(cx, |s, cx| s.set_value(value.to_owned(), window, cx));
            }
        }
        self.base = json!(stored);
        self.notice = None;
    }

    fn value(&self, cx: &App) -> Value {
        let ui = self.ui.read(cx).value();
        let roots = self.roots.read(cx).value().replace("\r\n", "\n");
        // Keep a final empty line as an in-progress edit.
        let paths: Vec<_> = if roots.is_empty() {
            Vec::new()
        } else {
            roots.split('\n').collect()
        };
        // Compare path spelling exactly. PathBuf equality ignores some separators.
        json!({
            "runs_dir": self.base["runs_dir"],
            "ui_dir": (!ui.is_empty()).then(|| ui.as_ref()),
            "project_roots": paths,
        })
    }

    fn finish(&mut self, result: Result<Value>, revision: &str, desired: Value) {
        self.saving = false;
        self.notice = Some(match &result {
            Ok(data)
                if let Some(saved) = Snapshot::parse(data)
                    && saved.revision != revision
                    && json!(saved.stored) == desired =>
            {
                self.base = desired;
                "Saved. Restart the server to apply changes.".into()
            }
            Err(e)
                if let Some(error) = api::http_error(e)
                    && error.status.as_u16() == 400 =>
            {
                format!("Not saved. {}", error.detail)
            }
            _ => "Save unconfirmed. Draft kept. Check settings before retrying.".into(),
        });
    }

    fn dirty(&self, cx: &App) -> bool {
        self.value(cx) != self.base
    }
}

impl Spark {
    pub(super) fn apply_runtime(&mut self, paths: Option<Snapshot>, w: &mut Window, cx: &mut App) {
        if self.disconnected {
            return;
        }
        if let (Some(ed), Some(latest)) = (&mut self.overview.paths, &paths)
            && !ed.saving
            && ed.base != json!(latest.stored)
        {
            let draft = ed.value(cx);
            if draft == ed.base || draft == json!(latest.stored) {
                ed.load(&latest.stored, w, cx);
            }
        }
        self.overview.runtime = paths;
    }

    pub(super) fn runtime_button(&self, cx: &Context<Self>) -> Button {
        let label = match &self.overview.paths {
            Some(ed) if ed.saving => "Runtime paths · Saving…",
            Some(ed) if ed.dirty(cx) => "Runtime paths · Unsaved",
            _ => "Runtime paths",
        };
        Button::new("runtime-paths")
            .xsmall()
            .label(label)
            .on_click(cx.listener(|v, _, w, cx| {
                if v.overview_visible() {
                    v.leave_overlays(cx);
                    v.overlay = Some(Overlay::RuntimePaths);
                    v.picker_focus.focus(w, cx);
                    if !v.disconnected {
                        v.load_workspace_settings(cx);
                    } else {
                        cx.notify();
                    }
                }
            }))
    }

    fn runtime_ready(&self) -> Result<&Snapshot, &'static str> {
        if self.overview.paths.as_ref().is_some_and(|ed| ed.saving) {
            return Err("Saving runtime paths…");
        }
        if self.disconnected {
            return Err("Reconnect to check runtime paths.");
        }
        if self.settings_task.is_some() {
            return Err("Checking settings…");
        }
        self.overview
            .runtime
            .as_ref()
            .ok_or(if self.overview.summaries {
                "Runtime paths unavailable. Check the server configuration and reopen."
            } else {
                "Checking settings…"
            })
    }

    fn runtime_status<'a>(&self, ed: &'a Editor, cx: &App) -> (&'a str, bool, bool) {
        let latest = match self.runtime_ready() {
            Ok(latest) => latest,
            Err(status) => return (status, false, false),
        };
        if ed.base != json!(latest.stored) {
            return (
                "Runtime paths changed. Draft kept. Discard to reload.",
                false,
                true,
            );
        }
        let draft = ed.value(cx);
        if draft == ed.base {
            return (
                ed.notice.as_deref().unwrap_or("No unsaved changes."),
                false,
                false,
            );
        }
        // Preserve untouched paths verbatim, including existing edge spaces.
        let invalid =
            |path: &str| path.is_empty() || path.trim() != path || path.contains(char::is_control);
        let stored = ed.base["project_roots"].as_array();
        if draft["ui_dir"] != ed.base["ui_dir"] && draft["ui_dir"].as_str().is_some_and(invalid)
            || draft["project_roots"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|path| {
                    path.as_str().is_some_and(invalid)
                        && !stored.is_some_and(|paths| paths.contains(path))
                })
        {
            return (
                "Remove blank lines, control characters and spaces at path edges.",
                false,
                true,
            );
        }
        (
            ed.notice.as_deref().unwrap_or("Unsaved changes."),
            true,
            true,
        )
    }

    fn discard_runtime(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.panel_is(Panel::RuntimePaths)
            && self
                .overview
                .paths
                .as_ref()
                .is_some_and(|ed| self.runtime_status(ed, cx).2)
            && let (Some(ed), Some(current)) = (&mut self.overview.paths, &self.overview.runtime)
        {
            ed.load(&current.stored, w, cx);
            self.picker_focus.focus(w, cx);
            cx.notify();
        }
    }

    fn save_runtime(&mut self, cx: &mut Context<Self>) {
        let (Some(ed), Some(current)) = (&self.overview.paths, &self.overview.runtime) else {
            return;
        };
        if !self.panel_is(Panel::RuntimePaths) || !self.runtime_status(ed, cx).1 {
            return;
        }
        let desired = ed.value(cx);
        let revision = current.revision.clone();
        let request = self.api.patch_settings(json!({
            "section": "runtime", "expected_revision": revision, "value": desired,
        }));
        self.overview.paths.as_mut().unwrap().saving = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = api::json(request).await;
            let _ = this.update(cx, |view, cx| {
                if let Some(ed) = &mut view.overview.paths {
                    ed.finish(result, &revision, desired);
                }
                if !view.disconnected {
                    view.load_workspace_settings(cx);
                } else {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn runtime_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let mut panel = v_flex()
            .track_focus(&self.picker_focus)
            .flex_1()
            .min_h_0()
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .justify_between()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Runtime paths"),
                    )
                    .child(
                        Button::new("runtime-done")
                            .small()
                            .label("Done")
                            .accessibility_label("Done. Any unsaved draft is kept.")
                            .on_click(cx.listener(|v, _, w, cx| v.open_overview(w, cx))),
                    ),
            );
        if self.overview.paths.is_none()
            && let Some(current) = &self.overview.runtime
        {
            self.overview.paths = Some(Editor::new(current, window, cx));
        }
        let notice = |status: &str| {
            LiveRegion::new("runtime-status", status.to_owned())
                .text_xs()
                .text_color(rgb(ACCENT))
        };
        let current = self
            .overview
            .runtime
            .as_ref()
            .filter(|_| !self.disconnected);
        let Some(ed) = self
            .overview
            .paths
            .as_ref()
            .filter(|ed| current.is_some() || ed.saving || ed.dirty(cx))
        else {
            return panel
                .child(notice(
                    self.runtime_ready()
                        .err()
                        .unwrap_or("Runtime paths unavailable."),
                ))
                .into_any_element();
        };
        let (status, can_save, can_discard) = self.runtime_status(ed, cx);
        let ui_note = "Serve only trusted UI files. A folder without index.html can prevent the server from starting.";
        let roots_note = "One server path per line. Use absolute paths or ~/ for the server home.";
        let field = |label: &'static str, input, help: &'static str, color, active: &str| {
            card()
                .flex_shrink_0()
                .child(heading(label, MUTED))
                .child(
                    Textarea::new(input)
                        .readonly(ed.saving)
                        .aria_label(format!("{label}. {help} {active}")),
                )
                .child(note(color, help))
                .child(note(MUTED, active.to_owned()))
        };
        let fields = v_flex()
            .gap_3()
            .child(note(
                MUTED,
                "Leave a field empty for defaults. Changes require a server restart.",
            ))
            .child(field(
                "UI directory",
                &ed.ui,
                ui_note,
                WARNING,
                current.map_or("In use · Unknown", |s| &s.ui_note),
            ))
            .child(field(
                "Project roots",
                &ed.roots,
                roots_note,
                MUTED,
                current.map_or("In use · Unknown", |s| &s.roots_note),
            ));
        panel = panel.child(ui::scroll_box("runtime-fields".into(), fields));
        panel
            .child(notice(status))
            .child(
                h_flex()
                    .gap_2()
                    .child(action(
                        "runtime-save".into(),
                        "Save",
                        "Save runtime paths",
                        can_save,
                        !can_save,
                        cx.listener(|v, _, _, cx| v.save_runtime(cx)),
                    ))
                    .child(action(
                        "runtime-discard".into(),
                        "Discard",
                        "Discard runtime paths changes",
                        false,
                        !can_discard,
                        cx.listener(|v, _, w, cx| v.discard_runtime(w, cx)),
                    )),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Focusable;

    fn settings(revision: &str) -> Value {
        let active = json!({"runs_dir":null,"ui_dir":"/active","project_roots":["/east"]});
        json!({"runtime":{
            "revision":revision,"scope":"workspace","validation_errors":[],
            "stored":{"runs_dir":"/legacy","ui_dir":"/saved","project_roots":["/old"]},
            "effective":active,"active_startup":active,
            "sources":{"ui_dir":"CLI override; retained until restart","project_roots":"stored"}
        }})
    }

    #[test]
    fn runtime_requires_a_complete_lossless_section() {
        let mut data = settings("one");
        let paths = Snapshot::parse(&data).unwrap();
        assert_eq!(paths.ui_note, "In use (CLI override)\n/active");
        let mut defaults = settings("one");
        for key in ["active_startup", "effective"] {
            defaults["runtime"][key]["ui_dir"] = Value::Null;
            defaults["runtime"][key]["project_roots"] = json!([]);
        }
        let blank = Snapshot::parse(&defaults).unwrap();
        assert!(
            blank.ui_note.contains("Not configured") && blank.roots_note.contains("Default roots")
        );
        defaults["runtime"]["effective"]["ui_dir"] = json!("/other");
        assert!(Snapshot::parse(&defaults).is_none());
        data["runtime"]["stored"]["project_roots"] = json!(["/east\n/west"]);
        assert!(Snapshot::parse(&data).is_none());
        data["runtime"]["stored"] = json!({"project_roots":[]});
        assert!(Snapshot::parse(&data).is_none());
        let mut data = settings("one");
        data["runtime"]["validation_errors"] = json!(["Invalid path"]);
        assert!(Snapshot::parse(&data).is_none());
    }

    #[gpui::test]
    fn runtime_draft_survives_navigation_conflict_and_unconfirmed_save(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let view = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            view.update(cx, |v, cx| {
                let original = settings("one");
                v.apply_runtime(Snapshot::parse(&original), w, cx);
                v.overlay = Some(Overlay::RuntimePaths);
                v.runtime_panel(w, cx);
                let ed = v.overview.paths.as_ref().unwrap();
                assert!(!ed.dirty(cx));
                ed.ui.update(cx, |s, cx| s.set_value("/saved/", w, cx));
                assert!(ed.dirty(cx));
                ed.ui.update(cx, |s, cx| s.set_value("", w, cx));
                ed.roots.update(cx, |s, cx| s.set_value("/a\n\n/b", w, cx));
                assert!(!v.runtime_status(ed, cx).1);
                ed.roots.update(cx, |s, cx| s.set_value("/a\n/café", w, cx));
                let desired = ed.value(cx);
                assert_eq!(
                    desired,
                    json!({"runs_dir":"/legacy","ui_dir":null,"project_roots":["/a","/café"]})
                );
                assert!(v.runtime_status(ed, cx).1);
                v.leave_overlays(cx);
                v.apply_runtime(Snapshot::parse(&settings("two")), w, cx);
                let ed = v.overview.paths.as_ref().unwrap();
                assert_eq!(ed.value(cx), desired);
                assert!(v.runtime_status(ed, cx).1);
                assert_eq!(v.runtime_ready().unwrap().revision, "two");
                let mut conflict = settings("three");
                conflict["runtime"]["stored"]["runs_dir"] = json!("/legacy/");
                v.apply_runtime(Snapshot::parse(&conflict), w, cx);
                let ed = v.overview.paths.as_ref().unwrap();
                assert_eq!(ed.value(cx), desired);
                assert!(!v.runtime_status(ed, cx).1);
                v.apply_runtime(Snapshot::parse(&original), w, cx);
                let ed = v.overview.paths.as_mut().unwrap();
                let rejected = api::HttpError {
                    status: reqwest::StatusCode::BAD_REQUEST,
                    detail: "Rejected root".into(),
                };
                ed.finish(Err(rejected.into()), "one", desired.clone());
                assert_eq!(ed.notice.as_deref(), Some("Not saved. Rejected root"));
                assert!(ed.dirty(cx));
                let mut receipt = settings("three");
                receipt["runtime"]["stored"] = desired.clone();
                for (reply, revision) in [(settings("other"), "one"), (receipt.clone(), "three")] {
                    ed.finish(Ok(reply), revision, desired.clone());
                    assert!(ed.dirty(cx) && ed.notice.as_deref().unwrap().contains("unconfirmed"));
                }
                ed.saving = true;
                v.apply_runtime(Snapshot::parse(&receipt), w, cx);
                let ed = v.overview.paths.as_mut().unwrap();
                assert!(ed.saving && ed.dirty(cx));
                ed.finish(Ok(receipt), "one", desired);
                assert!(!ed.dirty(cx) && !ed.saving);
                assert!(ed.notice.as_deref().unwrap().contains("Restart"));
            });
        });
    }

    #[gpui::test]
    fn runtime_refresh_keeps_focus_and_never_discards_an_unverified_draft(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let view = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            view.update(cx, |v, cx| {
                v.overlay = Some(Overlay::RuntimePaths);
                v.apply_runtime(Snapshot::parse(&settings("one")), w, cx);
                v.runtime_panel(w, cx);
                let ed = v.overview.paths.as_ref().unwrap();
                ed.ui.update(cx, |s, cx| s.focus(w, cx));
                let mut changed = settings("two");
                changed["runtime"]["stored"]["ui_dir"] = json!("/new ");
                changed["runtime"]["stored"]["project_roots"] = json!(["/old "]);
                v.apply_runtime(Snapshot::parse(&changed), w, cx);
                v.runtime_panel(w, cx);
                let ed = v.overview.paths.as_ref().unwrap();
                assert!(ed.ui.focus_handle(cx).is_focused(w));
                assert_eq!(ed.value(cx)["ui_dir"], "/new ");
                ed.roots.update(cx, |s, cx| s.set_value("/old \n/a", w, cx));
                assert!(v.runtime_status(ed, cx).1);
                ed.roots
                    .update(cx, |s, cx| s.set_value("/old \n/a ", w, cx));
                assert!(!v.runtime_status(ed, cx).1);
                ed.roots.update(cx, |s, cx| s.set_value("/old \n", w, cx));
                assert!(ed.dirty(cx) && !v.runtime_status(ed, cx).1);
                ed.roots.update(cx, |s, cx| s.set_value("/a\r\n/b", w, cx));
                let draft = ed.value(cx);
                assert_eq!(draft["project_roots"], json!(["/a", "/b"]));
                assert!(v.runtime_status(ed, cx).1);

                v.disconnected = true;
                v.apply_runtime(Snapshot::parse(&settings("late")), w, cx);
                assert_eq!(v.overview.runtime.as_ref().unwrap().revision, "two");
                v.save_runtime(cx);
                v.discard_runtime(w, cx);
                let ed = v.overview.paths.as_ref().unwrap();
                assert!(!ed.saving && !v.runtime_status(ed, cx).1);
                assert_eq!(ed.value(cx), draft);
                v.connect(cx);
                assert_eq!(v.runtime_ready().err(), Some("Checking settings…"));
                v.overview.summaries = true;
                v.apply_runtime(None, w, cx);
                v.discard_runtime(w, cx);
                assert_eq!(v.overview.paths.as_ref().unwrap().value(cx), draft);
                v.apply_runtime(Snapshot::parse(&settings("three")), w, cx);
                // Typing the original values back cannot resolve a server conflict.
                let ed = v.overview.paths.as_ref().unwrap();
                ed.roots.update(cx, |s, cx| s.set_value("/old ", w, cx));
                assert!(!ed.dirty(cx));
                let (_, save, discard) = v.runtime_status(ed, cx);
                assert!(!save && discard);
                v.discard_runtime(w, cx);
                assert!(!v.runtime_status(v.overview.paths.as_ref().unwrap(), cx).2);
                assert_eq!(
                    v.overview.paths.as_ref().unwrap().value(cx),
                    settings("three")["runtime"]["stored"]
                );
            });
        });
    }
}
