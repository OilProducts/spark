//! Local chat schedules. Private bindings and activation aren't versioned by the definition.
use super::*;
use reqwest::Method;

const DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
const CHANGED: &str =
    "Schedule changed. Your draft is kept. Discard it to load the current schedule.";
pub(super) const CHECK_FAILED: &str =
    "Nothing sent. Refresh and review the schedule and destination.";
const UNCERTAIN: &str = "Creation not confirmed. Check the list before discarding this draft. Creating again could duplicate it.";

#[derive(Clone, PartialEq)]
pub(super) struct Definition {
    pub name: String,
    pub revision: String,
    pub protected: bool,
    pub source: Value,
    pub enabled: bool,
    pub chat: Option<String>,
    pub reminder: Option<String>,
}

impl Definition {
    fn body(&self, path: &str, original: Option<&Self>) -> Result<Value, &'static str> {
        let Some(old) = original else {
            return Ok(
                json!({"project_path":path,"source_type":"schedule","source":self.source,
                "name":self.name,"enabled":self.enabled,"action":{"mode":"conversation",
                "conversation_id":self.chat,"message":self.reminder}}),
            );
        };
        let mut body = json!({"expected_revision":old.revision});
        if self.name != old.name {
            body["name"] = json!(self.name);
        }
        let rebound = self.chat != old.chat || self.reminder != old.reminder;
        let timing = self.source != old.source;
        if old.protected && (rebound || timing) {
            return Err("System schedules only allow name and activation changes.");
        }
        if self.chat != old.chat {
            body["action"]["conversation_id"] = json!(self.chat);
        }
        if self.reminder != old.reminder {
            body["action"]["message"] = json!(self.reminder);
        }
        if timing {
            body["source"] = self.source.clone();
        }
        // Rebinding or changing timing disarms a schedule until explicitly reactivated.
        if self.enabled != old.enabled || (self.enabled && (timing || rebound)) {
            body["enabled"] = json!(self.enabled);
        }
        if body.as_object().unwrap().len() == 1 {
            return Err("No changes to save.");
        }
        Ok(body)
    }
}

#[derive(Default, Copy, Clone, PartialEq, Eq)]
pub(super) enum Page {
    #[default]
    Inspector,
    Projects,
    Form,
    Chats,
    Confirm,
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub(super) enum Kind {
    Once,
    Interval,
    Weekly,
}

#[derive(Clone)]
pub(super) enum Action {
    New,
    Edit,
    Project(String),
    ChooseChat,
    Chat(Option<String>),
    Kind(Kind),
    Day(usize),
    Toggle,
    Save,
    Discard,
    Delete,
    Confirm,
    Back,
}

type Key = (String, String, Option<String>); // path, registration, trigger ID (None for new)

#[derive(Default)]
pub(super) struct Schedule {
    pub page: Page,
    pub epoch: u64,
    pub busy: bool,
    pub notice: Option<&'static str>,
    pub editor: Option<Editor>,
    drafts: HashMap<Key, Editor>,
}

pub(super) struct Editor {
    pub path: String,
    pub id: Option<String>,
    pub original_name: String,
    pub protected: bool,
    pub summary: String,
    pub chat: Option<String>,
    pub enabled: bool,
    pub kind: Kind,
    pub days: [bool; 7],
    pub name: Entity<InputState>,
    pub once: Entity<InputState>,
    pub seconds: Entity<InputState>,
    pub clock: Entity<InputState>,
    pub zone: Entity<InputState>,
    pub reminder: Entity<TextareaState>,
    registered: String,
    original: Option<Definition>,
    uncertain: bool,
}

impl Editor {
    fn key(&self) -> Key {
        (self.path.clone(), self.registered.clone(), self.id.clone())
    }

    fn new(
        key: Key,
        trigger: Option<&triggers::Trigger>,
        w: &mut Window,
        cx: &mut Context<Spark>,
    ) -> Self {
        let original = trigger.and_then(|t| t.schedule.clone());
        let source = original.as_ref().map_or(&Value::Null, |d| &d.source);
        let kind = match source["kind"].as_str() {
            Some("weekly") => Kind::Weekly,
            Some("interval") => Kind::Interval,
            _ => Kind::Once,
        };
        let original_name = original
            .as_ref()
            .map(|d| d.name.clone())
            .unwrap_or_default();
        let mut input = |value: &str| {
            cx.new(|cx| {
                let mut s = InputState::new(w, cx);
                s.set_value(value.to_owned(), w, cx);
                s
            })
        };
        Self {
            path: key.0,
            registered: key.1,
            id: key.2,
            uncertain: false,
            name: input(&original_name),
            original_name,
            kind,
            protected: original.as_ref().is_some_and(|d| d.protected),
            summary: trigger.map(|t| t.source.clone()).unwrap_or_default(),
            chat: original.as_ref().and_then(|d| d.chat.clone()),
            enabled: original.as_ref().is_some_and(|d| d.enabled),
            days: DAYS.map(|day| {
                source["weekdays"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|d| d == day))
            }),
            once: input(source["run_at"].as_str().unwrap_or_default()),
            seconds: input(
                &source["interval_seconds"]
                    .as_i64()
                    .unwrap_or(3600)
                    .to_string(),
            ),
            clock: input(&format!(
                "{:02}:{:02}",
                source["hour"].as_u64().unwrap_or(9),
                source["minute"].as_u64().unwrap_or(0)
            )),
            zone: input(source["timezone"].as_str().unwrap_or("UTC")),
            reminder: cx.new(|cx| {
                let mut s = TextareaState::new(w, cx)
                    .auto_grow(2, 4)
                    .submit_on_enter(false);
                if let Some(note) = original.as_ref().and_then(|d| d.reminder.clone()) {
                    s.set_value(note, w, cx);
                }
                s
            }),
            original,
        }
    }

    fn values(&self, cx: &App) -> Result<Definition, &'static str> {
        let text = |input: &Entity<InputState>| input.read(cx).value().trim().to_owned();
        let name = text(&self.name);
        if name.is_empty() {
            return Err("Enter a schedule name.");
        }
        let old = self.original.as_ref();
        if let Some(original) = old.filter(|d| d.protected) {
            return Ok(Definition {
                name,
                enabled: self.enabled,
                ..original.clone()
            });
        }
        let source = match self.kind {
            Kind::Once => json!({"kind":"once","run_at":text(&self.once)}),
            Kind::Interval => {
                let seconds = text(&self.seconds)
                    .parse::<i64>()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or("Enter a positive interval in whole seconds.")?;
                json!({"kind":"interval","interval_seconds":seconds})
            }
            Kind::Weekly => {
                let time = text(&self.clock);
                let invalid = "Enter a 24-hour time as HH:MM.";
                let (h, m) = time
                    .split_once(':')
                    .filter(|(h, m)| {
                        h.len() == 2
                            && m.len() == 2
                            && h.bytes().chain(m.bytes()).all(|b| b.is_ascii_digit())
                    })
                    .ok_or(invalid)?;
                let days: Vec<_> = DAYS
                    .into_iter()
                    .enumerate()
                    .filter_map(|(i, day)| self.days[i].then_some(day))
                    .collect();
                if days.is_empty() {
                    return Err("Choose at least one weekday.");
                }
                let mut value = json!({"kind":"weekly","weekdays":days,"hour":h.parse::<u8>().unwrap(),"minute":m.parse::<u8>().unwrap()});
                // The server canonicalizes weekdays Mon–Sun. Leave implicit UTC implicit.
                let zone = text(&self.zone);
                if !zone.is_empty()
                    && (zone != "UTC" || old.is_none_or(|d| d.source.get("timezone").is_some()))
                {
                    value["timezone"] = zone.into();
                }
                value
            }
        };
        triggers::source_summary("schedule", &source).map_err(
            |_| "Check the date, time and zone. Once needs a timestamp with Z or an offset.",
        )?;
        let note = self.reminder.read(cx).value().trim().to_owned();
        Ok(Definition {
            name,
            source,
            reminder: (!note.is_empty()).then_some(note),
            chat: self.chat.clone(),
            enabled: self.enabled,
            protected: false,
            revision: old.map(|d| d.revision.clone()).unwrap_or_default(),
        })
    }
}

impl Schedule {
    pub fn leave(&mut self, cx: &App) {
        if let Some(ed) = self.editor.take()
            && (self.busy || ed.values(cx).ok().as_ref() != ed.original.as_ref() || ed.id.is_none())
        {
            self.drafts.insert(ed.key(), ed);
        }
        self.page = Page::Inspector;
        self.epoch += 1;
        self.notice = None;
    }
}

fn local(chat: &Chat, path: &str) -> bool {
    chat.project_path == path && chat.scope == "workspace" && chat.metadata.revision > 0
}

impl Spark {
    pub(super) fn schedule_chats(&self, path: &str) -> Vec<&str> {
        let mut ids: Vec<_> = self
            .chats
            .iter()
            .filter_map(|(id, c)| local(c, path).then_some(id.as_str()))
            .collect();
        ids.sort_by_key(|id| (&self.chats[*id].title, &self.chats[*id].handle));
        ids
    }

    pub(super) fn schedule_target(&self, ed: &Editor) -> Option<&str> {
        let (id, c) = self.chats.get_key_value(ed.chat.as_ref()?)?;
        local(c, &ed.path).then_some(id.as_str())
    }

    pub(super) fn schedule_block(&self) -> Option<&'static str> {
        let ed = self.schedule.editor.as_ref()?;
        if ed.uncertain {
            return Some(UNCERTAIN);
        }
        if !self
            .projects
            .iter()
            .any(|p| p.project_path == ed.path && p.created_at == ed.registered && p.folder_exists)
        {
            return Some("Project unavailable or replaced. Changes paused.");
        }
        if let Some(id) = &ed.id
            && self
                .triggers
                .current()
                .is_none_or(|t| t.key.0 != ed.path || &t.key.1 != id || t.schedule != ed.original)
        {
            return Some(CHANGED);
        }
        self.triggers_status()
    }

    pub(super) fn schedule_action(
        &mut self,
        epoch: u64,
        action: Action,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use Action::*;
        if !self.triggers.open
            || self.schedule.epoch != epoch
            || self.schedule.busy
            || self.action_pending
            || self.sending
        {
            return;
        }
        let page = self.schedule.page;
        self.picker_focus.focus(w, cx);
        self.schedule.notice = None;
        self.schedule.epoch += 1;
        cx.notify();
        match action {
            New if page == Page::Inspector && self.triggers.selected.is_none() => {
                self.schedule.page = Page::Projects
            }
            Edit | Project(_) if self.triggers_status().is_none() => {
                let (path, trigger) = match &action {
                    Project(path) if page == Page::Projects => (path, None),
                    Edit if page == Page::Inspector => {
                        let Some(t) = self.triggers.current().filter(|t| t.schedule.is_some())
                        else {
                            return;
                        };
                        (&t.key.0, Some(t))
                    }
                    _ => return,
                };
                let Some(p) = self
                    .projects
                    .iter()
                    .find(|p| &p.project_path == path && p.folder_exists)
                else {
                    self.schedule.notice = Some("Project folder unavailable.");
                    return;
                };
                let key = (
                    path.clone(),
                    p.created_at.clone(),
                    trigger.map(|t| t.key.1.clone()),
                );
                self.schedule.editor = Some(
                    self.schedule
                        .drafts
                        .remove(&key)
                        .unwrap_or_else(|| Editor::new(key, trigger, w, cx)),
                );
                self.schedule.page = Page::Form;
            }
            Back if matches!(page, Page::Confirm | Page::Chats) => self.schedule.page = Page::Form,
            Back => self.schedule.leave(cx),
            Discard if page == Page::Form => {
                self.schedule.editor = None;
                self.schedule.leave(cx);
            }
            Chat(id) if page == Page::Chats => {
                if id.as_ref().is_none_or(|id| {
                    self.chats
                        .get(id)
                        .is_some_and(|c| local(c, &self.schedule.editor.as_ref().unwrap().path))
                }) {
                    self.schedule.editor.as_mut().unwrap().chat = id;
                    self.schedule.page = Page::Form;
                }
            }
            Save if page == Page::Form => self.submit_schedule(false, cx),
            Confirm if page == Page::Confirm => self.submit_schedule(true, cx),
            _ if page == Page::Form => {
                let ed = self.schedule.editor.as_mut().unwrap();
                match action {
                    Toggle => ed.enabled = !ed.enabled,
                    ChooseChat if !ed.protected => self.schedule.page = Page::Chats,
                    Kind(kind) if !ed.protected => ed.kind = kind,
                    Day(i) if !ed.protected && i < 7 => ed.days[i] = !ed.days[i],
                    Delete
                        if ed.id.is_some() && !ed.protected && self.schedule_block().is_none() =>
                    {
                        self.schedule.page = Page::Confirm
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn submit_schedule(&mut self, delete: bool, cx: &mut Context<Self>) {
        if self.schedule_block().is_some() {
            return;
        }
        let ed = self.schedule.editor.as_ref().unwrap();
        let key = ed.key();
        let original = ed.original.clone();
        let mut target = None;
        let (request, desired) = if delete {
            let (Some(id), Some(old)) = (&ed.id, &original) else {
                return;
            };
            if old.protected {
                return;
            }
            (
                self.api
                    .schedule(Method::DELETE, &ed.path, id)
                    .query(&[("expected_revision", &old.revision)]),
                None,
            )
        } else {
            let result = ed.values(cx).and_then(|d| {
                let body = d.body(&ed.path, original.as_ref())?;
                if d.enabled
                    || d.chat.is_some() && original.as_ref().is_none_or(|o| o.chat != d.chat)
                {
                    target = Some(
                        self.schedule_target(ed)
                            .ok_or("Choose an available chat in this project before saving.")?
                            .to_owned(),
                    );
                }
                Ok((d, body))
            });
            let (d, body) = match result {
                Ok(result) => result,
                Err(msg) => {
                    self.schedule.notice = Some(msg);
                    return;
                }
            };
            let req = match &ed.id {
                Some(id) => self.api.schedule(Method::PATCH, &ed.path, id),
                None => self.api.create_schedule(),
            };
            (req.json(&body), Some(d))
        };

        let epoch = self.schedule.epoch;
        let generation = self.triggers.generation;
        let api = self.api.clone();
        self.schedule.busy = true;
        cx.spawn(async move |this, cx| {
            let checked = preflight(&api, &key, original.as_ref(), target.as_deref()).await;
            let proceed = this
                .update(cx, |v, cx| {
                    let current = v.schedule.epoch == epoch
                        && v.triggers.open
                        && !v.adding
                        && v.schedule_block().is_none()
                        && v.triggers.generation == generation
                        && v.schedule.editor.as_ref().is_some_and(|ed| {
                            (delete || ed.values(cx).ok() == desired)
                                && target
                                    .as_ref()
                                    .is_none_or(|id| v.schedule_target(ed) == Some(id.as_str()))
                        });
                    if !current || checked.is_err() {
                        v.schedule.busy = false;
                        if v.schedule.epoch == epoch {
                            v.schedule.page = Page::Form;
                            v.schedule.notice = Some(CHECK_FAILED);
                        }
                        v.refresh_triggers(cx);
                        return false;
                    }
                    true
                })
                .unwrap_or(false);
            if !proceed {
                return;
            }
            // The server checks the definition revision only. A concurrent private
            // change between this last check and dispatch cannot be ruled out.
            let response = request
                .timeout(std::time::Duration::from_secs(30))
                .send()
                .await;
            let result = match response {
                Ok(r) if r.status().is_success() => {
                    let data = r.json::<Value>().await.ok();
                    data.and_then(|v| acknowledged(&key, desired.as_ref(), v))
                        .ok_or(WriteFailure::Unknown)
                }
                Ok(r) if matches!(r.status().as_u16(), 400 | 401 | 403 | 404 | 409 | 422) => {
                    Err(WriteFailure::Rejected)
                }
                _ => Err(WriteFailure::Unknown),
            };
            let _ = this.update(cx, |v, cx| {
                let s = &mut v.schedule;
                s.busy = false;
                let current = s.epoch == epoch;
                match result {
                    Ok((id, msg)) => {
                        s.drafts.remove(&key);
                        if current {
                            s.editor = None;
                            s.leave(cx);
                            v.triggers.selected = id.map(|id| (key.0, id));
                        }
                        s.notice = Some(msg);
                    }
                    Err(failure) => {
                        if current {
                            s.page = Page::Form;
                        }
                        s.notice = Some(if matches!(failure, WriteFailure::Rejected) {
                            "Request rejected. Check the time, zone and chat."
                        } else if key.2.is_none() {
                            if let Some(ed) = s.editor.as_mut().or_else(|| s.drafts.get_mut(&key)) {
                                ed.uncertain = true;
                            }
                            UNCERTAIN
                        } else {
                            "Change not confirmed. Review before retrying."
                        });
                        s.epoch += 1;
                    }
                }
                v.refresh_triggers(cx);
            });
        })
        .detach();
    }
}

enum WriteFailure {
    Rejected,
    Unknown,
}

fn one(data: Value) -> Result<triggers::Trigger> {
    Ok(triggers::inventory(Value::Array(vec![data]))?
        .pop()
        .unwrap())
}

async fn preflight(
    api: &Api,
    key: &Key,
    old: Option<&Definition>,
    target: Option<&str>,
) -> Result<()> {
    let (path, registered, id) = key;
    let projects: Vec<Project> = serde_json::from_value(api::json(api.projects()).await?)?;
    ensure!(
        projects
            .iter()
            .any(|p| &p.project_path == path && &p.created_at == registered && p.folder_exists)
    );
    if let Some(chat) = target {
        let data = api::json(api.summaries(path)).await?;
        ensure!(data["project_path"] == *path);
        let rows: Batch = serde_json::from_value(data)?;
        ensure!(rows.rows.into_iter().any(|r| !r.deleted
            && r.kind == "conversation"
            && r.id == chat
            && serde_json::from_value::<Chat>(r.payload).is_ok_and(|c| local(&c, path))));
    }
    if let Some(id) = id {
        let t = one(api::json(api.schedule(Method::GET, path, id)).await?)?;
        ensure!(&t.key.0 == path && &t.key.1 == id && t.schedule.as_ref() == old);
    }
    Ok(())
}

fn acknowledged(
    key: &Key,
    desired: Option<&Definition>,
    data: Value,
) -> Option<(Option<String>, &'static str)> {
    if data["project_path"] != key.0 || key.2.as_ref().is_some_and(|id| data["id"] != *id) {
        return None;
    }
    let Some(desired) = desired else {
        return (key.2.is_some() && data["status"] == "deleted")
            .then_some((None, "Schedule deleted."));
    };
    let t = one(data).ok()?;
    let mut saved = t.schedule?;
    let inactive = t.problem == Some("Not running");
    if inactive && saved.enabled {
        return None;
    }
    saved.revision.clone_from(&desired.revision);
    if inactive {
        saved.enabled = desired.enabled;
    }
    if &saved != desired {
        return None;
    }
    Some((
        Some(t.key.1),
        if inactive {
            "Saved but inactive. Check the schedule and target chat."
        } else if desired.enabled {
            "Schedule saved and enabled."
        } else {
            "Schedule saved. Delivery disabled."
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row() -> Value {
        json!({"project_path":"/East","id":"survey","name":"Signs","revision":"v1",
            "source_type":"schedule","source":{"kind":"once","run_at":"2046-06-01T09:15:37.123-06:00"},
            "enabled":false,"protected":false,"state":{"recent_history":[]},
            "action":{"mode":"conversation","conversation_id":"map","message":"draft"}})
    }

    #[test]
    fn patch_only_touches_changed_fields_and_rearms_if_required() {
        let original = one(row()).unwrap().schedule.unwrap();
        let mut d = original.clone();
        let patch = |d: &Definition| d.body("/East", Some(&original)).unwrap();
        assert!(d.body("/East", Some(&original)).is_err());
        d.name = "Survey".into();
        assert_eq!(patch(&d), json!({"expected_revision":"v1","name":"Survey"}));
        d = original.clone();
        d.reminder = None;
        assert_eq!(
            patch(&d),
            json!({"expected_revision":"v1","action":{"message":null}})
        );
        let mut active = original.clone();
        active.enabled = true;
        d = active.clone();
        d.chat = Some("notes".into());
        assert_eq!(
            d.body("/East", Some(&active)).unwrap(),
            json!({"expected_revision":"v1","enabled":true,"action":{"conversation_id":"notes"}})
        );
        active.protected = true;
        assert!(d.body("/East", Some(&active)).is_err());
    }

    #[test]
    fn acknowledgements_require_exact_binding_and_distinguish_failed_activation() {
        let key = ("/East".into(), "created".into(), Some("survey".into()));
        let mut data = row();
        let mut wanted = one(data.clone()).unwrap().schedule.unwrap();
        wanted.enabled = true;
        let result = |v: &Value| acknowledged(&key, Some(&wanted), v.clone());
        assert!(result(&data).is_none());
        data["state"]["activation_error"] = json!("private");
        assert!(result(&data).unwrap().1.contains("inactive"));
        data["action"]["conversation_id"] = json!("wrong");
        assert!(result(&data).is_none());
        let mut deletion = json!({"id":"survey","project_path":"/West","status":"deleted"});
        assert!(acknowledged(&key, None, deletion.clone()).is_none());
        deletion["project_path"] = json!("/East");
        assert!(acknowledged(&key, None, deletion).is_some());
    }

    #[gpui::test]
    fn editor_isolates_drafts_and_rejects_same_revision_changes(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let spark = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            spark.update(cx, |v, cx| {
                v.live = None;
                v.overview.summaries = true;
                let mut west = row();
                west["project_path"] = json!("/West");
                v.triggers.apply(Ok(json!([row(), west])));
                for path in ["/East", "/West"] {
                    v.projects.push(Project {
                        project_path: path.into(),
                        folder_exists: true,
                        ..Default::default()
                    });
                }
                let edit = |v: &mut Spark, path: &str, w: &mut Window, cx: &mut Context<Spark>| {
                    v.open_triggers(Some((path.into(), "survey".into())), w, cx);
                    v.schedule_action(v.schedule.epoch, Action::Edit, w, cx);
                };
                edit(v, "/East", w, cx);
                let ed = v.schedule.editor.as_ref().unwrap();
                assert!(ed.values(cx).unwrap() == *ed.original.as_ref().unwrap());
                ed.name.update(cx, |s, cx| s.set_value("East draft", w, cx));
                let epoch = v.schedule.epoch;
                edit(v, "/West", w, cx);
                v.schedule_action(epoch, Action::Toggle, w, cx);
                let ed = v.schedule.editor.as_ref().unwrap();
                assert_eq!(ed.values(cx).unwrap().name, "Signs");
                assert!(!ed.enabled);
                edit(v, "/East", w, cx);
                assert_eq!(
                    v.schedule.editor.as_ref().unwrap().values(cx).unwrap().name,
                    "East draft"
                );
                assert_eq!(v.schedule_block(), None);
                v.schedule_action(v.schedule.epoch, Action::Delete, w, cx);
                assert!(v.schedule.page == Page::Confirm);
                for (field, value) in [("message", "different"), ("conversation_id", "other")] {
                    let mut changed = row();
                    changed["action"][field] = json!(value);
                    v.triggers.apply(Ok(json!([changed, west])));
                    assert_eq!(v.schedule_block(), Some(CHANGED));
                    v.schedule_action(v.schedule.epoch, Action::Confirm, w, cx);
                    assert!(!v.schedule.busy);
                }
                let mut activated = row();
                activated["enabled"] = json!(true);
                v.triggers.apply(Ok(json!([activated, west])));
                assert_eq!(v.schedule_block(), Some(CHANGED));
                assert!(!v.can_send(cx));
            });
        });
    }
}
