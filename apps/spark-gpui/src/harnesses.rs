//! Workspace discovery and revision-checked changes to built-in and ACP agents.
use super::*;
use auth::{Action, Provider};
use spark_common::agent_settings::{HIDDEN_ENV_VALUE, validate_harness_id};
use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Kind {
    Builtin,
    Registered,
    Detected,
}

pub(super) struct Row {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    pub status: String,
    pub methods: Option<Vec<acp_sign_in::Method>>,
    pub capabilities: Vec<&'static str>,
}

impl Row {
    pub fn actionable(&self) -> bool {
        self.kind != Kind::Builtin && validate_harness_id(&self.id).is_ok()
    }
}

pub(super) struct Review {
    pub id: String,
    pub name: String,
    pub command: Option<String>,
    pub deny: bool,
}

#[derive(Default)]
pub(super) struct Panel {
    pub epoch: u64,
    pub login: bool,
    pub rows: Vec<Row>,
    pub review: Option<Review>,
    pub notice: Option<&'static str>,
    accounts: [&'static str; 2],
    pub agents: Option<Agents>,
    read: Option<Task<()>>,
    catalog: Option<Task<()>>,
    receipt: Option<Result<Agents, &'static str>>,
}

impl Panel {
    pub fn loading(&self) -> bool {
        self.read.is_some() || (self.rows.is_empty() && self.catalog.is_some())
    }
}

#[derive(Deserialize, PartialEq)]
pub(super) struct Agents {
    pub revision: String,
    #[serde(skip)]
    pub native: Option<native_settings::Settings>,
    pub acp_harnesses: BTreeMap<String, Value>,
    detected_acp_harnesses: Vec<Detected>,
}

#[derive(Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Detected {
    id: String,
    name: String,
    executable: String,
    args: Vec<String>,
}

pub(super) enum Change {
    Registration(String, Value),
    Native(spark_common::agent_settings::SessionConfig),
}

impl Agents {
    fn apply(&mut self, change: Change) -> Option<Value> {
        match change {
            Change::Registration(id, reg) => Some(self.change(&id, reg)),
            Change::Native(config) => {
                let native = self.native.as_mut()?;
                native.stored = config;
                Some(
                    json!({"section":"agents","expected_revision":self.revision,"value":native.stored}),
                )
            }
        }
    }

    fn matches_saved(&self, expected: &Self) -> bool {
        self.acp_harnesses == expected.acp_harnesses
            && self.native.as_ref().map(|s| &s.stored)
                == expected.native.as_ref().map(|s| &s.stored)
    }

    pub(super) fn parse(mut data: Value) -> Option<Self> {
        let native = native_settings::Settings::parse(&data["agents"]);
        let mut view: Self = serde_json::from_value(data["agents"].take()).ok()?;
        view.native = native;
        if view.revision.trim().is_empty()
            || view.acp_harnesses.iter().any(|(id, entry)| {
                (validate_harness_id(id).is_err() && !entry["error"].is_string())
                    || !entry["registration"].is_object()
                    || !matches!(entry.get("error"), Some(Value::Null | Value::String(_)))
            })
        {
            return None;
        }
        // Only accept the server's known program/argument pairs. Never forward extra fields.
        for (i, d) in view.detected_acp_harnesses.iter().enumerate() {
            let arg = match d.id.as_str() {
                "agy" | "opencode" | "goose" => "acp",
                "gemini" => "--acp",
                _ => return None,
            };
            if d.name.trim().is_empty()
                || d.name.contains(char::is_control)
                || d.executable != d.id
                || d.args != [arg]
                || view.acp_harnesses.contains_key(&d.id)
                || view.detected_acp_harnesses[..i]
                    .iter()
                    .any(|prev| prev.id == d.id)
            {
                return None;
            }
        }
        Some(view)
    }

    pub(super) async fn read(api: &Api) -> Option<Self> {
        Self::parse(api::json(api.settings(None)).await.ok()?)
    }

    fn detected(&self, id: &str) -> Option<&Detected> {
        self.detected_acp_harnesses.iter().find(|d| d.id == id)
    }

    fn review(&self, id: &str) -> Option<Review> {
        validate_harness_id(id).ok()?;
        // An ACP ID may also be the name of a built-in. Resolve only in the ACP namespace.
        let (name, command) = if let Some(d) = self.detected(id) {
            (
                d.name.as_str(),
                Some(json!([d.executable, d.args[0]]).to_string()),
            )
        } else {
            (registration_name(self.acp_harnesses.get(id)?), None)
        };
        Some(Review {
            id: id.into(),
            name: name.into(),
            command,
            deny: false,
        })
    }

    fn patch(&mut self, review: &Review) -> Option<Value> {
        let id = &review.id;
        let registration = if review.command.is_some() {
            let d = self.detected(id)?;
            json!({"name":d.name, "executable":d.executable, "args":d.args,
                "env":{}, "permission_policy":if review.deny {"deny"} else {"allow"}})
        } else {
            self.acp_harnesses.remove(id)?;
            Value::Null
        };
        Some(self.change(id, registration))
    }

    // Only the PATCH carries replacements. Compare receipts with the full redacted registry.
    fn change(&mut self, id: &str, mut registration: Value) -> Value {
        let patch = json!({"section":"acp_harness","expected_revision":self.revision,
            "value":{"id":id,"registration":registration}});
        if !registration.is_null() {
            if let Some(env) = registration["env"].as_object_mut() {
                for value in env.values_mut() {
                    *value = json!(HIDDEN_ENV_VALUE);
                }
            }
            self.acp_harnesses
                .insert(id.into(), json!({"registration":registration,"error":null}));
        }
        patch
    }

    fn rows(&self, providers: &Value, accounts: [&str; 2]) -> Vec<Row> {
        let mut rows = vec![];
        for ((id, provider), account) in [
            ("codex", Provider::Codex),
            ("claude-code", Provider::Claude),
        ]
        .into_iter()
        .zip(accounts)
        {
            rows.push(Row {
                id: id.into(),
                name: provider.label().into(),
                kind: Kind::Builtin,
                status: native_status(&providers[id], account),
                methods: None,
                capabilities: vec![],
            });
        }
        for (id, entry) in &self.acp_harnesses {
            if validate_harness_id(id).is_err() {
                rows.push(Row {
                    id: "Invalid ID".into(),
                    name: registration_name(entry).into(),
                    kind: Kind::Registered,
                    status: "Misconfigured".into(),
                    methods: None,
                    capabilities: vec![],
                });
                continue;
            }
            let info = &providers[format!("acp:{id}")];
            let status = acp_status(info, !entry["error"].is_null());
            let capabilities = [
                ("model_selection", "Model choice"),
                ("reasoning_effort", "Reasoning effort"),
                ("plan_mode", "Plan mode"),
                ("session_resume", "Resume"),
                ("steering", "Mid-turn messages"),
                ("child_intervention", "Subagent control"),
                ("forms", "Questions"),
                ("per_prompt_usage", "Token usage"),
            ]
            .into_iter()
            .filter_map(|(k, label)| {
                (status == "Ready" && info["capabilities"][k]["state"] == "supported")
                    .then_some(label)
            })
            .collect();
            let policy = match entry["registration"].get("permission_policy") {
                _ if status == "Misconfigured" => "",
                None => " · Permissions: Allow",
                Some(p) if p == "allow" => " · Permissions: Allow",
                Some(p) if p == "deny" => " · Permissions: Deny",
                _ => " · Unknown policy",
            };
            rows.push(Row {
                id: id.clone(),
                name: registration_name(entry).into(),
                kind: Kind::Registered,
                status: format!("{status}{policy}"),
                methods: (status == "Signed out")
                    .then(|| acp_sign_in::methods(info))
                    .flatten(),
                capabilities,
            });
        }
        for d in &self.detected_acp_harnesses {
            rows.push(Row {
                id: d.id.clone(),
                name: d.name.clone(),
                kind: Kind::Detected,
                status: "Available to add".into(),
                methods: None,
                capabilities: vec![],
            });
        }
        rows
    }
}

fn registration_name(entry: &Value) -> &str {
    entry["registration"]["name"].as_str().unwrap_or_default()
}

// Do not keep sign-in codes or display connection diagnostics.
async fn account(api: &Api, provider: Provider) -> &'static str {
    let response = api::json(api.connection(provider, &Action::Status)).await;
    match response.as_ref().ok().and_then(|v| v["status"].as_str()) {
        Some("connected") => "Signed in",
        Some("disconnected") => "Signed out",
        Some("pending") => "Signing in…",
        _ => "Sign-in unknown",
    }
}

fn native_status(provider: &Value, connection: &str) -> String {
    let program = match (
        provider["status"].as_str(),
        provider["setup_status"].as_str(),
    ) {
        (Some("checking"), _) => "Checking program…",
        (_, Some("not_installed")) => return "Not installed".into(),
        (Some("available"), Some("ready")) => "Installed",
        (_, Some("unreachable")) => "Not responding",
        _ => "Program not verified",
    };
    format!("{program} · {connection}")
}

fn acp_status(provider: &Value, invalid: bool) -> &'static str {
    if invalid {
        return "Misconfigured";
    }
    match (
        provider["status"].as_str(),
        provider["setup_status"].as_str(),
    ) {
        (Some("available"), Some("ready")) => "Ready",
        (Some("checking"), _) => "Checking…",
        (_, Some("not_installed")) => "Not installed",
        (_, Some("unauthenticated")) => "Signed out",
        (_, Some("misconfigured")) => "Misconfigured",
        (_, Some("unreachable")) => "Not responding",
        _ => "Not verified",
    }
}

const UNCONFIRMED: &str = "Change unconfirmed. Check before retrying.";
const SHARED_SAVED: &str = "Agent environment and diagnostics saved.";
const BUILTIN_SAVED: &str = "Settings saved. Restart the server to apply directory changes.";
const SAVED: &str = "Registration change saved. Hidden values cannot be verified.";
const CHANGED: &str = "Settings or detected programs changed. Review the list again.";

impl Spark {
    pub(super) fn open_harnesses(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.overview_visible() || self.sending || self.action_pending {
            return;
        }
        self.leave_overlays(cx);
        self.harnesses = Some(Panel {
            login: self.acp_sign_in.is_some(),
            ..Default::default()
        });
        self.picker_focus.focus(w, cx);
        self.load_harnesses(false, cx);
    }

    pub(super) fn recheck_harnesses(&mut self, epoch: u64, w: &mut Window, cx: &mut Context<Self>) {
        if !self.sending
            && let Some(p) = self
                .harnesses
                .as_mut()
                .filter(|p| p.epoch == epoch && !p.loading() && p.review.is_none())
        {
            p.notice = None;
            self.picker_focus.focus(w, cx);
            self.load_settings(cx);
            self.load_harnesses(true, cx);
        }
    }

    pub(super) fn load_harnesses(&mut self, refresh: bool, cx: &mut Context<Self>) {
        let Some(p) = &mut self.harnesses else { return };
        p.epoch += 1;
        // An event racing preflight invalidates it. Once sent, verify on the newest read.
        if self.sending && p.receipt.is_none() {
            return;
        }

        // Workspace discovery can differ from the active chat's project.
        p.catalog = None;
        p.rows.clear();
        // Checking the write must never wait on a separate provider sign-in probe.
        let builtin = p.receipt.is_some()
            && matches!(self.harness_editor, Some(harness_editor::Draft::Native(_)));
        let accounts = p.receipt.as_ref().map(|_| p.accounts);
        let api = self.api.clone();
        p.read = Some(cx.spawn(async move |this, cx| {
            let next = Agents::read(&api).await;
            let accounts = if let Some(cached) = accounts {
                cached
            } else {
                let (codex, claude) = futures_util::join!(
                    account(&api, Provider::Codex),
                    account(&api, Provider::Claude)
                );
                [codex, claude]
            };
            this.update(cx, |v, cx| {
                let Some(p) = &mut v.harnesses else { return };
                p.read = None;
                let receipt = p.receipt.take();

                if receipt.is_some() {
                    v.sending = false;
                }
                let changed = p.agents != next;
                if changed && p.review.take().is_some() {
                    p.notice = Some(CHANGED);
                }
                if let Some(s) = &mut v.acp_sign_in
                    && !s.matches(next.as_ref())
                {
                    s.invalidate();
                }
                p.agents = next;
                p.accounts = accounts;
                p.notice = match (&p.agents, receipt) {
                    (None, None) => Some("Could not verify registrations. Recheck to try again."),
                    (_, Some(Err(msg))) => Some(msg),
                    (Some(now), Some(Ok(saved)))
                        if now.revision == saved.revision && now.matches_saved(&saved) =>
                    {
                        Some(match v.harness_editor.take() {
                            Some(harness_editor::Draft::Native(ed)) if ed.provider.is_none() => {
                                SHARED_SAVED
                            }
                            Some(harness_editor::Draft::Native(_)) => BUILTIN_SAVED,
                            _ => SAVED,
                        })
                    }
                    (_, Some(Ok(_))) => Some(UNCONFIRMED),
                    (_, None)
                        if changed
                            && matches!(p.notice, Some(SAVED | BUILTIN_SAVED | SHARED_SAVED)) =>
                    {
                        None
                    }
                    _ => p.notice,
                };
                if builtin && p.agents.is_some() {
                    // Refresh the new program's account after unlocking the window.
                    v.load_harnesses(true, cx);
                } else {
                    v.check_harnesses(refresh, cx);
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    pub(super) fn check_harnesses(&mut self, refresh: bool, cx: &mut Context<Self>) {
        let Some(p) = self
            .harnesses
            .as_mut()
            .filter(|p| p.read.is_none() && p.agents.is_some())
        else {
            return;
        };
        let api = self.api.clone();
        p.catalog = Some(cx.spawn(async move |this, cx| {
            let models = api::json(api.models(None, refresh)).await;
            this.update(cx, |v, cx| {
                let Some(p) = &mut v.harnesses else { return };
                p.catalog = None;
                if let Some(a) = &p.agents {
                    p.rows = a.rows(&models.unwrap_or_default()["providers"], p.accounts);
                    if let Some(s) = &mut v.acp_sign_in {
                        s.check_catalog(p);
                    }
                }
                if refresh && v.selected().is_some() {
                    v.load_models(false, cx);
                }
                cx.notify();
            })
            .ok();
        }));
    }

    pub(super) fn close_harnesses(&mut self, epoch: u64, w: &mut Window, cx: &mut Context<Self>) {
        if !self.sending
            && let Some(p) = self.harnesses.as_mut().filter(|p| p.epoch == epoch)
        {
            if p.review.take().is_some() {
                p.epoch += 1;
            } else {
                self.harnesses = None;
            }
            self.return_from_panel(w, cx);
        }
    }

    pub(super) fn review_harness(
        &mut self,
        epoch: u64,
        id: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = self
            .harnesses
            .as_mut()
            .filter(|p| p.epoch == epoch && !p.loading() && p.review.is_none() && !self.sending)
        else {
            return;
        };
        let Some(a) = &p.agents else { return };
        let Some(review) = a.review(id) else { return };
        p.review = Some(review);
        p.notice = None;
        p.epoch += 1;
        self.picker_focus.focus(w, cx);
        cx.notify();
    }

    pub(super) fn deny_harness(&mut self, epoch: u64, deny: bool, cx: &mut Context<Self>) {
        if let Some(r) = self
            .harnesses
            .as_mut()
            .filter(|p| p.epoch == epoch && !self.sending)
            .and_then(|p| p.review.as_mut())
        {
            r.deny = deny;
            cx.notify();
        }
    }

    pub(super) fn confirm_harness(&mut self, epoch: u64, w: &mut Window, cx: &mut Context<Self>) {
        let edit = if self.harness_editor.is_some() {
            let Ok(change) = self.editor_change(cx) else {
                return;
            };
            Some(change)
        } else {
            None
        };
        let Some(p) = self
            .harnesses
            .as_mut()
            .filter(|p| p.epoch == epoch && !p.loading() && !self.sending)
        else {
            return;
        };
        if self.disconnected {
            p.notice = Some("Reconnect before changing registrations.");
            cx.notify();
            return;
        }
        if p.agents.is_none() || (p.review.is_none() && edit.is_none()) {
            return;
        }
        let api = self.api.clone();
        self.sending = true;
        p.notice = None;
        self.picker_focus.focus(w, cx);
        cx.notify();
        cx.spawn(async move |this, cx| {
            // PATH can change without changing the settings revision.
            let mut current = Agents::read(&api).await;
            let change = this
                .update(cx, |v, _| {
                    let p = v.harnesses.as_ref()?;
                    if v.disconnected || p.epoch != epoch || p.agents != current {
                        return None;
                    }
                    let mut expected = current.take()?;
                    let patch = if let Some(change) = edit {
                        expected.apply(change)?
                    } else {
                        expected.patch(p.review.as_ref()?)?
                    };
                    Some((patch, expected))
                })
                .ok()
                .flatten();
            let receipt = if let Some((patch, expected)) = change {
                api::json(api.patch_settings(patch))
                    .await
                    .ok()
                    .and_then(Agents::parse)
                    .filter(|a| a.revision != expected.revision && a.matches_saved(&expected))
                    .ok_or(UNCONFIRMED)
            } else {
                Err(if current.is_none() {
                    "Could not verify the change. Nothing sent."
                } else {
                    CHANGED
                })
            };
            this.update(cx, |v, cx| {
                if let Some(p) = &mut v.harnesses {
                    p.review = None;
                    p.receipt = Some(receipt);
                    v.load_harnesses(false, cx);
                } else {
                    v.sending = false;
                }
                v.load_settings(cx);
                v.load_models(false, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_review_stays_in_the_acp_namespace_and_changes_one_id() {
        let invalid =
            json!({"registration":{"name":"Forest","args":["private"]},"error":"private"});
        let mut data = json!({"agents":{"revision":"before", "acp_harnesses":{
            "codex":{"registration":{"name":"Forest","env":{"X":"private"}},"error":null},
            "":invalid
        },"detected_acp_harnesses":[{"id":"agy","name":"Antigravity","executable":"agy","args":["acp"]}]}});
        let mut agents = Agents::parse(data.clone()).unwrap();
        let rows = agents.rows(&Value::Null, ["Signed out"; 2]);
        assert!(!rows[2].actionable());
        assert!(agents.review("").is_none());
        let remove = agents.review("codex").unwrap();
        assert_eq!(remove.name, "Forest");
        assert!(remove.command.is_none());
        let mut add = agents.review("agy").unwrap();
        assert_eq!(add.command.as_deref(), Some(r#"["agy","acp"]"#));
        add.deny = true;
        let patch = agents.patch(&add).unwrap();
        assert_eq!(patch["value"]["registration"]["permission_policy"], "deny");
        assert!(!patch.to_string().contains("private"));
        assert_eq!(
            agents.patch(&remove).unwrap(),
            json!({"expected_revision":"before","section":"acp_harness","value":{"id":"codex","registration":null}})
        );
        assert_eq!(agents.acp_harnesses[""], invalid);
        let duplicate = data["agents"]["detected_acp_harnesses"][0].clone();
        data["agents"]["detected_acp_harnesses"] = json!([duplicate, duplicate]);
        assert!(Agents::parse(data.clone()).is_none());
        data["agents"]["detected_acp_harnesses"] = json!([duplicate]);
        data["agents"]["detected_acp_harnesses"][0]["args"] = json!(["acp", "extra"]);
        assert!(Agents::parse(data).is_none());
    }

    #[gpui::test]
    fn editing_preserves_hidden_keys_and_instruction_templates(cx: &mut gpui::TestAppContext) {
        use harness_editor::Edit;
        fn acp(v: &Spark) -> &harness_editor::Editor {
            let Some(harness_editor::Draft::Acp(ed)) = &v.harness_editor else {
                panic!()
            };
            ed
        }
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let view = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            view.update(cx, |v, cx| {
                let original = json!({
                    "name":"Forest", "executable":"forest-test",
                    "args":["","two\nlines","  trail  "], "permission_policy":"deny",
                    "env":{"MAP":HIDDEN_ENV_VALUE},
                    "system_instructions":{
                        "env":{"LABEL":{"text":HIDDEN_ENV_VALUE},"VIEW":{"json":HIDDEN_ENV_VALUE}},
                        "args":[],"config":{}
                    }
                });
                let agents = Agents::parse(json!({"agents":{
                    "revision":"one", "detected_acp_harnesses":[],
                    "acp_harnesses":{"codex":{"registration":original,"error":null}}
                }}))
                .unwrap();
                v.harnesses = Some(Panel {
                    agents: Some(agents),
                    ..Default::default()
                });
                v.disconnected = false;
                v.open_editor(0, Some("codex"), w, cx);
                let edit = |v: &mut Spark, action, w: &mut Window, cx: &mut Context<Spark>| {
                    v.edit_harness(v.harnesses.as_ref().unwrap().epoch, action, w, cx);
                };
                assert_eq!(v.editor_registration(cx).unwrap_err(), "No changes.");
                edit(v, Edit::Replace(0), w, cx);
                let field = acp(v).env[0].value.clone();
                assert!(
                    field.read(cx).presentation().is_masked() && field.read(cx).value().is_empty()
                );
                field.update(cx, |s, cx| s.set_value(HIDDEN_ENV_VALUE, w, cx));
                assert!(v.editor_registration(cx).is_err());
                field.update(cx, |s, cx| s.set_value("sample", w, cx));
                let (id, updated) = v.editor_registration(cx).unwrap();
                assert_eq!(id, "codex");
                let expected = v.harnesses.as_mut().unwrap().agents.as_mut().unwrap();
                let patch = expected.change(&id, json!(updated));
                assert_eq!(patch["value"]["registration"]["env"]["MAP"], "sample");
                assert_eq!(expected.acp_harnesses[&id]["registration"], original);
                edit(v, Edit::Keep(0), w, cx);
                assert_eq!(v.editor_registration(cx).unwrap_err(), "No changes.");
                edit(v, Edit::Replace(0), w, cx);
                let blank = &acp(v).env[0].value;
                assert!(*blank != field && blank.read(cx).value().is_empty());
                edit(v, Edit::Keep(0), w, cx);
                edit(v, Edit::AddVariable, w, cx);
                let key = acp(v).env[1].key.clone();
                for invalid in ["SPARK_HOME", "MAP", "A=B", ""] {
                    key.update(cx, |s, cx| s.set_value(invalid, w, cx));
                    assert!(v.editor_registration(cx).is_err());
                }
                edit(v, Edit::Remove(1), w, cx);
                edit(v, Edit::Policy(false), w, cx);
                assert_eq!(
                    v.editor_registration(cx).unwrap().1.env["MAP"],
                    HIDDEN_ENV_VALUE
                );
                v.harnesses
                    .as_mut()
                    .unwrap()
                    .agents
                    .as_mut()
                    .unwrap()
                    .revision = "two".into();
                assert!(v.editor_registration(cx).is_err());
                edit(v, Edit::Cancel, w, cx);
                assert!(acp(v).discard);
                edit(v, Edit::Cancel, w, cx);
                assert!(!acp(v).discard);
            });
        });
    }

    #[test]
    fn availability_requires_consistent_program_and_account_reports() {
        let ready = json!({"status":"available","setup_status":"ready"});
        assert_eq!(
            native_status(&ready, "Signed out"),
            "Installed · Signed out"
        );
        assert_eq!(acp_status(&ready, true), "Misconfigured");
        assert_eq!(
            acp_status(
                &json!({"status":"unavailable","setup_status":"ready"}),
                false
            ),
            "Not verified"
        );
        assert_eq!(
            acp_status(&json!({"setup_status":"unauthenticated"}), false),
            "Signed out"
        );
    }

    fn settings() -> Value {
        let mut stored = json!(spark_common::agent_settings::SessionConfig::default());
        stored["environment_inheritance"] = json!("inherit_none");
        stored["native"]["agent_trace"] = json!(true);
        stored["native"]["codex_seed_dir"] = json!("  keep  ");
        stored["native"]["claude_binary"] = json!("saved-program");
        let mut effective = stored.clone();
        effective["native"]["claude_binary"] = json!("override-program");
        effective["native"]["claude_permission_mode"] = json!("bypassPermissions");
        effective["native"]["codex_jsonrpc_trace"] = json!(false);
        effective["native"]["codex_seed_dir"] = Value::Null;
        let mut sources = json!({});
        for key in stored["native"].as_object().unwrap().keys() {
            sources[format!("native.{key}")] = json!("stored");
        }
        sources["native.claude_binary"] = json!("environment: SPARK_CLAUDE_CODE_BIN");
        json!({"agents":{"revision":"one","scope":"workspace","stored":stored,"effective":effective,
            "sources":sources,"validation_errors":[],"active_startup":{"codex_runtime_root":null,
            "codex_seed_dir":null,"claude_config_dir":null},"detected_acp_harnesses":[],
            "acp_harnesses":{"codex":{"registration":{"name":"Forest"},"error":null}}}})
    }

    #[test]
    fn builtins_refuse_incomplete_or_lossy_settings_and_wrong_receipts() {
        let original = Agents::parse(settings()).unwrap();
        assert!(original.native.is_some());
        for (key, val) in [
            ("claude_permission_mode", json!("newMode")),
            ("codex_binary", json!("line\nbreak")),
            ("extra", json!(true)),
        ] {
            let mut data = settings();
            data["agents"]["stored"]["native"][key] = val;
            let agents = Agents::parse(data).unwrap();
            assert!(agents.native.is_none() && !agents.matches_saved(&original));
            assert!(agents.review("codex").is_some());
        }
        let mut data = settings();
        data["agents"]["stored"]["native"]
            .as_object_mut()
            .unwrap()
            .remove("agent_trace");
        assert!(Agents::parse(data).unwrap().native.is_none());
        let mut data = settings();
        data["agents"]["stored"]["native"]["agent_trace"] = json!(false);
        data["agents"]["effective"]["native"]["agent_trace"] = json!(false);
        assert!(!Agents::parse(data).unwrap().matches_saved(&original));
    }

    #[gpui::test]
    fn builtin_edits_use_only_stored_values_and_preserve_unrelated_fields(
        cx: &mut gpui::TestAppContext,
    ) {
        use harness_editor::{Draft, Edit};
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let view = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            view.update(cx, |v, cx| {
                let data = settings();
                let patch = |v: &Spark, cx: &App| {
                    let mut a = Agents::parse(settings()).unwrap();
                    a.apply(v.editor_change(cx).unwrap()).unwrap()
                };
                v.harnesses = Some(Panel {
                    agents: Agents::parse(data.clone()),
                    ..Default::default()
                });
                v.disconnected = false;
                v.open_native(0, Some(Provider::Claude), w, cx);
                let Some(Draft::Native(ed)) = &v.harness_editor else {
                    panic!()
                };
                assert!(
                    v.native_status(ed.fields[0].key)
                        .contains("override-program")
                );
                assert_eq!(ed.groups[0].1, 0);
                assert!(v.editor_change(cx).is_err());
                let modes = [
                    "default",
                    "acceptEdits",
                    "bypassPermissions",
                    "plan",
                    "dontAsk",
                    "auto",
                ];
                for (ix, mode) in modes.into_iter().enumerate() {
                    v.choose_native(1, 0, ix + 1, cx);
                    let mut expected = data["agents"]["stored"].clone();
                    expected["native"]["claude_permission_mode"] = json!(mode);
                    let wanted =
                        json!({"section":"agents","expected_revision":"one","value":expected});
                    assert_eq!(patch(v, cx), wanted);
                }
                v.choose_native(1, 0, 0, cx);
                assert!(v.editor_change(cx).is_err());
                v.edit_harness(1, Edit::Cancel, w, cx);
                v.open_native(2, Some(Provider::Codex), w, cx);
                let Some(Draft::Native(ed)) = &v.harness_editor else {
                    panic!()
                };
                let seed = ed.fields[2].input.clone();
                v.choose_native(3, 0, 2, cx);
                let mut expected = data["agents"]["stored"].clone();
                expected["native"]["codex_jsonrpc_trace"] = json!(true);
                assert_eq!(patch(v, cx)["value"], expected);
                for invalid in ["  ", " path", "path "] {
                    seed.update(cx, |s, cx| s.set_value(invalid, w, cx));
                    assert!(v.editor_change(cx).is_err());
                }
                seed.update(cx, |s, cx| s.set_value("map paths", w, cx));
                assert_eq!(
                    patch(v, cx)["value"]["native"]["codex_seed_dir"],
                    "map paths"
                );
                seed.update(cx, |s, cx| s.set_value("", w, cx));
                expected["native"]["codex_seed_dir"] = Value::Null;
                assert_eq!(patch(v, cx)["value"], expected);
                v.harnesses
                    .as_mut()
                    .unwrap()
                    .agents
                    .as_mut()
                    .unwrap()
                    .revision = "two".into();
                assert!(v.editor_change(cx).is_err());
                v.edit_harness(3, Edit::Cancel, w, cx);
                v.edit_harness(4, Edit::Cancel, w, cx);
                let Some(Draft::Native(ed)) = &v.harness_editor else {
                    panic!()
                };
                assert!(!ed.discard && ed.groups[0].1 == 2);
            });
        });
    }

    #[test]
    fn shared_settings_refuse_unreadable_or_inconsistent_sections() {
        for (path, value) in [
            ("/stored/environment_inheritance", json!("future")),
            ("/effective/environment_inheritance", json!("inherit_all")),
            ("/effective/native/agent_trace", Value::Null),
            ("/effective/native/agent_trace", json!(false)),
            ("/validation_errors", json!(["invalid"])),
        ] {
            let mut data = settings();
            *data["agents"].pointer_mut(path).unwrap() = value;
            data["agents"]["repair_defaults"] = settings()["agents"]["stored"].take();
            assert!(Agents::parse(data).unwrap().native.is_none(), "{path}");
        }
    }

    #[gpui::test]
    fn environment_and_trace_save_only_the_staged_settings(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let view = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            view.update(cx, |v, cx| {
                let mut data = settings();
                data["agents"]["sources"]["native.agent_trace"] =
                    json!("environment: SPARK_DEBUG_AGENT_TRACE");
                data["agents"]["effective"]["native"]["agent_trace"] = json!(false);
                v.harnesses = Some(Panel {
                    agents: Agents::parse(data.clone()),
                    ..Default::default()
                });
                v.disconnected = false;
                v.open_native(0, None, w, cx);
                assert_eq!(v.native_status("agent_trace"), "Environment override · Off");
                assert_eq!(v.editor_change(cx).err(), Some("No changes."));

                let original = &data["agents"]["stored"];
                let policies = ["inherit_core_only", "inherit_all", "inherit_none"];
                for (index, policy) in policies.into_iter().enumerate() {
                    v.choose_native(1, 0, index, cx);
                    for (ix, trace) in [None, Some(false), Some(true)].into_iter().enumerate() {
                        v.choose_native(1, 1, ix, cx);
                        let mut expected = original.clone();
                        expected["environment_inheritance"] = json!(policy);
                        expected["native"]["agent_trace"] = json!(trace);
                        if &expected == original {
                            assert_eq!(v.editor_change(cx).err(), Some("No changes."));
                            continue;
                        }
                        let mut agents = Agents::parse(data.clone()).unwrap();
                        let patch = agents.apply(v.editor_change(cx).unwrap()).unwrap();
                        let wanted = json!({
                            "section": "agents", "expected_revision": "one", "value": expected
                        });
                        assert_eq!(patch, wanted);
                    }
                }
                v.choose_native(1, 0, 1, cx);
                let panel = v.harnesses.as_mut().unwrap();
                panel.agents.as_mut().unwrap().revision = "changed".into();
                assert_eq!(
                    v.editor_change(cx).err(),
                    Some("Settings changed. Discard and reopen.")
                );
            });
        });
    }
}
