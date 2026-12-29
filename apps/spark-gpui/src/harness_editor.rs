//! One recoverable agent settings draft, independent of the selected chat.
use super::*;
use spark_common::agent_settings::{
    AcpHarness, AcpPermissionPolicy, EnvTemplate, HIDDEN_ENV_VALUE, RESERVED_HARNESS_ENV,
    validate_harness_id,
};

pub(super) const PRESETS: [(&str, &str, &str); 4] = [
    ("opencode", "OpenCode", "acp"),
    ("agy", "Antigravity", "acp"),
    ("gemini", "Gemini CLI", "--acp"),
    ("goose", "Goose", "acp"),
];

#[derive(Clone, Copy)]
pub(super) enum Edit {
    Template(usize),
    Policy(bool),
    AddVariable,
    Replace(usize),
    Keep(usize),
    Remove(usize),
    Cancel,
    Discard,
    Save,
    Recheck,
}

pub(super) struct Variable {
    pub key: Entity<InputState>,
    pub value: Entity<InputState>,
    pub saved: bool,
    pub hidden: bool,
}

pub(super) enum Draft {
    Acp(Editor),
    Native(native_settings::Editor),
}

pub(super) struct Editor {
    revision: String,
    original: AcpHarness,
    pub existing: Option<String>,
    pub id: Entity<InputState>,
    pub name: Entity<InputState>,
    pub executable: Entity<InputState>,
    pub args: Entity<TextareaState>,
    pub json_args: bool,
    pub env: Vec<Variable>,
    pub deny: bool,
    pub discard: bool,
    pub scroll: gpui::ScrollHandle,
}

pub(super) fn input(
    text: &str,
    masked: bool,
    w: &mut Window,
    cx: &mut Context<Spark>,
) -> Entity<InputState> {
    let field = cx.new(|cx| {
        InputState::new(w, cx)
            .masked(masked)
            .default_value(text.to_owned())
    });
    cx.subscribe(&field, |_, _, event, cx| {
        if matches!(event, InputEvent::Change) {
            cx.notify()
        }
    })
    .detach();
    field
}

impl Variable {
    fn new(key: Option<&str>, w: &mut Window, cx: &mut Context<Spark>) -> Self {
        Self {
            key: input(key.unwrap_or_default(), false, w, cx),
            value: input("", true, w, cx),
            saved: key.is_some(),
            hidden: key.is_some(),
        }
    }
}

fn original(entry: Option<&Value>) -> Option<AcpHarness> {
    let mut raw = entry.map_or(json!({}), |e| e["registration"].clone());
    // Redaction can turn malformed settings into empty objects. Don't rewrite them.
    let fields = raw.as_object_mut()?;
    if let Some(e) = entry
        && (fields.is_empty()
            || (!e["error"].is_null()
                && (fields.get("env") == Some(&json!({}))
                    || fields.contains_key("system_instructions"))))
    {
        return None;
    }
    for k in ["name", "executable"] {
        fields.entry(k).or_insert(json!(""));
    }
    let value: AcpHarness = serde_json::from_value(raw).ok()?;
    let hidden = |v: &EnvTemplate| match v {
        EnvTemplate::Text(s) | EnvTemplate::Json(Value::String(s)) => s == HIDDEN_ENV_VALUE,
        _ => false,
    };
    if value.name.contains(['\r', '\n'])
        || value.executable.contains(['\r', '\n'])
        || value
            .env
            .iter()
            .any(|(k, v)| k.contains(['\r', '\n']) || v != HIDDEN_ENV_VALUE)
        || value
            .system_instructions
            .as_ref()
            .is_some_and(|c| !c.env.values().all(hidden))
    {
        return None;
    }
    Some(value)
}

impl Editor {
    fn new(
        revision: String,
        id: Option<&str>,
        original: AcpHarness,
        w: &mut Window,
        cx: &mut Context<Spark>,
    ) -> Self {
        let json_args = original
            .args
            .iter()
            .any(|s| s.trim().is_empty() || s.contains(char::is_control));
        let args = if json_args {
            json!(original.args).to_string()
        } else {
            original.args.join("\n")
        };
        let args = cx.new(|cx| {
            TextareaState::new(w, cx)
                .auto_grow(2, 4)
                .submit_on_enter(false)
                .default_value(args)
        });
        cx.subscribe(&args, |_, _, e, cx| {
            if matches!(e, InputEvent::Change) {
                cx.notify()
            }
        })
        .detach();
        Self {
            revision,
            existing: id.map(str::to_owned),
            id: input(id.unwrap_or_default(), false, w, cx),
            name: input(&original.name, false, w, cx),
            executable: input(&original.executable, false, w, cx),
            args,
            json_args,
            env: original
                .env
                .keys()
                .map(|k| Variable::new(Some(k), w, cx))
                .collect(),
            deny: original.permission_policy == AcpPermissionPolicy::Deny,
            original,
            discard: false,
            scroll: Default::default(),
        }
    }

    pub fn templates(&self, cx: &App) -> bool {
        self.existing.is_none()
            && self.id.read(cx).value().is_empty()
            && self.name.read(cx).value().is_empty()
            && self.executable.read(cx).value().is_empty()
            && self.args.read(cx).value().is_empty()
    }

    fn draft(&self, cx: &App) -> Result<AcpHarness, &'static str> {
        let args = self.args.read(cx).value();
        let args = if self.json_args {
            serde_json::from_str(&args).map_err(|_| "Enter a JSON array of strings.")?
        } else {
            args.lines()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        };
        let mut env = std::collections::BTreeMap::new();
        for var in &self.env {
            let key = var.key.read(cx).value().to_string();
            if !var.saved && (key.is_empty() || key.trim() != key || key.contains('=')) {
                return Err("Check the variable name.");
            }
            let value = if var.hidden {
                self.original
                    .env
                    .get(&key)
                    .ok_or("Unknown saved variable.")?
                    .clone()
            } else {
                let value = var.value.read(cx).value().to_string();
                if value == HIDDEN_ENV_VALUE {
                    return Err("That value is reserved.");
                }
                value
            };
            if env.insert(key, value).is_some() {
                return Err("Duplicate variable name.");
            }
        }
        Ok(AcpHarness {
            name: self.name.read(cx).value().to_string(),
            executable: self.executable.read(cx).value().to_string(),
            args,
            env,
            permission_policy: if self.deny {
                AcpPermissionPolicy::Deny
            } else {
                AcpPermissionPolicy::Allow
            },
            system_instructions: None,
        })
    }

    fn dirty(&self, cx: &App) -> bool {
        if self.existing.is_none() {
            return !self.templates(cx) || self.deny || !self.env.is_empty();
        }
        self.draft(cx).ok().is_none_or(|mut h| {
            h.system_instructions = self.original.system_instructions.clone();
            h != self.original
        })
    }
}

impl Spark {
    pub(super) fn open_editor(
        &mut self,
        epoch: u64,
        id: Option<&str>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let saving = self.harness_saving();
        let Some(p) = self.harnesses.as_mut().filter(|p| {
            p.epoch == epoch
                && !p.loading()
                && p.review.is_none()
                && !saving
                && self.harness_editor.is_none()
        }) else {
            return;
        };
        let Some(agents) = &p.agents else { return };
        let entry = id.and_then(|id| agents.acp_harnesses.get(id));
        if id.is_some_and(|id| validate_harness_id(id).is_err() || entry.is_none()) {
            return;
        }
        let Some(h) = original(entry) else {
            p.notice =
                Some("Cannot safely edit these settings. Check the registration on the server.");
            p.epoch += 1;
            self.picker_focus.focus(w, cx);
            cx.notify();
            return;
        };
        self.harness_editor = Some(Draft::Acp(Editor::new(
            agents.revision.clone(),
            id,
            h,
            w,
            cx,
        )));
        p.notice = None;
        p.epoch += 1;
        self.picker_focus.focus(w, cx);
        cx.notify();
    }

    pub(super) fn editor_change(&self, cx: &App) -> Result<harnesses::Change, &'static str> {
        match self.harness_editor.as_ref().ok_or("No open draft.")? {
            Draft::Native(ed) => ed
                .change(self.editable_agents()?, cx)
                .map(harnesses::Change::Native),
            Draft::Acp(_) => self
                .editor_registration(cx)
                .map(|(id, h)| harnesses::Change::Registration(id, json!(h))),
        }
    }

    fn editable_agents(&self) -> Result<&harnesses::Agents, &'static str> {
        let p = self.harnesses.as_ref().ok_or("Reopen Models & accounts.")?;
        if self.disconnected {
            return Err("Reconnect before saving.");
        }
        if self.harness_saving() || p.loading() {
            return Err("Checking settings…");
        }
        p.agents.as_ref().ok_or("Recheck before saving.")
    }

    pub(super) fn editor_registration(
        &self,
        cx: &App,
    ) -> Result<(String, AcpHarness), &'static str> {
        let Some(Draft::Acp(ed)) = &self.harness_editor else {
            return Err("No open draft.");
        };
        let agents = self.editable_agents()?;
        if agents.revision != ed.revision {
            return Err("Settings changed. Discard and reopen.");
        }
        let id = ed
            .existing
            .clone()
            .unwrap_or_else(|| ed.id.read(cx).value().to_string());
        validate_harness_id(&id).map_err(|_| "Enter a valid agent ID.")?;
        let entry = agents.acp_harnesses.get(&id);
        if ed.existing.is_some() {
            if original(entry).as_ref() != Some(&ed.original) {
                return Err("Registration changed. Discard and reopen.");
            }
        } else if entry.is_some() {
            return Err("That ID is already registered.");
        }
        let mut h = ed.draft(cx)?;
        if h.name.trim().is_empty() || h.executable.trim().is_empty() {
            return Err("Enter a name and program.");
        }
        if h.env
            .keys()
            .any(|k| RESERVED_HARNESS_ENV.contains(&k.as_str()))
        {
            return Err("Reserved variable name.");
        }
        // Only the server can validate placeholders in a redacted instruction channel.
        h.validate()
            .map_err(|_| "Check the name, program, arguments and variables.")?;
        h.system_instructions = ed.original.system_instructions.clone();
        if h == ed.original {
            return Err("No changes.");
        }
        Ok((id, h))
    }

    pub(super) fn edit_harness(
        &mut self,
        epoch: u64,
        edit: Edit,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use Edit::*;
        let saving = self.harness_saving();
        let Some(p) = self
            .harnesses
            .as_mut()
            .filter(|p| p.epoch == epoch && !saving)
        else {
            return;
        };
        if p.login {
            return;
        }
        let Some(draft) = &mut self.harness_editor else {
            return;
        };
        let discarding = match draft {
            Draft::Acp(ed) => ed.discard,
            Draft::Native(ed) => ed.discard,
        };
        if discarding && !matches!(edit, Cancel | Discard) {
            return;
        }
        let mut focus = None;
        match (draft, edit) {
            (_, Save) => return self.confirm_harness(epoch, w, cx),
            (_, Recheck) => return self.recheck_harnesses(epoch, w, cx),
            (Draft::Native(ed), Cancel) if discarding || ed.dirty(cx) => ed.discard = !discarding,
            (Draft::Acp(ed), Cancel) if discarding || ed.dirty(cx) => ed.discard = !discarding,
            (_, Discard) if !discarding => return,
            (_, Cancel | Discard) => {
                self.harness_editor = None;
                p.notice = None;
            }
            (Draft::Acp(ed), Template(ix)) if ed.templates(cx) => {
                let (id, name, arg) = PRESETS[ix];
                for (field, value) in [(&ed.id, id), (&ed.name, name), (&ed.executable, id)] {
                    field.update(cx, |s, cx| s.set_value(value, w, cx));
                }
                ed.args.update(cx, |s, cx| s.set_value(arg, w, cx));
                focus = Some(ed.id.clone());
            }
            (Draft::Acp(ed), Policy(deny)) => {
                ed.deny = deny;
                ed.scroll.scroll_to_bottom();
                cx.notify();
                return;
            }
            (Draft::Acp(ed), AddVariable) => {
                let var = Variable::new(None, w, cx);
                focus = Some(var.key.clone());
                ed.env.push(var);
                ed.scroll.scroll_to_item(ed.env.len());
            }
            (Draft::Acp(ed), Replace(i) | Keep(i)) => {
                let var = &mut ed.env[i];
                var.hidden = matches!(edit, Keep(_));
                if var.hidden {
                    // Drop the abandoned replacement and its undo history together.
                    var.value = input("", true, w, cx);
                } else {
                    ed.scroll.scroll_to_item(i + 1);
                    focus = Some(var.value.clone())
                }
            }
            (Draft::Acp(ed), Remove(i)) => {
                ed.env.remove(i);
            }
            _ => return,
        }
        p.epoch += 1;
        if let Some(field) = focus {
            field.update(cx, |s, cx| s.focus(w, cx));
        } else {
            self.picker_focus.focus(w, cx);
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_lossy_shapes_but_keep_repairable_fields() {
        let parse = |registration| {
            original(Some(
                &json!({"registration":registration,"error":"invalid"}),
            ))
        };
        let fix = parse(json!({"name":"Forest","env":{"SPARK_HOME":HIDDEN_ENV_VALUE}})).unwrap();
        assert!(fix.executable.is_empty() && fix.env.contains_key("SPARK_HOME"));
        for raw in [
            json!({}),
            json!({"args":"acp"}),
            json!({"env":{"AREA":"unexpected"}}),
            json!({"name":"Forest","exectuable":"forest-test"}),
            json!({"args":[1]}),
            json!({"executable":"forest\ntest"}),
        ] {
            assert!(parse(raw).is_none())
        }
    }
}
