//! Local inventory shared by Overview and the trigger inspector.
use super::*;
use schedule::Source;
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

#[derive(Default)]
pub(super) struct Triggers {
    pub generation: u64,
    pub selected: Option<(String, String)>,
    pub items: Vec<Trigger>,
    pub invalid: Vec<Invalid>,
    read: Option<Task<()>>,
    issue_read: Option<Task<()>>,
    error: Option<&'static str>,
    issue_error: bool,
}

#[derive(Deserialize)]
pub(super) struct Invalid {
    pub project_path: String,
    pub trigger_id: Option<String>,
    pub error: Option<String>,
}

pub(super) struct Trigger {
    pub key: (String, String),
    pub title: String,
    pub enabled: bool,
    pub protected: bool,
    pub source: String,
    pub problem: Option<&'static str>,
    pub last: Option<jiff::Timestamp>,
    pub next: Option<jiff::Timestamp>,
    pub result: Option<&'static str>,
    pub history: Vec<(jiff::Timestamp, &'static str)>,
    pub diagnostics: Vec<String>,
    pub destination: Option<String>,
    pub definition: Option<schedule::Definition>,
}

pub(super) fn utc(text: &str) -> Result<String> {
    let t = OffsetDateTime::parse(text, &Rfc3339)?.to_offset(UtcOffset::UTC);
    let (h, m, s) = t.time().as_hms();
    Ok(format!("{} {h:02}:{m:02}:{s:02} UTC", t.date()))
}

fn outcome(result: &str) -> &'static str {
    match result {
        "success" => "Success",
        "failed" | "failure" => "Failed",
        _ => "Unknown",
    }
}

// Keep summaries safe for Overview and the list. Poll URLs, headers, actions, raw errors
// (including TOML source lines) and history messages can all contain secrets.
pub(super) fn source_summary(kind: Source, s: &Value) -> Result<String> {
    Ok(match (kind, s["kind"].as_str()) {
        (Source::Schedule, Some("once")) => {
            format!("Once · {}", utc(s["run_at"].as_str().unwrap_or_default())?)
        }
        (Source::Schedule, Some("weekly")) => {
            let days: Vec<String> = serde_json::from_value(s["weekdays"].clone())?;
            ensure!(
                !days.is_empty()
                    && days.iter().all(|d| matches!(
                        d.as_str(),
                        "mon" | "tue" | "wed" | "thu" | "fri" | "sat" | "sun"
                    ))
            );
            let hour = s["hour"].as_u64().unwrap_or(24);
            let minute = s["minute"].as_u64().unwrap_or(60);
            let zone = s["timezone"].as_str().unwrap_or("UTC");
            ensure!(
                hour < 24
                    && minute < 60
                    && !zone.is_empty()
                    && zone
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_-/+".contains(&b))
            );
            format!(
                "Weekly · {} · {hour:02}:{minute:02} {zone}",
                days.join(", ")
            )
        }
        (Source::Schedule, Some("interval")) | (Source::Poll, _) => {
            let seconds = s["interval_seconds"].as_i64().unwrap_or_default();
            ensure!(seconds > 0);
            let (unit, _, label) = schedule::interval_unit(seconds);
            let prefix = if kind == Source::Poll {
                "Poll every"
            } else {
                "Every"
            };
            format!("{prefix} {} {label}", seconds / unit)
        }
        (Source::BoardReply, _) => match s["topic_id"].as_u64() {
            Some(id) => format!("Board topic #{id}"),
            None => "Board topic".into(),
        },
        (Source::Webhook, _) => "Webhook".into(),
        (Source::FlowEvent, _) => "Flow event (retired)".into(),
        _ => anyhow::bail!("Unknown trigger source"),
    })
}

fn timestamp(text: &str) -> Result<jiff::Timestamp> {
    let stamp = OffsetDateTime::parse(text, &Rfc3339)?;
    Ok(jiff::Timestamp::from_nanosecond(
        stamp.unix_timestamp_nanos(),
    )?)
}

pub(super) fn inventory(data: Value) -> Result<Vec<Trigger>> {
    #[derive(Deserialize)]
    struct Row {
        project_path: String,
        id: String,
        name: String,
        revision: String,
        enabled: bool,
        protected: bool,
        source_type: Source,
        source: Value,
        action: Action,
        state: State,
    }
    #[derive(Deserialize)]
    struct Action {
        mode: String,
        flow_name: Option<String>,
        mission_id: Option<String>,
        role: Option<String>,
        conversation_id: Option<String>,
        message: Option<String>,
    }
    #[derive(Deserialize)]
    struct State {
        activation_error: Option<String>,
        last_error: Option<String>,
        last_result: Option<String>,
        last_fired_at: Option<String>,
        next_run_at: Option<String>,
        recent_history: Vec<Entry>,
    }
    #[derive(Deserialize)]
    struct Entry {
        timestamp: String,
        status: String,
        message: Option<String>,
    }

    let mut keys = std::collections::HashSet::new();
    let mut items = Vec::new();
    for t in serde_json::from_value::<Vec<Row>>(data)? {
        let key = (t.project_path, t.id);
        ensure!(!key.0.is_empty() && !key.1.is_empty() && keys.insert(key.clone()));
        let retired = t.source_type == Source::FlowEvent;
        let chat = t.action.mode == "conversation";
        let result = t.state.last_result.as_deref().map(outcome);
        let problem = if retired {
            Some("Retired source")
        } else if !chat {
            Some("Needs rebinding")
        } else if t
            .state
            .activation_error
            .as_ref()
            .is_some_and(|e| !e.is_empty())
        {
            Some("Not running")
        } else if t.enabled && result == Some("Failed") {
            Some("Last firing failed")
        } else {
            None
        };
        let legacy = match t.action.mode.as_str() {
            "mission" => Some(t.action.mission_id.unwrap_or_else(|| "mission".into())),
            "role" => Some(t.action.role.unwrap_or_else(|| "role".into())),
            "static" => Some(t.action.flow_name.unwrap_or_else(|| "flow".into())),
            _ => None,
        };
        let mut diagnostics = Vec::new();
        if let Some(error) = t.state.activation_error.filter(|s| !s.is_empty()) {
            diagnostics.push(format!("Activation · {error}"));
        }
        if let Some(error) = t.state.last_error.filter(|s| !s.is_empty()) {
            diagnostics.push(format!("Last error · {error}"));
        }
        for entry in t.state.recent_history.iter().take(5) {
            if let Some(msg) = entry.message.as_ref().filter(|s| !s.is_empty()) {
                diagnostics.push(format!(
                    "{} · {} · {msg}",
                    utc(&entry.timestamp)?,
                    outcome(&entry.status)
                ));
            }
        }
        let summary = source_summary(t.source_type, &t.source)?;
        let definition = (!t.revision.is_empty()
            && api::valid_segment(&key.1)
            && (chat || legacy.is_some() || retired)
            && !(t.protected && (retired || !chat))
            && (t.source_type != Source::BoardReply
                || t.source["topic_id"]
                    .as_u64()
                    .is_some_and(schedule::valid_topic)))
        .then(|| schedule::Definition {
            source_type: t.source_type,
            legacy,
            revision: t.revision,
            protected: t.protected,
            name: t.name.clone(),
            enabled: t.enabled,
            source: t.source,
            chat: t.action.conversation_id.clone().filter(|_| chat),
            reminder: t.action.message.filter(|_| chat),
        });
        items.push(Trigger {
            definition,
            diagnostics,
            key,
            title: t.name,
            enabled: t.enabled,
            protected: t.protected,
            source: summary,
            problem,
            last: t
                .state
                .last_fired_at
                .as_deref()
                .map(timestamp)
                .transpose()?,
            next: t.state.next_run_at.as_deref().map(timestamp).transpose()?,
            result,
            history: t
                .state
                .recent_history
                .iter()
                .take(5)
                .map(|h| Ok((timestamp(&h.timestamp)?, outcome(&h.status))))
                .collect::<Result<_>>()?,
            destination: t
                .action
                .conversation_id
                .filter(|id| chat && !retired && !id.is_empty()),
        });
    }
    Ok(items)
}

impl Triggers {
    pub fn current(&self) -> Option<&Trigger> {
        let key = self.selected.as_ref()?;
        self.items.iter().find(|t| &t.key == key)
    }

    pub fn reset_reads(&mut self) {
        self.generation += 1;
        self.read = None;
        self.issue_read = None;
        self.error = Some("Checking triggers…");
        self.issue_error = false;
    }

    pub fn apply(&mut self, data: Result<Value>) {
        // A snapshot also arrives when switching chats. Individual saves
        // compare their registration, destination and actual trigger definition.
        self.read = None;
        match data.and_then(inventory) {
            Ok(items) => {
                self.items = items;
                self.error = None;
            }
            Err(_) => {
                self.error = Some(
                    "Could not check triggers. Shown data may be out of date. Refresh to retry.",
                )
            }
        }
    }

    pub fn status(&self) -> Option<&'static str> {
        if self.read.is_some() || self.issue_read.is_some() {
            Some("Checking triggers…")
        } else if self.issue_error && self.error.is_some() {
            Some("Could not check triggers or definition issues. Refresh to retry.")
        } else if self.issue_error {
            Some("Could not check invalid trigger definitions. Refresh to retry.")
        } else {
            self.error
        }
    }
}

impl Spark {
    pub(super) fn triggers_status(&self) -> Option<&'static str> {
        if self.disconnected {
            Some("Disconnected. Refresh to reconnect. Shown triggers may be out of date.")
        } else if self.project_error.is_some() {
            Some("Could not check projects. Refresh to retry.")
        } else if !self.overview.summaries || self.projects_busy() {
            Some("Checking projects and chats…")
        } else {
            self.triggers.status()
        }
    }

    pub(super) fn refresh_triggers(&mut self, cx: &mut Context<Self>) {
        self.schedule.reset_topic();
        if self.disconnected {
            self.connect(cx);
            return;
        }
        if self.project_error.is_some() {
            self.load_projects(cx);
        }
        // Private bindings can change without bumping the definition revision.
        // Replace both tasks on each update, including while a refresh is pending.
        let request = self.api.triggers();
        self.triggers.read = Some(cx.spawn(async move |this, cx| {
            let data = api::json(request).await;
            let _ = this.update(cx, |v, cx| {
                v.triggers.apply(data);
                cx.notify();
            });
        }));
        self.check_definitions(cx);
    }

    pub(super) fn check_definitions(&mut self, cx: &mut Context<Self>) {
        let request = self.api.trigger_issues();
        self.triggers.issue_read = Some(cx.spawn(async move |this, cx| {
            let data = api::json(request).await.and_then(|data| {
                let invalid: Vec<Invalid> = serde_json::from_value(data)?;
                ensure!(invalid.iter().all(|i| !i.project_path.is_empty()));
                Ok(invalid)
            });
            let _ = this.update(cx, |v, cx| {
                v.triggers.issue_read = None;
                v.triggers.issue_error = data.is_err();
                if let Ok(invalid) = data {
                    v.triggers.invalid = invalid;
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn open_triggers(
        &mut self,
        key: Option<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.suspended {
            return;
        }
        self.leave_overlays(cx);
        self.page = BasePage::Triggers;
        self.sidebar.open = key.is_none() && narrow_window(window);
        self.triggers.selected = key;
        self.sync_visible_feeds(cx);
        self.picker_focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn close_triggers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.schedule.leave(cx);
        if self.page == BasePage::Triggers {
            self.page = BasePage::Overview;
        }
        self.return_from_panel(window, cx);
    }

    pub(super) fn trigger_chat(&self, t: &Trigger) -> Option<&str> {
        let (id, chat) = self.chats.get_key_value(t.destination.as_ref()?)?;
        (chat.project_path == t.key.0
            && self
                .projects
                .iter()
                .any(|p| p.project_path == t.key.0 && p.folder_exists))
        .then_some(id.as_str())
    }

    pub(super) fn open_trigger_chat(
        &mut self,
        key: (String, String),
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.panel_is(Panel::Triggers)
            && self.triggers_status().is_none()
            && let Some(t) = self.triggers.current()
            && t.key == key
            && self.trigger_chat(t) == Some(id.as_str())
        {
            self.sidebar.reveal(&key.0);
            self.select(id, window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(path: &str, id: &str) -> Value {
        json!({"id":"daily","project_path":path,"name":"Trail check","revision":"1",
            "enabled":false,"protected":false,"action":{"mode":"conversation","conversation_id":id,"message":"private"},
            "source_type":"schedule","source":{"kind":"once","run_at":"2046-06-01T09:15:00-06:00"},
            "state":{"last_result":"failure","last_error":"private",
                "recent_history":[{"timestamp":"2026-01-01T00:00:00Z","status":"failed","message":"private"}]}})
    }

    #[gpui::test]
    fn trigger_list_shares_the_inspector_and_editor_until_drawer_width(
        cx: &mut gpui::TestAppContext,
    ) {
        use schedule::Action;
        cx.update(gpui_component::init);
        let cx = cx.add_empty_window();
        let key = ("/Atlas".to_owned(), "daily".to_owned());
        let app = cx.update(|w, cx| {
            let app = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            app.update(cx, |v, cx| {
                v.live = None;
                v.overview.summaries = true;
                v.projects.push(Project {
                    project_path: "/Atlas".into(),
                    folder_exists: true,
                    ..Default::default()
                });
                let mut system = row("/Atlas", "east");
                system["protected"] = json!(true);
                system["id"] = json!("system");
                v.triggers.apply(Ok(json!([row("/Atlas", "east"), system])));
                v.triggers.invalid.push(Invalid {
                    project_path: "/Atlas".into(),
                    trigger_id: Some("broken".into()),
                    error: Some("private file".into()),
                });
                v.open_triggers(Some(key.clone()), w, cx);
            });
            w.replace_root(cx, |w, cx| Root::new(app.clone(), w, cx));
            app
        });
        cx.simulate_accessibility_activation();
        cx.simulate_resize(size(px(1024.), px(700.)));
        for label in ["Recent history", "Time (HH:MM UTC)"] {
            cx.run_until_parked();
            let tree = cx.update(|w, _| w.debug_a11y_tree_json().unwrap());
            for expected in [
                label,
                "Inspect trigger Trail check · Custom",
                "Inspect trigger Trail check · System",
                "broken in /Atlas",
                "New trigger",
            ] {
                assert!(tree.contains(expected), "{expected}");
            }
            assert!(!tree.contains("private file"));
            if label == "Recent history" {
                app.update_in(cx, |v, w, cx| {
                    v.schedule_action(v.schedule.epoch, Action::Edit, w, cx)
                });
            }
        }
        cx.simulate_resize(size(px(720.), px(700.)));
        cx.run_until_parked();
        cx.simulate_keystrokes("escape escape");
        app.update_in(cx, |v, w, cx| {
            assert!(v.sidebar.open);
            v.open_triggers(Some(key), w, cx);
            assert!(!v.sidebar.open);
            v.toggle_sidebar(w, cx);
            assert!(v.sidebar.open);
            v.schedule_action(v.schedule.epoch, Action::New(Source::Schedule), w, cx);
            assert!(!v.sidebar.open);
            assert_eq!(v.schedule.page, schedule::Page::Projects);
        });
        cx.simulate_keystrokes("escape");
        app.read_with(cx, |v, _| assert!(v.sidebar.open));
    }

    #[test]
    fn safe_details_and_problem_precedence() {
        let mut data = row("/Atlas", "east");
        let read = |v: &Value| inventory(json!([v])).unwrap().pop().unwrap();
        let t = read(&data);
        assert_eq!(t.source, "Once · 2046-06-01 15:15:00 UTC");
        assert_eq!(
            t.history,
            [("2026-01-01T00:00:00Z".parse().unwrap(), "Failed")]
        );
        assert!(t.problem.is_none());
        assert_eq!(
            t.diagnostics,
            [
                "Last error · private",
                "2026-01-01 00:00:00 UTC · Failed · private"
            ]
        );
        data["enabled"] = json!(true);
        assert_eq!(read(&data).problem, Some("Last firing failed"));
        data["source_type"] = json!("poll");
        data["source"] = json!({"url":"https://private.invalid","headers":{"authorization":"private"},"interval_seconds":300});
        assert_eq!(read(&data).source, "Poll every 5 min");
        data["source_type"] = json!("webhook");
        data["source"] = json!({"webhook_key":"private"});
        data["state"]["last_result"] = json!("private");
        assert_eq!(read(&data).source, "Webhook");
        assert_eq!(read(&data).result, Some("Unknown"));
        data["action"]["mode"] = json!("role");
        assert_eq!(read(&data).problem, Some("Needs rebinding"));
        assert!(read(&data).destination.is_none());
        data["action"]["mode"] = json!("conversation");
        data["source_type"] = json!("flow_event");
        assert_eq!(read(&data).problem, Some("Retired source"));
        data["state"]["activation_error"] = json!("private");
        assert_eq!(read(&data).problem, Some("Retired source"));
        assert!(read(&data).diagnostics[0].contains("Activation · private"));
        assert!(read(&data).destination.is_none());
    }

    #[test]
    fn failed_refresh_keeps_warning_and_never_substitutes_another_project() {
        let mut east = row("/East", "a");
        east["state"]["activation_error"] = json!("private");
        let west = row("/West", "b");
        let mut triggers = Triggers {
            selected: Some(("/East".into(), "daily".into())),
            ..Default::default()
        };
        triggers.apply(Ok(json!([west, east])));
        assert_eq!(
            triggers.current().unwrap().destination.as_deref(),
            Some("a")
        );
        triggers.apply(Ok(json!([east, east])));
        assert!(triggers.status().is_some());
        assert_eq!(triggers.current().unwrap().problem, Some("Not running"));
        triggers.apply(Ok(json!([west])));
        assert!(triggers.status().is_none() && triggers.current().is_none());
    }

    #[gpui::test]
    fn live_target_changes_at_same_revision_invalidate_old_open_actions(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|window, cx| {
            let spark = cx.new(|cx| Spark::new(Api::offline(), window, cx));
            spark.update(cx, |v, cx| {
                v.live = None;
                v.overview.summaries = true;
                v.projects.push(Project {
                    project_path: "/East".into(),
                    folder_exists: true,
                    ..Default::default()
                });
                for (id, path) in [("a", "/East"), ("b", "/West"), ("c", "/East")] {
                    v.chats.insert(
                        id.into(),
                        Chat {
                            project_path: path.into(),
                            ..Default::default()
                        },
                    );
                }
                let key = ("/East".into(), "daily".into());
                v.triggers.apply(Ok(json!([row("/East", "a")])));
                v.open_triggers(Some(key.clone()), window, cx);
                v.triggers.apply(Ok(json!([row("/East", "b")])));
                assert!(v.trigger_chat(v.triggers.current().unwrap()).is_none());
                v.open_trigger_chat(key.clone(), "b".into(), window, cx);
                v.triggers.apply(Ok(json!([row("/East", "c")])));
                v.open_trigger_chat(key.clone(), "a".into(), window, cx);
                v.triggers.issue_error = true;
                v.open_trigger_chat(key.clone(), "c".into(), window, cx);
                assert!(v.panel_is(Panel::Triggers) && v.active.is_none());
                v.triggers.issue_error = false;
                v.open_trigger_chat(key, "c".into(), window, cx);
                assert_eq!(v.active.as_deref(), Some("c"));
                assert!(!v.panel_is(Panel::Triggers) && !v.send_pending("chat"));
                v.live = None;
                v.receive(json!({"type":"trigger.upsert","payload":{}}), window, cx)
                    .unwrap();
                assert!(v.triggers.read.is_some() && v.triggers.issue_read.is_some());
            });
        });
    }
}
