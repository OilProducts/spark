//! Workspace settings shared by the server and command-line client.
use super::*;
use gpui_component::{h_flex, v_flex};
use spark_common::settings::{ConnectionSettings, RuntimeSettings};
use ui::{colored_heading, colored_note};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Section {
    Runtime,
    Connections,
}

impl Section {
    fn key(self) -> &'static str {
        match self {
            Self::Runtime => "runtime",
            Self::Connections => "connections",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Runtime => "Runtime paths",
            Self::Connections => "Connections",
        }
    }

    fn fields(self) -> &'static [&'static str] {
        match self {
            Self::Runtime => &["ui_dir", "project_roots"],
            Self::Connections => &["server_host", "server_port", "client_api_base_url"],
        }
    }

    // Decodable fields can still fail domain validation (e.g. a URL with credentials).
    fn decode(self, value: Value) -> Option<(Value, bool)> {
        value.as_object()?;
        match self {
            Self::Runtime => {
                let s: RuntimeSettings = serde_json::from_value(value).ok()?;
                Some((json!(s), s.validate().is_ok()))
            }
            Self::Connections => {
                let s: ConnectionSettings = serde_json::from_value(value).ok()?;
                Some((json!(s), s.validate().is_ok()))
            }
        }
    }
}

// A replacement can hide differences in the original invalid values. Pin it to
// the exact document reviewed without keeping those values in the editor.
#[derive(Clone, PartialEq)]
struct Repair {
    revision: String,
    warning: String,
}

pub(super) struct Snapshot {
    repair: Option<Repair>,
    revision: String,
    stored: Value,
    notes: HashMap<&'static str, String>,
}

impl Snapshot {
    fn parse(data: &Value, section: Section) -> Option<Self> {
        let view = &data[section.key()];
        let revision = view["revision"].as_str()?;
        let stored = &view["stored"];
        let active = &view["effective"];
        if view["scope"] != "workspace" || revision.trim().is_empty() {
            return None;
        }
        let errors = view["validation_errors"].as_array()?;
        if !errors.is_empty() {
            if !errors
                .iter()
                .all(|e| e.as_str().is_some_and(|s| !s.trim().is_empty()))
            {
                return None;
            }
            return Self::replacement(view, section, revision);
        }
        let mut notes = HashMap::new();
        let mut current = |key: &'static str, value: &str| {
            let source = view["sources"][key].as_str()?.split(';').next()?;
            notes.insert(key, format!("In use ({source})\n{value}"));
            Some(())
        };
        match section {
            Section::Runtime => {
                let paths: RuntimeSettings = serde_json::from_value(stored.clone()).ok()?;
                // One root per line must round-trip without splitting a stored filename.
                if json!(paths) != *stored
                    || active != &view["active_startup"]
                    || paths.ui_dir.iter().chain(&paths.project_roots).any(|p| {
                        p.as_os_str().is_empty() || p.to_string_lossy().contains(char::is_control)
                    })
                {
                    return None;
                }
                current(
                    "ui_dir",
                    match active.get("ui_dir")? {
                        Value::Null => "Not configured",
                        path => path.as_str()?,
                    },
                )?;
                let roots: Vec<String> =
                    serde_json::from_value(active["project_roots"].clone()).ok()?;
                current(
                    "project_roots",
                    &if roots.is_empty() {
                        "Default roots".into()
                    } else {
                        roots.join("\n")
                    },
                )?;
            }
            Section::Connections => {
                for value in [stored, active] {
                    let settings: ConnectionSettings =
                        serde_json::from_value(value.clone()).ok()?;
                    settings.validate().ok()?;
                    if json!(settings) != *value
                        || settings
                            .client_api_base_url
                            .as_deref()
                            .is_some_and(|url| url.contains(char::is_control))
                    {
                        return None;
                    }
                }
                // The running server's own URL can differ from the target of new CLI commands.
                for key in ["server_host", "server_port"] {
                    if active[key] != view["running_server"][key] {
                        return None;
                    }
                }
                current("server_host", active["server_host"].as_str()?)?;
                current("server_port", &active["server_port"].as_u64()?.to_string())?;
                let target = active["client_api_base_url"].as_str()?;
                let target = match view.get("client_config_dir")? {
                    Value::Null => target.to_owned(),
                    dir => format!("{target}\nCommand-line settings folder · {}", dir.as_str()?),
                };
                current("client_api_base_url", &target)?;
            }
        }
        Some(Self {
            revision: revision.into(),
            stored: stored.clone(),
            notes,
            repair: None,
        })
    }

    fn replacement(view: &Value, section: Section, revision: &str) -> Option<Self> {
        let stored = view.get("stored").filter(|v| !v.is_null())?;
        let mut values = view.get("repair_defaults")?.clone();
        // A valid stored section can have errors resolving the CLI environment.
        // Only repair an actual decoding or validation failure in stored data.
        let (defaults, running, fields) = match section {
            Section::Runtime => (
                json!(RuntimeSettings::default()),
                &view["active_startup"],
                [
                    ("ui_dir", "UI directory"),
                    ("project_roots", "project roots"),
                    ("runs_dir", "legacy runs directory"),
                ],
            ),
            Section::Connections => (
                json!(ConnectionSettings::default()),
                &view["running_server"],
                [
                    ("server_host", "server host"),
                    ("server_port", "server port"),
                    ("client_api_base_url", "command-line URL"),
                ],
            ),
        };
        // Refuse a different schema or defaults before dropping unrecognized keys.
        if values != defaults || section.decode(running.clone())?.0 != *running {
            return None;
        }
        // A decoding failure returns the raw section (optional keys may
        // be absent). A validation failure returns all the typed fields.
        if let Some((full, valid)) = section.decode(stored.clone())
            && (valid || full != *stored)
        {
            return None;
        }
        // Do not infer the cause of an error from which startup notes resolved.
        let effective = view.get("effective")?;
        if !effective.is_null() && section.decode(effective.clone())?.0 != *effective {
            return None;
        }

        let mut reset = Vec::new();
        for (key, label) in fields {
            let Some(value) = stored.get(key) else {
                if !stored.is_object() {
                    reset.push(label);
                }
                continue;
            };
            // Each field validates independently in spark-common.
            if key == "project_roots"
                && let Some(roots) = value.as_array()
            {
                let mut keep = Vec::new();
                for root in roots {
                    let Some(path) = root.as_str() else { continue };
                    if path.contains(char::is_control) {
                        return None;
                    }
                    // Wasm's Path::is_absolute rejects even /east. Preserve server
                    // paths across platforms and let the server validate on Save.
                    if browse::absolute(path)
                        || path == "~"
                        || path.starts_with("~/")
                        || path.starts_with(r"~\")
                    {
                        keep.push(path);
                    } else if path.contains([':', '\\']) {
                        return None;
                    }
                }
                if keep.len() != roots.len() {
                    reset.push("invalid project roots");
                }
                values[key] = json!(keep);
            } else if let Some((_, true)) = section.decode(json!({key:value})) {
                if key != "runs_dir" && value.as_str().is_some_and(|s| s.contains(char::is_control))
                {
                    return None;
                }
                values[key] = value.clone();
            } else {
                reset.push(label);
            }
        }
        if stored
            .as_object()
            .is_some_and(|obj| obj.keys().any(|key| values.get(key).is_none()))
        {
            reset.push("unrecognized settings");
        }
        if reset.is_empty() {
            return None;
        }
        let mut warning = format!(
            "This repair starts without {}. Save replaces this section. Empty fields use defaults.",
            reset.join(", ")
        );
        if section == Section::Runtime {
            warning.push_str(if reset.contains(&"legacy runs directory") {
                " Save clears the legacy runs directory setting."
            } else {
                " The legacy runs directory setting stays unchanged."
            });
        }
        Some(Self {
            revision: revision.into(),
            stored: values,
            notes: HashMap::new(),
            repair: Some(Repair {
                revision: revision.into(),
                warning,
            }),
        })
    }
}

pub(super) struct Editor {
    section: Section,
    // Normal edits follow unrelated revision changes. Repairs require a fresh review.
    base: Value,
    repair: Option<Repair>,
    inputs: HashMap<&'static str, Entity<TextareaState>>,
    saving: bool,
    notice: Option<String>,
}

const CONFLICT: &str = "Not saved. Settings changed. Draft kept.";

impl Editor {
    fn new(
        section: Section,
        snapshot: &Snapshot,
        window: &mut Window,
        cx: &mut Context<Spark>,
    ) -> Self {
        let mut inputs = HashMap::new();
        for &key in section.fields() {
            // A single-line input turns pasted line breaks into spaces.
            let rows = if key == "project_roots" { 3 } else { 1 };
            let input = cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(rows, 6)
                    .submit_on_enter(false)
            });
            cx.subscribe(&input, move |v, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    if let Some(ed) = v.overview.server_editors.get_mut(&section) {
                        ed.notice = None;
                    }
                    cx.notify();
                }
            })
            .detach();
            inputs.insert(key, input);
        }
        let mut ed = Self {
            section,
            base: Value::Null,
            repair: snapshot.repair.clone(),
            inputs,
            saving: false,
            notice: None,
        };
        ed.load(&snapshot.stored, window, cx);
        ed
    }

    fn load(&mut self, stored: &Value, window: &mut Window, cx: &mut App) {
        for (&key, field) in &self.inputs {
            let value = match &stored[key] {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                Value::Array(paths) => paths
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join("\n"),
                _ => String::new(),
            };
            if field.read(cx).value().as_ref() != value {
                field.update(cx, |s, cx| s.set_value(value, window, cx));
            }
        }
        self.base = stored.clone();
        self.notice = None;
    }

    fn value(&self, cx: &App) -> Value {
        let mut draft = self.base.clone();
        for (&key, field) in &self.inputs {
            let text = field.read(cx).value();
            let s = text.as_ref();
            draft[key] = match key {
                // Keep a final empty line as an in-progress edit.
                "project_roots" if s.is_empty() => json!([]),
                "project_roots" => json!(s.replace("\r\n", "\n").split('\n').collect::<Vec<_>>()),
                _ if s.is_empty() => Value::Null,
                // Keep invalid port text dirty so a refresh cannot overwrite it.
                "server_port"
                    if s.bytes().all(|b| b.is_ascii_digit())
                        && let Ok(port) = s.parse::<u16>() =>
                {
                    json!(port)
                }
                _ => json!(s),
            };
        }
        draft
    }

    fn validation_error(&self, draft: &Value) -> Option<&'static str> {
        if self.section == Section::Connections {
            let Ok(settings) = serde_json::from_value::<ConnectionSettings>(draft.clone()) else {
                return Some("Enter a whole port number from 0 to 65535.");
            };
            if (ConnectionSettings {
                server_host: settings.server_host.clone(),
                ..Default::default()
            })
            .validate()
            .is_err()
            {
                return Some("Enter an IP address or hostname for Server host.");
            }
            if draft["client_api_base_url"] != self.base["client_api_base_url"]
                && settings.client_api_base_url.as_deref().is_some_and(|url| {
                    url.contains(char::is_whitespace) || url.contains(char::is_control)
                })
            {
                return Some("Remove whitespace and control characters from the command-line URL.");
            }
            if settings.validate().is_err() {
                return Some(
                    "Enter an HTTP(S) command-line URL without credentials, query or fragment.",
                );
            }
            return None;
        }
        // Preserve untouched paths verbatim, including existing edge spaces.
        let invalid =
            |path: &str| path.is_empty() || path.trim() != path || path.contains(char::is_control);
        let stored = self.base["project_roots"].as_array();
        if draft["ui_dir"] != self.base["ui_dir"] && draft["ui_dir"].as_str().is_some_and(invalid)
            || draft["project_roots"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|path| {
                    path.as_str().is_some_and(invalid)
                        && !stored.is_some_and(|paths| paths.contains(path))
                })
        {
            return Some("Remove blank lines, control characters and spaces at path edges.");
        }
        None
    }

    fn finish(&mut self, result: Result<Value>, revision: &str, desired: Value) {
        self.saving = false;
        self.notice = Some(match &result {
            Ok(data)
                if let Some(saved) = Snapshot::parse(data, self.section)
                    && saved.repair.is_none()
                    && saved.revision != revision
                    && saved.stored == desired =>
            {
                self.base = desired;
                self.repair = None;
                match self.section {
                    Section::Runtime => "Saved. Restart the server to apply changes.",
                    Section::Connections => {
                        "Saved. Restart the server to apply host or port changes."
                    }
                }
                .into()
            }
            Err(e) if api::http_error(e).is_some_and(|e| e.status.as_u16() == 400) => {
                "Not saved. Check the values against the server’s requirements.".into()
            }
            Err(e) if api::http_error(e).is_some_and(|e| e.status.as_u16() == 409) => {
                CONFLICT.into()
            }
            _ => "Save unconfirmed. Draft kept. Check settings before retrying.".into(),
        });
    }

    pub(super) fn dirty(&self, cx: &App) -> bool {
        self.repair.is_some() || self.value(cx) != self.base
    }
}

impl Spark {
    pub(super) fn apply_server_settings(
        &mut self,
        data: Option<&Value>,
        w: &mut Window,
        cx: &mut App,
    ) {
        if self.disconnected {
            return;
        }
        self.overview.server_settings.clear();
        for section in [Section::Runtime, Section::Connections] {
            let Some(latest) = data.and_then(|d| Snapshot::parse(d, section)) else {
                continue;
            };
            if let Some(ed) = self.overview.server_editors.get_mut(&section)
                && !ed.saving
            {
                if latest.repair.is_some() {
                    if !ed.dirty(cx) {
                        self.overview.server_editors.remove(&section);
                    }
                } else if (ed.repair.is_some() || ed.base != latest.stored)
                    && (!ed.dirty(cx) || ed.value(cx) == latest.stored)
                {
                    // Readback may confirm a repair even if the Save reply was lost.
                    ed.repair = None;
                    ed.load(&latest.stored, w, cx);
                }
            }
            self.overview.server_settings.insert(section, latest);
        }
    }

    pub(super) fn server_button(&self, section: Section, cx: &Context<Self>) -> Button {
        let title = section.title();
        let label = match self.overview.server_editors.get(&section) {
            Some(ed) if ed.saving => format!("{title} · Saving…"),
            Some(ed) if ed.dirty(cx) => format!("{title} · Unsaved"),
            _ => title.into(),
        };
        Button::new(section.key())
            .small()
            .label(label)
            .on_click(cx.listener(move |v, _, w, cx| {
                if v.panel_is(Panel::Settings) {
                    v.overlay = Some(Overlay::ServerSettings(section));
                    v.picker_focus.focus(w, cx);
                    if !v.disconnected {
                        v.load_workspace_settings(cx);
                    } else {
                        cx.notify();
                    }
                }
            }))
    }

    fn server_ready(&self, section: Section) -> Result<&Snapshot, &'static str> {
        if self
            .overview
            .server_editors
            .get(&section)
            .is_some_and(|ed| ed.saving)
        {
            return Err("Saving settings…");
        }
        if self.disconnected {
            return Err("Reconnect to check settings.");
        }
        if self.settings_task.is_some() {
            return Err("Checking settings…");
        }
        self.overview
            .server_settings
            .get(&section)
            .ok_or(if self.overview.summaries {
                "Settings unavailable. Check the server configuration and reopen."
            } else {
                "Checking settings…"
            })
    }

    fn server_status<'a>(&self, ed: &'a Editor, cx: &App) -> (&'a str, bool, bool) {
        let latest = match self.server_ready(ed.section) {
            Ok(latest) => latest,
            Err(status) => return (status, false, false),
        };
        if ed.base != latest.stored || ed.repair != latest.repair {
            return (
                if ed.notice.as_deref() == Some(CONFLICT) {
                    "Not saved. Settings changed. Draft kept. Discard to reload."
                } else {
                    "Settings changed. Draft kept. Discard to reload."
                },
                false,
                true,
            );
        }
        let draft = ed.value(cx);
        if ed.repair.is_none() && draft == ed.base {
            return (
                ed.notice.as_deref().unwrap_or("No unsaved changes."),
                false,
                false,
            );
        }
        if let Some(error) = ed.validation_error(&draft) {
            return (error, false, true);
        }
        (
            ed.notice.as_deref().unwrap_or("Unsaved changes."),
            true,
            true,
        )
    }

    fn review_repair(&mut self, section: Section, w: &mut Window, cx: &mut Context<Self>) {
        if self.panel_is(Panel::ServerSettings(section))
            && !self.overview.server_editors.contains_key(&section)
            && let Ok(snapshot) = self.server_ready(section)
            && snapshot.repair.is_some()
        {
            let ed = Editor::new(section, snapshot, w, cx);
            self.overview.server_editors.insert(section, ed);
            self.picker_focus.focus(w, cx);
            cx.notify();
        }
    }

    fn discard_server_settings(
        &mut self,
        section: Section,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.panel_is(Panel::ServerSettings(section))
            && self
                .overview
                .server_editors
                .get(&section)
                .is_some_and(|ed| self.server_status(ed, cx).2)
            && let (Some(ed), Some(current)) = (
                self.overview.server_editors.get_mut(&section),
                self.overview.server_settings.get(&section),
            )
        {
            if current.repair.is_some() {
                self.overview.server_editors.remove(&section);
            } else {
                ed.repair = None;
                ed.load(&current.stored, w, cx);
            }
            self.picker_focus.focus(w, cx);
            cx.notify();
        }
    }

    fn save_server_settings(&mut self, section: Section, cx: &mut Context<Self>) {
        let (Some(ed), Some(current)) = (
            self.overview.server_editors.get(&section),
            self.overview.server_settings.get(&section),
        ) else {
            return;
        };
        if !self.panel_is(Panel::ServerSettings(section)) || !self.server_status(ed, cx).1 {
            return;
        }
        let desired = ed.value(cx);
        let revision = current.revision.clone();
        let request = self.api.patch_settings(json!({
            "section": section.key(), "expected_revision": revision, "value": desired,
        }));
        self.overview
            .server_editors
            .get_mut(&section)
            .unwrap()
            .saving = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = api::json(request).await;
            let _ = this.update(cx, |view, cx| {
                if let Some(ed) = view.overview.server_editors.get_mut(&section) {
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

    pub(super) fn server_panel(
        &mut self,
        section: Section,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let colors = ui::colors(cx);
        let mut panel = v_flex()
            .bg(colors.workspace)
            .text_color(colors.fg)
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
                            .child(section.title()),
                    )
                    .child(
                        Button::new("server-settings-done")
                            .small()
                            .label("Done")
                            .accessibility_label("Done. Any unsaved draft is kept.")
                            .on_click(cx.listener(|v, _, w, cx| v.open_settings(w, cx))),
                    ),
            );

        let current = self
            .overview
            .server_settings
            .get(&section)
            .filter(|_| !self.disconnected);
        if let Some(snapshot) = current.filter(|s| s.repair.is_none()) {
            self.overview
                .server_editors
                .entry(section)
                .or_insert_with(|| Editor::new(section, snapshot, window, cx));
        }
        let notice = |status: &str| {
            ui::status("server-status", status.to_owned())
                .text_xs()
                .text_color(colors.accent)
        };
        let Some(ed) = self
            .overview
            .server_editors
            .get(&section)
            .filter(|ed| current.is_some() || ed.saving || ed.dirty(cx))
        else {
            if let Ok(snapshot) = self.server_ready(section)
                && let Some(repair) = &snapshot.repair
            {
                return panel
                    .child(colors.section(
                        "Before saving",
                        vec![
                            repair.warning.clone(),
                            "Review and edit the repair first. Nothing changes until you choose Save.".into(),
                        ],
                    ))
                    .child(h_flex().child(colors.action_button(
                        "review-repair".into(),
                        "Review repair",
                        format!("Review repair for {}", section.title()),
                        true,
                        false,
                        cx.listener(move |v, _, w, cx| v.review_repair(section, w, cx)),
                    )))
                    .into_any_element();
            }
            return panel
                .child(notice(
                    self.server_ready(section)
                        .err()
                        .unwrap_or("Settings unavailable."),
                ))
                .into_any_element();
        };
        let (status, can_save, can_discard) = self.server_status(ed, cx);
        let field = |key: &'static str, label: &'static str, help: &'static str, color| {
            let active = current
                .and_then(|s| s.notes.get(key))
                .map_or("In use · Unknown", String::as_str);
            colors
                .card()
                .flex_shrink_0()
                .child(colored_heading(label, colors.muted))
                .child(
                    Textarea::new(&ed.inputs[key])
                        .readonly(ed.saving)
                        .aria_label(format!("{label}. {help} {active}")),
                )
                .child(colored_note(color, help))
                .child(colored_note(colors.muted, active.to_owned()))
        };
        let fields = v_flex().gap_3().when_some(ed.repair.as_ref(), |f, repair| {
            f.child(colors.section("Before saving", vec![repair.warning.clone()]))
        });
        let fields = match section {
            Section::Runtime => fields
                .child(colored_note(colors.muted, "Leave a field empty for defaults. Changes require a server restart."))
                .child(field("ui_dir", "UI directory", "Serve only trusted UI files. A folder without index.html can prevent the server from starting.", colors.warning))
                .child(field("project_roots", "Project roots", "One server path per line. Use absolute paths or ~/ for the server home.", colors.muted)),
            Section::Connections => fields
                .child(colored_note(colors.muted, "Leave fields empty for defaults. Host and port apply on server restart. The native window’s embedded server always uses a private local port."))
                .child(field("server_host", "Server host", "Use an IP address or hostname. Binding beyond loopback can expose the server to other machines.", colors.warning))
                .child(field("server_port", "Server port", "Enter 0 to choose an available port, or 1 to 65535.", colors.muted))
                .child(field("client_api_base_url", "Command-line server URL", "Use a trusted HTTP(S) URL for new spark commands. Omit credentials, query and fragment.", colors.muted)),
        };
        let name = section.title().to_lowercase();
        panel = panel.child(ui::scroll_box("server-settings-fields".into(), fields));
        panel
            .child(notice(status))
            .child(
                h_flex()
                    .gap_2()
                    .child(colors.action_button(
                        "server-settings-save".into(),
                        "Save",
                        format!("Save {name}"),
                        can_save,
                        !can_save,
                        cx.listener(move |v, _, _, cx| v.save_server_settings(section, cx)),
                    ))
                    .child(colors.action_button(
                        "server-settings-discard".into(),
                        "Discard",
                        format!("Discard changes to {name}"),
                        false,
                        !can_discard,
                        cx.listener(move |v, _, w, cx| v.discard_server_settings(section, w, cx)),
                    )),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Section::{Connections, Runtime};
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
        let paths = Snapshot::parse(&data, Runtime).unwrap();
        assert_eq!(paths.notes["ui_dir"], "In use (CLI override)\n/active");
        let mut defaults = settings("one");
        for key in ["active_startup", "effective"] {
            defaults["runtime"][key]["ui_dir"] = Value::Null;
            defaults["runtime"][key]["project_roots"] = json!([]);
        }
        let blank = Snapshot::parse(&defaults, Runtime).unwrap();
        assert!(
            blank.notes["ui_dir"].contains("Not configured")
                && blank.notes["project_roots"].contains("Default roots")
        );
        defaults["runtime"]["effective"]["ui_dir"] = json!("/other");
        assert!(Snapshot::parse(&defaults, Runtime).is_none());
        data["runtime"]["stored"]["project_roots"] = json!(["/east\n/west"]);
        assert!(Snapshot::parse(&data, Runtime).is_none());
        data["runtime"]["stored"] = json!({"project_roots":[]});
        assert!(Snapshot::parse(&data, Runtime).is_none());
        let mut data = settings("one");
        data["runtime"]["validation_errors"] = json!(["Invalid path"]);
        assert!(Snapshot::parse(&data, Runtime).is_none());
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
                v.apply_server_settings(Some(&original), w, cx);
                v.overlay = Some(Overlay::ServerSettings(Runtime));
                v.server_panel(Runtime, w, cx);
                let ed = &v.overview.server_editors[&Runtime];
                assert!(!ed.dirty(cx));
                ed.inputs["ui_dir"].update(cx, |s, cx| s.set_value("/saved/", w, cx));
                assert!(ed.dirty(cx));
                ed.inputs["ui_dir"].update(cx, |s, cx| s.set_value("", w, cx));
                ed.inputs["project_roots"].update(cx, |s, cx| s.set_value("/a\n\n/b", w, cx));
                assert!(!v.server_status(ed, cx).1);
                ed.inputs["project_roots"].update(cx, |s, cx| s.set_value("/a\n/café", w, cx));
                let desired = ed.value(cx);
                assert_eq!(
                    desired,
                    json!({"runs_dir":"/legacy","ui_dir":null,"project_roots":["/a","/café"]})
                );
                assert!(v.server_status(ed, cx).1);
                v.leave_overlays(cx);
                v.apply_server_settings(Some(&settings("two")), w, cx);
                let ed = &v.overview.server_editors[&Runtime];
                assert_eq!(ed.value(cx), desired);
                assert!(v.server_status(ed, cx).1);
                assert_eq!(v.server_ready(Runtime).unwrap().revision, "two");
                let mut conflict = settings("three");
                conflict["runtime"]["stored"]["runs_dir"] = json!("/legacy/");
                v.apply_server_settings(Some(&conflict), w, cx);
                let ed = &v.overview.server_editors[&Runtime];
                assert_eq!(ed.value(cx), desired);
                assert!(!v.server_status(ed, cx).1);
                v.apply_server_settings(Some(&original), w, cx);
                let ed = v.overview.server_editors.get_mut(&Runtime).unwrap();
                let rejected = api::HttpError {
                    status: reqwest::StatusCode::BAD_REQUEST,
                    detail: "Rejected root".into(),
                };
                ed.finish(Err(rejected.into()), "one", desired.clone());
                let notice = ed.notice.as_deref().unwrap();
                assert!(notice.starts_with("Not saved.") && !notice.contains("Rejected root"));
                assert!(ed.dirty(cx));
                let conflict = api::HttpError {
                    status: reqwest::StatusCode::CONFLICT,
                    detail: "private settings path".into(),
                };
                ed.finish(Err(conflict.into()), "one", desired.clone());
                assert_eq!(
                    ed.notice.as_deref(),
                    Some("Not saved. Settings changed. Draft kept.")
                );
                assert!(ed.dirty(cx));
                let mut receipt = settings("three");
                receipt["runtime"]["stored"] = desired.clone();
                for (reply, revision) in [(settings("other"), "one"), (receipt.clone(), "three")] {
                    ed.finish(Ok(reply), revision, desired.clone());
                    assert!(ed.dirty(cx) && ed.notice.as_deref().unwrap().contains("unconfirmed"));
                }
                ed.saving = true;
                v.apply_server_settings(Some(&receipt), w, cx);
                let ed = v.overview.server_editors.get_mut(&Runtime).unwrap();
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
                v.overlay = Some(Overlay::ServerSettings(Runtime));
                v.apply_server_settings(Some(&settings("one")), w, cx);
                v.server_panel(Runtime, w, cx);
                let ed = &v.overview.server_editors[&Runtime];
                ed.inputs["ui_dir"].update(cx, |s, cx| s.focus(w, cx));
                let mut changed = settings("two");
                changed["runtime"]["stored"]["ui_dir"] = json!("/new ");
                changed["runtime"]["stored"]["project_roots"] = json!(["/old "]);
                v.apply_server_settings(Some(&changed), w, cx);
                v.server_panel(Runtime, w, cx);
                let ed = &v.overview.server_editors[&Runtime];
                assert!(ed.inputs["ui_dir"].focus_handle(cx).is_focused(w));
                assert_eq!(ed.value(cx)["ui_dir"], "/new ");
                ed.inputs["project_roots"].update(cx, |s, cx| s.set_value("/old \n/a", w, cx));
                assert!(v.server_status(ed, cx).1);
                ed.inputs["project_roots"].update(cx, |s, cx| s.set_value("/old \n/a ", w, cx));
                assert!(!v.server_status(ed, cx).1);
                ed.inputs["project_roots"].update(cx, |s, cx| s.set_value("/old \n", w, cx));
                assert!(ed.dirty(cx) && !v.server_status(ed, cx).1);
                ed.inputs["project_roots"].update(cx, |s, cx| s.set_value("/a\r\n/b", w, cx));
                let draft = ed.value(cx);
                assert_eq!(draft["project_roots"], json!(["/a", "/b"]));
                assert!(v.server_status(ed, cx).1);

                v.disconnected = true;
                v.apply_server_settings(Some(&settings("late")), w, cx);
                assert_eq!(v.overview.server_settings[&Runtime].revision, "two");
                v.save_server_settings(Runtime, cx);
                v.discard_server_settings(Runtime, w, cx);
                let ed = &v.overview.server_editors[&Runtime];
                assert!(!ed.saving && !v.server_status(ed, cx).1);
                assert_eq!(ed.value(cx), draft);
                v.connect(cx);
                assert_eq!(v.server_ready(Runtime).err(), Some("Checking settings…"));
                v.overview.summaries = true;
                v.apply_server_settings(None, w, cx);
                v.discard_server_settings(Runtime, w, cx);
                assert_eq!(v.overview.server_editors[&Runtime].value(cx), draft);
                v.apply_server_settings(Some(&settings("three")), w, cx);
                // Typing the original values back cannot resolve a server conflict.
                let ed = &v.overview.server_editors[&Runtime];
                ed.inputs["project_roots"].update(cx, |s, cx| s.set_value("/old ", w, cx));
                assert!(!ed.dirty(cx));
                let (_, save, discard) = v.server_status(ed, cx);
                assert!(!save && discard);
                v.discard_server_settings(Runtime, w, cx);
                assert!(!v.server_status(&v.overview.server_editors[&Runtime], cx).2);
                assert_eq!(
                    v.overview.server_editors[&Runtime].value(cx),
                    settings("three")["runtime"]["stored"]
                );
            });
        });
    }

    fn connections() -> Value {
        let mut data = settings("one");
        data["connections"] = json!({
            "revision":"one", "scope":"workspace", "validation_errors":[],
            "stored":{"server_host":null, "server_port":8000, "client_api_base_url":null},
            "running_server":{"server_host":"127.0.0.1","server_port":9876,"client_api_base_url":"http://127.0.0.1:9876"},
            "effective":{"server_host":"127.0.0.1","server_port":9876,"client_api_base_url":"https://cli.example"},
            "sources":{"server_host":"built-in default","server_port":"CLI override; retained until restart","client_api_base_url":"environment: SPARK_API_BASE_URL"},
            "client_config_dir":null
        });
        data
    }

    fn damaged(section: Section, stored: Value) -> Value {
        let mut data = connections();
        let v = &mut data[section.key()];
        v["stored"] = stored;
        v["validation_errors"] = json!(["private invalid value"]);
        v["repair_defaults"] = match section {
            Runtime => json!(RuntimeSettings::default()),
            Connections => json!(ConnectionSettings::default()),
        };
        v["effective"] = Value::Null;
        v["sources"] = json!({});
        v["restart_fields"] = json!([]);
        data
    }

    #[test]
    fn repair_requires_invalid_storage_and_complete_defaults() {
        let data = damaged(Connections, json!({"server_port":"private invalid value"}));
        for (key, value) in [
            ("stored", Value::Null),
            ("stored", json!({"server_host":"localhost"})),
            ("stored", json!({"server_host":"bad host"})),
            // A failed CLI override can leave valid stored values and repair_defaults.
            ("stored", connections()["connections"]["stored"].clone()),
            ("repair_defaults", json!({"server_port":null})),
            (
                "repair_defaults",
                connections()["connections"]["stored"].clone(),
            ),
            ("validation_errors", json!([])),
            ("validation_errors", json!([null])),
            ("revision", json!("")),
            ("running_server", json!({})),
            ("effective", json!({})),
        ] {
            let mut partial = data.clone();
            partial["connections"][key] = value;
            assert!(Snapshot::parse(&partial, Connections).is_none(), "{key}");
        }
    }

    #[test]
    fn invalid_stored_fields_can_coexist_with_valid_startup_values() {
        let mut data = connections();
        let runtime = &mut data["runtime"];
        runtime["stored"]["project_roots"] = json!(["/old", "relative"]);
        runtime["validation_errors"] = json!(["Invalid project root"]);
        runtime["repair_defaults"] = json!(RuntimeSettings::default());
        runtime["restart_fields"] = json!(["runs_dir", "ui_dir", "project_roots"]);
        let paths = Snapshot::parse(&data, Runtime).unwrap();
        assert_eq!(paths.stored, settings("one")["runtime"]["stored"]);
        assert!(
            paths
                .repair
                .unwrap()
                .warning
                .contains("invalid project roots")
        );

        let cli = &mut data["connections"];
        cli["stored"]["server_host"] = json!("bad host");
        cli["validation_errors"] = json!(["Invalid host"]);
        cli["repair_defaults"] = json!(ConnectionSettings::default());
        cli["restart_fields"] = json!(["server_host", "server_port"]);
        let repaired = Snapshot::parse(&data, Connections).unwrap();
        assert_eq!(repaired.stored, connections()["connections"]["stored"]);
        assert!(repaired.repair.unwrap().warning.contains("server host"));
    }

    #[test]
    fn replacement_names_unknown_fields_without_showing_raw_values() {
        let data = damaged(
            Connections,
            json!({"server_port":8000,"private_key":"private"}),
        );
        let snap = Snapshot::parse(&data, Connections).unwrap();
        assert_eq!(snap.stored, connections()["connections"]["stored"]);
        let warning = snap.repair.unwrap().warning;
        assert!(warning.contains("unrecognized settings") && !warning.contains("private"));

        let data = damaged(Runtime, json!("private"));
        let snap = Snapshot::parse(&data, Runtime).unwrap();
        assert_eq!(snap.stored, json!(RuntimeSettings::default()));
        let warning = snap.repair.unwrap().warning;
        assert!(warning.contains("UI directory, project roots, legacy runs directory"));
        assert!(!warning.contains("private"));
    }

    #[test]
    fn repair_preserves_server_roots_independently_of_client_platform() {
        let roots = json!([
            "/east",
            "~/west",
            r"C:\Work",
            r"\\server\share",
            "~",
            r"~\trails"
        ]);
        let data = damaged(Runtime, json!({"runs_dir":42, "project_roots":roots}));
        let snap = Snapshot::parse(&data, Runtime).unwrap();
        assert_eq!(snap.stored["project_roots"], roots);
        assert!(!snap.repair.unwrap().warning.contains("project roots"));
        for path in ["bad\npath", r"C:relative"] {
            let data = damaged(Runtime, json!({"runs_dir":42, "project_roots":[path]}));
            assert!(Snapshot::parse(&data, Runtime).is_none());
        }
    }

    #[test]
    fn repair_keeps_valid_siblings_and_explains_legacy_changes() {
        let data = damaged(
            Runtime,
            json!({"runs_dir":"/legacy","ui_dir":"/saved","project_roots":42}),
        );
        let snap = Snapshot::parse(&data, Runtime).unwrap();
        assert_eq!(
            snap.stored,
            json!({"runs_dir":"/legacy","ui_dir":"/saved","project_roots":[]})
        );
        let warning = snap.repair.unwrap().warning;
        assert!(warning.contains("project roots") && warning.contains("unchanged"));
        let data = damaged(
            Runtime,
            json!({"runs_dir":"/legacy","project_roots":["/east","relative",42,"~/west"]}),
        );
        let snap = Snapshot::parse(&data, Runtime).unwrap();
        assert_eq!(snap.stored["project_roots"], json!(["/east", "~/west"]));
        assert!(!snap.repair.unwrap().warning.contains("relative"));

        let data = damaged(Runtime, json!({"runs_dir":42,"project_roots":["/east"]}));
        let snap = Snapshot::parse(&data, Runtime).unwrap();
        assert_eq!(
            snap.stored,
            json!({"runs_dir":null,"ui_dir":null,"project_roots":["/east"]})
        );
        let warning = snap.repair.unwrap().warning;
        assert!(
            warning.contains("clears the legacy runs directory") && !warning.contains("unchanged")
        );

        let data = damaged(
            Connections,
            json!({"server_host":"localhost","server_port":8000,"client_api_base_url":"https://private@cli.example"}),
        );
        let snap = Snapshot::parse(&data, Connections).unwrap();
        assert_eq!(
            snap.stored,
            json!({"server_host":"localhost","server_port":8000,"client_api_base_url":null})
        );
        assert!(snap.notes.is_empty());
        let warning = snap.repair.unwrap().warning;
        assert!(warning.contains("command-line URL") && !warning.contains("private"));
    }

    #[gpui::test]
    fn linked_settings_names_the_server_and_marks_unsaved_drafts(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let window = cx.add_window(|w, cx| {
            let link = serde_json::from_value(json!({
                "environment_id":"west", "label":"Studio", "origin":"https://example.test",
                "created_at":"2026-01-31T09:05:12Z", "link_revision":"one"
            }))
            .unwrap();
            let api = Api::offline().workspace(&link, "db".into()).unwrap();
            let app = cx.new(|cx| Spark::new(api, w, cx));
            app.update(cx, |v, cx| {
                v.live = None;
                v.apply_server_settings(Some(&connections()), w, cx);
                for (section, key, value) in [
                    (Runtime, "ui_dir", "/draft"),
                    (Connections, "server_port", "8080"),
                ] {
                    v.overlay = Some(Overlay::ServerSettings(section));
                    v.server_panel(section, w, cx);
                    v.overview.server_editors[&section].inputs[key]
                        .update(cx, |s, cx| s.set_value(value, w, cx));
                    v.open_settings(w, cx);
                }
            });
            Root::new(app, w, cx)
        });
        let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
        cx.simulate_accessibility_activation();
        cx.run_until_parked();
        let tree = cx.update(|w, _| w.debug_a11y_tree_json().unwrap());
        for label in [
            "Server · Studio",
            "Return to the home workspace",
            "Settings · Unsaved",
            "Runtime paths · Unsaved",
            "Connections · Unsaved",
        ] {
            assert!(tree.contains(label), "{label}");
        }
        assert!(!tree.contains("Reset layout"));
    }

    #[gpui::test]
    fn legacy_reset_is_accessible_before_review_and_save(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let mut app = None;
        let window = cx.add_window(|w, cx| {
            let view = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            view.update(cx, |v, cx| {
                v.live = None;
                v.overlay = Some(Overlay::ServerSettings(Runtime));
                let data = damaged(Runtime, json!({"runs_dir":42}));
                v.apply_server_settings(Some(&data), w, cx);
            });
            app = Some(view.clone());
            Root::new(view, w, cx)
        });
        let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
        cx.simulate_accessibility_activation();
        let check = |cx: &mut gpui::VisualTestContext, action: &str| {
            cx.run_until_parked();
            let tree = cx.update(|w, _| w.debug_a11y_tree_json().unwrap());
            assert!(tree.contains(action));
            assert!(tree.contains("clears the legacy runs directory"));
            assert!(!tree.contains("private invalid value"));
        };
        let app = app.unwrap();
        check(&mut cx, "Review repair");
        cx.update(|w, cx| app.update(cx, |v, cx| v.review_repair(Runtime, w, cx)));
        check(&mut cx, "Save runtime paths");
        app.update(&mut cx, |v, cx| v.leave_overlays(cx));
        cx.run_until_parked();
        app.update(&mut cx, |v, cx| {
            v.overlay = Some(Overlay::ServerSettings(Runtime));
            cx.notify();
        });
        check(&mut cx, "Save runtime paths");
    }

    #[gpui::test]
    fn review_is_explicit_and_bound_to_the_damaged_revision(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let view = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            view.update(cx, |v, cx| {
                let mut data = damaged(Connections, json!({"server_port":"wrong"}));
                v.overlay = Some(Overlay::ServerSettings(Connections));
                v.apply_server_settings(Some(&connections()), w, cx);
                v.server_panel(Connections, w, cx);
                v.apply_server_settings(Some(&data), w, cx);
                v.server_panel(Connections, w, cx);
                assert!(!v.overview.server_editors.contains_key(&Connections));
                v.review_repair(Connections, w, cx);
                v.server_panel(Connections, w, cx);
                let ed = &v.overview.server_editors[&Connections];
                assert!(ed.dirty(cx) && !ed.saving && v.server_status(ed, cx).1);
                v.discard_server_settings(Connections, w, cx);
                assert!(!v.overview.server_editors.contains_key(&Connections));
                v.review_repair(Connections, w, cx);
                let ed = &v.overview.server_editors[&Connections];
                ed.inputs["server_port"].update(cx, |s, cx| s.set_value("08000", w, cx));
                let desired = ed.value(cx);
                assert_eq!(desired["server_port"], 8000);
                v.leave_overlays(cx);
                v.apply_server_settings(None, w, cx);
                v.overlay = Some(Overlay::ServerSettings(Connections));
                v.server_panel(Connections, w, cx);
                assert!(
                    !v.server_status(&v.overview.server_editors[&Connections], cx)
                        .1
                );
                data["connections"]["revision"] = json!("two");
                data["connections"]["stored"]["server_port"] = json!("changed");
                v.apply_server_settings(Some(&data), w, cx);
                v.save_server_settings(Connections, cx);
                let ed = &v.overview.server_editors[&Connections];
                assert!(!ed.saving && !v.server_status(ed, cx).1);
                assert_eq!(ed.value(cx), desired);
                assert!(!v.server_status(ed, cx).0.contains("Not saved"));

                // A concurrent repair to the initial defaults must not rebase our edits.
                let mut valid = connections();
                valid["connections"]["revision"] = json!("three");
                valid["connections"]["stored"] = json!(ConnectionSettings::default());
                v.apply_server_settings(Some(&valid), w, cx);
                let ed = &v.overview.server_editors[&Connections];
                assert_eq!(ed.value(cx), desired);
                assert!(!v.server_status(ed, cx).1);
                v.discard_server_settings(Connections, w, cx);
                assert!(!v.overview.server_editors[&Connections].dirty(cx));

                // A lost Save reply can be reconciled even for an unedited repair.
                for port in ["", "8000"] {
                    v.apply_server_settings(Some(&data), w, cx);
                    v.review_repair(Connections, w, cx);
                    let ed = v.overview.server_editors.get_mut(&Connections).unwrap();
                    ed.inputs["server_port"].update(cx, |s, cx| s.set_value(port, w, cx));
                    let draft = ed.value(cx);
                    ed.finish(Err(anyhow::anyhow!("disconnected")), "two", draft.clone());
                    valid["connections"]["revision"] = json!("four");
                    valid["connections"]["stored"] = draft;
                    v.apply_server_settings(Some(&valid), w, cx);
                    let ed = &v.overview.server_editors[&Connections];
                    assert!(!ed.dirty(cx));
                    assert_eq!(
                        v.server_status(ed, cx),
                        ("No unsaved changes.", false, false)
                    );
                }
                let ed = &v.overview.server_editors[&Connections];
                ed.inputs["server_port"].update(cx, |s, cx| s.set_value("08000", w, cx));
                assert!(!ed.dirty(cx));
            });
        });
    }

    #[test]
    fn connections_distinguish_the_cli_target_and_refuse_unverified_settings() {
        let data = connections();
        let view = Snapshot::parse(&data, Connections).unwrap();
        assert_eq!(view.notes["server_port"], "In use (CLI override)\n9876");
        assert_eq!(
            view.notes["client_api_base_url"],
            "In use (environment: SPARK_API_BASE_URL)\nhttps://cli.example"
        );
        for (key, value) in [
            ("stored", json!({"server_host":null})),
            ("sources", json!({})),
            (
                "running_server",
                json!({"server_host":"127.0.0.1","server_port":8000}),
            ),
            ("validation_errors", json!(["invalid"])),
        ] {
            let mut broken = data.clone();
            broken["connections"][key] = value;
            assert!(Snapshot::parse(&broken, Connections).is_none());
            assert!(Snapshot::parse(&broken, Runtime).is_some());
        }
    }

    #[gpui::test]
    fn connection_edits_are_validated_and_isolated_from_runtime_paths(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let view = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            view.update(cx, |v, cx| {
                let mut data = connections();
                v.apply_server_settings(Some(&data), w, cx);
                v.overlay = Some(Overlay::ServerSettings(Runtime));
                v.server_panel(Runtime, w, cx);
                v.overview.server_editors[&Runtime].inputs["ui_dir"]
                    .update(cx, |s, cx| s.set_value("/draft", w, cx));
                v.overlay = Some(Overlay::ServerSettings(Connections));
                v.server_panel(Connections, w, cx);
                let ed = &v.overview.server_editors[&Connections];
                assert!(!ed.dirty(cx));
                let set = |key: &str, value: &str, w: &mut Window, cx: &mut App| {
                    ed.inputs[key].update(cx, |s, cx| s.set_value(value.to_owned(), w, cx));
                };
                for (key, bad) in [
                    ("server_host", "invalid host"),
                    ("server_port", "-1"),
                    ("server_port", "65536"),
                    ("server_port", "1.2"),
                    ("client_api_base_url", "https://user@cli.example"),
                    ("client_api_base_url", "file:///path"),
                    ("client_api_base_url", "https://cli.example?q"),
                    ("client_api_base_url", "https://cli.example\n"),
                ] {
                    set(key, bad, w, cx);
                    assert!(ed.dirty(cx) && !v.server_status(ed, cx).1, "{bad}");
                    let message = v.server_status(ed, cx).0;
                    let field = match key {
                        "server_host" => "Server host",
                        "server_port" => "port",
                        _ => "command-line URL",
                    };
                    assert!(message.contains(field), "{message}");
                    set(key, "", w, cx);
                }
                assert_eq!(ed.value(cx), json!(ConnectionSettings::default()));
                set("server_host", "::1", w, cx);
                set("server_port", "0", w, cx);
                set("client_api_base_url", "https://cli.example/api", w, cx);
                let draft = ed.value(cx);
                assert_eq!(
                    draft,
                    json!({
                        "server_host":"::1", "server_port":0,
                        "client_api_base_url":"https://cli.example/api"
                    })
                );
                assert!(v.server_status(ed, cx).1);
                data["connections"]["revision"] = json!("two");
                v.apply_server_settings(Some(&data), w, cx);
                assert!(
                    v.server_status(&v.overview.server_editors[&Connections], cx)
                        .1
                );
                data["connections"]["stored"]["server_port"] = json!(65535);
                data["connections"]["revision"] = json!("three");
                v.apply_server_settings(Some(&data), w, cx);
                let ed = &v.overview.server_editors[&Connections];
                assert_eq!(ed.value(cx), draft);
                let (_, save, discard) = v.server_status(ed, cx);
                assert!(!save && discard);
                v.discard_server_settings(Connections, w, cx);
                assert_eq!(
                    v.overview.server_editors[&Connections].value(cx),
                    data["connections"]["stored"]
                );
                assert_eq!(
                    v.overview.server_editors[&Runtime].value(cx)["ui_dir"],
                    "/draft"
                );
            });
        });
    }
}
