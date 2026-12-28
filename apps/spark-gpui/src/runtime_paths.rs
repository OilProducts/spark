//! Workspace runtime paths. The server resolves these on its next start.
use super::*;
use gpui_component::{h_flex, live_region::LiveRegion, v_flex};
use spark_common::settings::RuntimeSettings;
use ui::{ACCENT, MUTED, WARNING, action, card, heading, note};

#[derive(Clone)]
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
            Some(format!("In use · {value} ({source})"))
        };
        // One root per line must round-trip without splitting a stored filename.
        if view["scope"] != "workspace"
            || revision.is_empty()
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
    original: Snapshot,
    ui: Entity<TextareaState>,
    roots: Entity<TextareaState>,
    saving: bool,
    notice: Option<&'static str>,
}

impl Editor {
    fn new(snapshot: &Snapshot, window: &mut Window, cx: &mut Context<Spark>) -> Self {
        let stored = &snapshot.stored;
        // A single-line input silently removes line breaks on paste.
        let mut field = |value, rows| {
            let input = cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(rows, 6)
                    .submit_on_enter(false)
                    .default_value(value)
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
        Self {
            original: snapshot.clone(),
            ui: field(ui.to_owned(), 1),
            roots: field(roots, 3),
            saving: false,
            notice: None,
        }
    }

    fn value(&self, cx: &App) -> Value {
        let ui = self.ui.read(cx).value();
        let roots = self.roots.read(cx).value();
        // Compare path spelling exactly. PathBuf equality ignores some separators.
        json!({
            "runs_dir": self.original.stored.runs_dir,
            "ui_dir": (!ui.is_empty()).then(|| ui.as_ref()),
            "project_roots": roots.lines().collect::<Vec<_>>(),
        })
    }

    fn finish(&mut self, result: Result<Value>, desired: &Value) {
        self.saving = false;
        self.notice = Some(match result {
            Ok(data)
                if let Some(saved) = Snapshot::parse(&data)
                    && saved.revision != self.original.revision
                    && json!(saved.stored) == *desired =>
            {
                self.original = saved;
                "Saved. Restart the server to apply changes."
            }
            Err(e) if api::http_error(&e).is_some_and(|e| e.status.as_u16() == 400) => {
                "Paths rejected. Check for absolute project roots on the server."
            }
            _ => "Save unconfirmed. Draft kept. Check settings before retrying.",
        });
    }

    fn dirty(&self, cx: &App) -> bool {
        self.value(cx) != json!(self.original.stored)
    }
}

impl Spark {
    pub(super) fn apply_runtime(&mut self, paths: Option<Snapshot>, cx: &App) {
        if let (Some(ed), Some(latest)) = (&self.overview.paths, &paths)
            && latest.revision != ed.original.revision
            && !ed.saving
            && !ed.dirty(cx)
        {
            self.overview.paths = None;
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
                    v.load_workspace_settings(cx);
                }
            }))
    }

    fn runtime_status(&self, ed: &Editor, cx: &App) -> (&'static str, bool) {
        if ed.saving {
            return ("Saving runtime paths…", false);
        }
        if self.settings_task.is_some() {
            return ("Checking settings…", false);
        }
        let Some(latest) = &self.overview.runtime else {
            return ("Cannot verify runtime paths. Reopen to refresh.", false);
        };
        if latest.revision != ed.original.revision {
            return ("Settings changed. Draft kept. Discard to reload.", false);
        }
        if !ed.dirty(cx) {
            return (ed.notice.unwrap_or("No unsaved changes."), false);
        }
        let ui = ed.ui.read(cx).value();
        let roots = ed.roots.read(cx).value();
        if ui.contains(char::is_control)
            || ui.trim() != ui.as_ref()
            || roots
                .lines()
                .any(|p| p.is_empty() || p.trim() != p || p.contains(char::is_control))
        {
            return (
                "Remove blank lines, control characters and spaces at path edges.",
                false,
            );
        }
        (ed.notice.unwrap_or("Unsaved changes."), true)
    }

    fn save_runtime(&mut self, cx: &mut Context<Self>) {
        let Some(ed) = &self.overview.paths else {
            return;
        };
        if !self.panel_is(Panel::RuntimePaths) || !self.runtime_status(ed, cx).1 {
            return;
        }
        let desired = ed.value(cx);
        let request = self.api.patch_settings(json!({
            "section": "runtime", "expected_revision": ed.original.revision, "value": desired,
        }));
        self.overview.paths.as_mut().unwrap().saving = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = api::json(request).await;
            let _ = this.update(cx, |view, cx| {
                // The workspace draft survives navigation and cannot be discarded mid-save.
                let ed = view.overview.paths.as_mut().unwrap();
                ed.finish(result, &desired);
                view.load_workspace_settings(cx);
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
                            .accessibility_label(
                                "Done editing runtime paths. Unsaved draft is kept.",
                            )
                            .on_click(cx.listener(|v, _, w, cx| v.open_overview(w, cx))),
                    ),
            );
        if self.overview.paths.is_none()
            && let Some(current) = &self.overview.runtime
        {
            self.overview.paths = Some(Editor::new(current, window, cx));
        }
        let Some(ed) = &self.overview.paths else {
            let status = if self.settings_task.is_some() {
                "Checking settings…"
            } else {
                "Runtime paths unavailable. Check the server configuration and reopen."
            };
            return panel
                .child(LiveRegion::new("runtime-status", status))
                .into_any_element();
        };
        let (status, can_save) = self.runtime_status(ed, cx);
        let current = self.overview.runtime.as_ref().unwrap_or(&ed.original);
        let ui_note = "Use only trusted UI files. The server can serve them to browsers.";
        let roots_note = "One absolute server path per line.";
        let field = |label: &'static str, input, help: &'static str, color, active: &String| {
            card()
                .flex_shrink_0()
                .child(heading(label, MUTED))
                .child(
                    Textarea::new(input)
                        .readonly(ed.saving)
                        .aria_label(format!("{label}. {help} {active}")),
                )
                .child(note(color, help))
                .child(note(MUTED, active.clone()))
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
                &current.ui_note,
            ))
            .child(field(
                "Project roots",
                &ed.roots,
                roots_note,
                MUTED,
                &current.roots_note,
            ));
        panel = panel.child(ui::scroll_box("runtime-fields".into(), fields));
        panel
            .child(
                LiveRegion::new("runtime-status", status)
                    .text_xs()
                    .text_color(rgb(ACCENT)),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(action(
                        "runtime-save".into(),
                        "Save",
                        "Save runtime paths",
                        true,
                        !can_save,
                        cx.listener(|v, _, _, cx| v.save_runtime(cx)),
                    ))
                    .child(action(
                        "runtime-discard".into(),
                        "Discard",
                        "Discard runtime paths changes",
                        false,
                        ed.saving,
                        cx.listener(|v, _, w, cx| {
                            if v.panel_is(Panel::RuntimePaths)
                                && v.overview.paths.as_ref().is_some_and(|ed| !ed.saving)
                            {
                                v.overview.paths = None;
                                v.overview.runtime = None;
                                v.picker_focus.focus(w, cx);
                                v.load_workspace_settings(cx);
                            }
                        }),
                    )),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(paths.ui_note.contains("/active (CLI override)"));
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
                v.apply_runtime(Snapshot::parse(&original), cx);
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
                v.apply_runtime(Snapshot::parse(&settings("two")), cx);
                let ed = v.overview.paths.as_ref().unwrap();
                assert_eq!(ed.value(cx), desired);
                assert!(!v.runtime_status(ed, cx).1);
                v.apply_runtime(Snapshot::parse(&original), cx);
                let ed = v.overview.paths.as_mut().unwrap();
                ed.finish(Ok(settings("other")), &desired);
                assert!(ed.dirty(cx) && ed.notice.unwrap().contains("unconfirmed"));
                ed.saving = true;
                let mut receipt = settings("three");
                receipt["runtime"]["stored"] = desired.clone();
                v.apply_runtime(Snapshot::parse(&receipt), cx);
                let ed = v.overview.paths.as_mut().unwrap();
                assert!(ed.saving);
                ed.finish(Ok(receipt), &desired);
                assert!(!ed.dirty(cx) && !ed.saving);
                assert!(ed.notice.unwrap().contains("Restart"));
            });
        });
    }
}
