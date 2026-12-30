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

#[derive(Clone)]
pub(super) struct Review {
    pub id: String,
    pub name: String,
    pub command: Option<String>,
    pub deny: bool,
}

#[derive(Default)]
pub(super) struct WriteState {
    pub saving: bool,
    pub notice: Option<&'static str>,
}

pub(super) struct Panel {
    pub epoch: u64,
    pub login: bool,
    pub rows: Vec<Row>,
    pub review: Option<Review>,
    pub notice: Option<&'static str>,
    accounts: [&'static str; 2],
    providers: Value,
    pub agents: Option<Agents>,
    load_gen: u64,
    read: Option<Task<()>>,
    catalog: Option<Task<()>>,
    account_reads: [Option<Task<()>>; 2],
}

impl Default for Panel {
    fn default() -> Self {
        Self {
            epoch: 0,
            login: false,
            rows: Vec::new(),
            review: None,
            notice: None,
            accounts: ["Checking sign-in…"; 2],
            providers: Value::Null,
            agents: None,
            load_gen: 0,
            read: None,
            catalog: None,
            account_reads: [None, None],
        }
    }
}

impl Panel {
    pub fn loading(&self) -> bool {
        self.read.is_some()
    }

    pub fn checking(&self) -> bool {
        self.read.is_some()
            || self.catalog.is_some()
            || self.account_reads.iter().any(Option::is_some)
    }

    fn rebuild_rows(&mut self) {
        if let Some(a) = &self.agents {
            self.rows = a.rows(&self.providers, self.accounts, self.catalog.is_some());
        } else {
            self.rows.clear();
        }
    }
}

#[derive(Clone, Deserialize, PartialEq)]
pub(super) struct Agents {
    pub revision: String,
    #[serde(skip)]
    pub native: Option<native_settings::Settings>,
    pub acp_harnesses: BTreeMap<String, Value>,
    detected_acp_harnesses: Vec<Detected>,
}

#[derive(Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Detected {
    id: String,
    name: String,
    executable: String,
    args: Vec<String>,
}

#[derive(Clone, Copy)]
enum WriteKind {
    Review,
    AcpDraft,
    Repair,
    NativeShared,
    NativeBuiltin,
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
                native.repair = None;
                native.value = config;
                Some(
                    json!({"section":"agents","expected_revision":self.revision,"value":native.value}),
                )
            }
        }
    }

    fn matches_saved(&self, expected: &Self) -> bool {
        self.acp_harnesses == expected.acp_harnesses
            && self.native.as_ref().map(|s| (&s.value, s.repair))
                == expected.native.as_ref().map(|s| (&s.value, s.repair))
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

    fn rows(&self, providers: &Value, accounts: [&str; 2], catalog_checking: bool) -> Vec<Row> {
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
                status: native_status(&providers[id], account, catalog_checking),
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
            let status = acp_status(info, !entry["error"].is_null(), catalog_checking);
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

fn native_status(provider: &Value, connection: &str, catalog_checking: bool) -> String {
    let program = if catalog_checking && provider.is_null() {
        "Checking program…"
    } else {
        match (
            provider["status"].as_str(),
            provider["setup_status"].as_str(),
        ) {
            (Some("checking"), _) => "Checking program…",
            (_, Some("not_installed")) => return "Not installed".into(),
            (Some("available"), Some("ready")) => "Installed",
            (_, Some("unreachable")) => "Not responding",
            _ => "Program not verified",
        }
    };
    format!("{program} · {connection}")
}

fn acp_status(provider: &Value, invalid: bool, catalog_checking: bool) -> &'static str {
    if invalid {
        return "Misconfigured";
    }
    if catalog_checking && provider.is_null() {
        return "Checking…";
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
const REPAIRED: &str = "Agent settings repaired. Recheck before starting new work.";
const SHARED_SAVED: &str = "Agent environment and diagnostics saved.";
const BUILTIN_SAVED: &str = "Settings saved. Restart the server to apply directory changes.";
const SAVED: &str = "Registration change saved. Hidden values cannot be verified.";
const CHANGED: &str = "Settings or detected programs changed. Review the list again.";

impl Spark {
    pub(super) fn harness_saving(&self) -> bool {
        self.harness_write.saving
    }

    pub(super) fn open_harnesses(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.panel_is(crate::Panel::Settings) {
            return;
        }
        self.harnesses = Some(Panel {
            login: self.acp_sign_in.is_some(),
            notice: self.harness_write.notice.take(),
            ..Default::default()
        });
        self.picker_focus.focus(w, cx);
        self.load_harnesses(false, cx);
    }

    pub(super) fn recheck_harnesses(&mut self, epoch: u64, w: &mut Window, cx: &mut Context<Self>) {
        if !self.harness_saving()
            && let Some(p) = self
                .harnesses
                .as_mut()
                .filter(|p| p.epoch == epoch && !p.checking() && p.review.is_none())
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
        p.load_gen = p.load_gen.wrapping_add(1);
        let load_id = p.load_gen;
        if refresh {
            p.accounts = ["Checking sign-in…"; 2];
            p.rebuild_rows();
        }
        let api = self.api.clone();
        p.read = Some(cx.spawn(async move |this, cx| {
            let next = Agents::read(&api).await;
            this.update(cx, |v, cx| {
                let Some(p) = &mut v.harnesses else { return };
                if p.load_gen != load_id {
                    return;
                }
                p.read = None;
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
                if p.agents.is_none() {
                    p.providers = Value::Null;
                    p.rows.clear();
                    p.notice = Some("Could not verify registrations. Recheck to try again.");
                } else {
                    if changed
                        && matches!(
                            p.notice,
                            Some(SAVED | BUILTIN_SAVED | SHARED_SAVED | REPAIRED)
                        )
                    {
                        p.notice = None;
                    }
                    p.rebuild_rows();
                    if let Some(s) = &mut v.acp_sign_in
                        && s.phase != acp_sign_in::Phase::Checking
                        && !p.providers.is_null()
                    {
                        s.check_catalog(p);
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        self.check_harnesses(refresh, cx);
        self.probe_accounts(load_id, cx);
        cx.notify();
    }

    fn probe_accounts(&mut self, load_id: u64, cx: &mut Context<Self>) {
        let Some(p) = self.harnesses.as_mut() else {
            return;
        };
        for (ix, (provider, usage_key)) in
            [(Provider::Codex, "codex"), (Provider::Claude, "claude")]
                .into_iter()
                .enumerate()
        {
            let api = self.api.clone();
            p.account_reads[ix] = Some(cx.spawn(async move |this, cx| {
                let status = account(&api, provider).await;
                this.update(cx, |v, cx| {
                    let Some(p) = &mut v.harnesses else { return };
                    if p.load_gen != load_id {
                        return;
                    }
                    p.account_reads[ix] = None;
                    let prev = p.accounts[ix];
                    p.accounts[ix] = status;
                    p.rebuild_rows();
                    if status != "Signed in" || (prev != "Checking sign-in…" && prev != status) {
                        v.usage_changed(Some(usage_key), cx);
                    }
                    cx.notify();
                })
                .ok();
            }));
        }
    }

    pub(super) fn check_harnesses(&mut self, refresh: bool, cx: &mut Context<Self>) {
        // Preserve ACP sign-in preflight deferral: never race or invalidate Phase::Checking.
        if self
            .acp_sign_in
            .as_ref()
            .is_some_and(|s| s.phase == acp_sign_in::Phase::Checking)
        {
            return;
        }
        let Some(p) = self.harnesses.as_mut() else {
            return;
        };
        let load_id = p.load_gen;
        let api = self.api.clone();
        p.catalog = Some(cx.spawn(async move |this, cx| {
            let models = api::json(api.models(None, refresh)).await;
            this.update(cx, |v, cx| {
                let Some(p) = &mut v.harnesses else { return };
                if p.load_gen != load_id {
                    return;
                }
                p.catalog = None;
                p.providers = models
                    .map(|m| m["providers"].clone())
                    .unwrap_or(Value::Null);
                p.rebuild_rows();
                if p.agents.is_some()
                    && let Some(s) = &mut v.acp_sign_in
                    && s.phase != acp_sign_in::Phase::Checking
                {
                    s.check_catalog(p);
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
        if let Some(p) = self.harnesses.as_mut().filter(|p| p.epoch == epoch) {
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
        let Some(p) = self.harnesses.as_mut().filter(|p| {
            p.epoch == epoch && !p.loading() && p.review.is_none() && !self.harness_write.saving
        }) else {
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
            .filter(|p| p.epoch == epoch && !self.harness_write.saving)
            .and_then(|p| p.review.as_mut())
        {
            r.deny = deny;
            cx.notify();
        }
    }

    pub(super) fn confirm_harness(&mut self, epoch: u64, w: &mut Window, cx: &mut Context<Self>) {
        if self.harness_saving() {
            return;
        }
        let (edit, kind) = if let Some(draft) = &self.harness_editor {
            let Ok(change) = self.editor_change(cx) else {
                return;
            };
            let kind = match draft {
                harness_editor::Draft::Native(ed) if ed.original.repair.is_some() => {
                    WriteKind::Repair
                }
                harness_editor::Draft::Native(ed) if ed.provider.is_none() => {
                    WriteKind::NativeShared
                }
                harness_editor::Draft::Native(_) => WriteKind::NativeBuiltin,
                harness_editor::Draft::Acp(_) => WriteKind::AcpDraft,
            };
            (Some(change), kind)
        } else {
            (None, WriteKind::Review)
        };
        let Some(p) = self
            .harnesses
            .as_mut()
            .filter(|p| p.epoch == epoch && !p.loading())
        else {
            return;
        };
        if self.disconnected {
            p.notice = Some("Reconnect before changing registrations.");
            cx.notify();
            return;
        }
        let Some(snapshot) = p.agents.clone() else {
            return;
        };
        let review = if edit.is_none() {
            let Some(review) = p.review.clone() else {
                return;
            };
            Some(review)
        } else {
            None
        };
        let api = self.api.clone();
        p.review = None;
        p.notice = None;
        self.harness_write.notice = None;
        self.harness_write.saving = true;
        self.picker_focus.focus(w, cx);
        cx.notify();
        cx.spawn(async move |this, cx| {
            // PATH can change without changing the settings revision.
            let mut current = Agents::read(&api).await;
            let connected = this.update(cx, |v, _| !v.disconnected).unwrap_or(false);
            let change = if connected && current.as_ref() == Some(&snapshot) {
                let mut expected = current.take().unwrap();
                let patch = if let Some(change) = edit {
                    expected.apply(change)
                } else {
                    review.as_ref().and_then(|r| expected.patch(r))
                };
                patch.map(|patch| (patch, expected))
            } else {
                None
            };
            let (confirmed, msg, verified) = if let Some((patch, expected)) = change {
                let receipt = api::json(api.patch_settings(patch))
                    .await
                    .ok()
                    .and_then(Agents::parse)
                    .filter(|a| a.revision != expected.revision && a.matches_saved(&expected));
                let verified = Agents::read(&api).await;
                match (&verified, receipt) {
                    (Some(now), Some(saved))
                        if now.revision == saved.revision && now.matches_saved(&saved) =>
                    {
                        let msg = match kind {
                            WriteKind::Repair => REPAIRED,
                            WriteKind::NativeShared => SHARED_SAVED,
                            WriteKind::NativeBuiltin => BUILTIN_SAVED,
                            WriteKind::Review | WriteKind::AcpDraft => SAVED,
                        };
                        (true, msg, verified)
                    }
                    _ => (false, UNCONFIRMED, verified),
                }
            } else {
                let msg = if !connected || current.is_none() {
                    "Could not verify the change. Nothing sent."
                } else {
                    CHANGED
                };
                (false, msg, current)
            };
            this.update(cx, |v, cx| {
                v.harness_write.saving = false;
                if confirmed {
                    if !matches!(kind, WriteKind::Review) {
                        v.harness_editor = None;
                    }
                    v.usage_changed(None, cx);
                }
                if let Some(s) = &mut v.acp_sign_in
                    && !s.matches(verified.as_ref())
                {
                    s.invalidate();
                }
                if let Some(p) = &mut v.harnesses {
                    p.epoch += 1;
                    // The verified read supersedes the registration read only.
                    // Leave independent sign-in probes in flight.
                    p.read = None;
                    p.agents = verified;
                    p.rebuild_rows();
                    p.notice = Some(msg);
                    if confirmed && matches!(kind, WriteKind::NativeBuiltin) {
                        // Refresh the new program's account after unlocking.
                        v.load_harnesses(true, cx);
                    } else {
                        v.check_harnesses(false, cx);
                    }
                } else {
                    v.harness_write.notice = Some(msg);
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
        let rows = agents.rows(&Value::Null, ["Signed out"; 2], false);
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
            native_status(&ready, "Signed out", false),
            "Installed · Signed out"
        );
        assert_eq!(
            native_status(&Value::Null, "Checking sign-in…", true),
            "Checking program… · Checking sign-in…"
        );
        assert_eq!(acp_status(&ready, true, false), "Misconfigured");
        assert_eq!(acp_status(&Value::Null, false, true), "Checking…");
        assert_eq!(
            acp_status(
                &json!({"status":"unavailable","setup_status":"ready"}),
                false,
                false
            ),
            "Not verified"
        );
        assert_eq!(
            acp_status(&json!({"setup_status":"unauthenticated"}), false, false),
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

    fn broken_agents() -> Value {
        let mut data = settings();
        let a = &mut data["agents"];
        a["effective"] = Value::Null;
        a["validation_errors"] = json!(["Invalid value in private file"]);
        a["sources"] = json!({});
        a["restart_fields"] = json!([]);
        a["stored"]["native"]
            .as_object_mut()
            .unwrap()
            .retain(|_, value| !value.is_null());
        a["stored"]["environment_inheritance"] = json!("invalid");
        a["repair_defaults"] = a["stored"].clone();
        a["repair_defaults"]["environment_inheritance"] = json!("inherit_core_only");
        data
    }

    #[test]
    fn agent_repair_requires_one_bad_stored_choice_and_preservable_registrations() {
        let parse = |data| Agents::parse(data).unwrap().native;
        let mut data = broken_agents();
        for (path, bad) in [
            ("/acp_harnesses", json!({})),
            ("/stored/environment_inheritance", json!("inherit_none")),
            ("/stored/native/agent_trace", json!("bad")),
            ("/stored/native/claude_binary", json!("")),
            ("/stored/native/codex_seed_dir", Value::Null),
            ("/repair_defaults/native", json!({})),
            ("/active_startup", json!({})),
            ("/effective", json!({})),
            ("/validation_errors", json!([])),
        ] {
            let mut other = data.clone();
            *other["agents"].pointer_mut(path).unwrap() = bad;
            assert!(parse(other).is_none(), "{path}");
        }
        data["agents"]["stored"]["native"]["future"] = json!(true);
        assert!(parse(data).is_none());

        let mut data = broken_agents();
        let a = &mut data["agents"];
        a["stored"] = settings()["agents"]["stored"].take();
        a["repair_defaults"] = json!(spark_common::agent_settings::SessionConfig::default());
        a["repair_defaults"]["environment_inheritance"] = json!("inherit_none");
        a["validation_errors"] = json!(["Unsupported Claude permission mode."]);
        a["acp_harnesses"] = json!({});
        // An invalid override alone is not a stored settings error.
        assert!(parse(data.clone()).is_none());
        data["agents"]["stored"]["native"]["claude_permission_mode"] = json!("bad");
        let mut expected = data["agents"]["stored"].clone();
        expected["native"]["claude_permission_mode"] = json!("default");
        assert_eq!(json!(parse(data).unwrap().value), expected);

        for key in ["agent_trace", "codex_jsonrpc_trace"] {
            let mut data = broken_agents();
            let a = &mut data["agents"];
            a["stored"]["environment_inheritance"] = json!("inherit_all");
            a["stored"]["native"][key] = json!("bad");
            a["repair_defaults"] = json!(spark_common::agent_settings::SessionConfig::default());
            a["repair_defaults"]["environment_inheritance"] = json!("inherit_all");
            let mut expected = settings()["agents"]["stored"].take();
            expected["environment_inheritance"] = json!("inherit_all");
            expected["native"][key] = json!(false);
            assert_eq!(json!(parse(data.clone()).unwrap().value), expected);

            // An omitted policy must not become Core only if the server defaults to All.
            data["agents"]["stored"]
                .as_object_mut()
                .unwrap()
                .remove("environment_inheritance");
            assert!(parse(data).is_none());
        }
    }

    #[gpui::test]
    fn agent_repair_exposes_the_replacement_and_risks_without_diagnostics(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(gpui_component::init);
        let window = cx.add_window(|w, cx| {
            let view = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            view.update(cx, |v, cx| {
                v.live = None;
                v.disconnected = false;
                v.harnesses = Some(Panel {
                    agents: Agents::parse(broken_agents()),
                    ..Default::default()
                });
                v.open_native(0, None, w, cx);
            });
            Root::new(view, w, cx)
        });
        let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
        cx.simulate_accessibility_activation();
        cx.run_until_parked();
        let tree = cx.update(|w, _| w.debug_a11y_tree_json().unwrap());
        assert!(tree.contains("ACP environment inheritance · Core only"));
        assert!(tree.contains("Save repair") && tree.contains("server secrets"));
        assert!(tree.contains("bypasses Claude permission checks"));
        assert!(!tree.contains("private file"));
    }

    #[gpui::test]
    fn repair_review_pins_the_revision_and_requires_a_resolved_receipt(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let view = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            view.update(cx, |v, cx| {
                let broken = Agents::parse(broken_agents()).unwrap();
                v.harnesses = Some(Panel { agents: Some(broken.clone()), ..Default::default() });
                v.disconnected = false;
                v.open_native(0, Some(Provider::Claude), w, cx);
                v.edit_harness(1, harness_editor::Edit::Cancel, w, cx);
                assert!(v.harness_editor.is_none() && !v.harness_saving());
                v.open_native(2, None, w, cx);
                v.disconnected = true;
                assert_eq!(v.editor_change(cx).err(), Some("Reconnect before saving."));
                v.disconnected = false;
                let mut expected = broken.clone();
                let patch = expected.apply(v.editor_change(cx).unwrap()).unwrap();
                let mut saved = settings();
                for key in ["stored","effective"] {
                    saved["agents"][key]["environment_inheritance"] = json!("inherit_core_only");
                }
                assert_eq!(patch, json!({"section":"agents","expected_revision":"one","value":saved["agents"]["stored"]}));
                assert!(!broken.matches_saved(&expected));
                let mut receipt = Agents::parse(saved).unwrap();
                assert!(receipt.matches_saved(&expected));
                receipt.acp_harnesses.clear();
                assert!(!receipt.matches_saved(&expected));
                v.harnesses.as_mut().unwrap().agents.as_mut().unwrap().revision = "two".into();
                assert_eq!(v.editor_change(cx).err(), Some("Cancel and reopen to review the latest settings."));
                v.harnesses.as_mut().unwrap().agents = None;
                assert_eq!(v.editor_change(cx).err(), Some("Recheck before saving."));
            });
        });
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

    #[gpui::test]
    fn harness_rows_show_before_probes_defer_sign_in_and_survive_close_during_save(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let view = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            view.update(cx, |v, cx| {
                v.live = None;
                v.disconnected = false;
                let agents = Agents::parse(settings()).unwrap();
                let mut panel = Panel {
                    agents: Some(agents),
                    providers: json!({
                        "codex": {"status": "available", "setup_status": "ready"},
                        "acp:codex": {"status": "unavailable", "setup_status": "unauthenticated", "auth_methods": []}
                    }),
                    ..Default::default()
                };
                panel.rebuild_rows();
                assert_eq!(panel.rows[0].status, "Installed · Checking sign-in…");
                assert!(panel.rows[2].methods.is_some());
                assert!(!panel.loading());

                // ACP sign-in Phase::Checking defers catalog probes in check_harnesses.
                v.harnesses = Some(panel);
                let epoch = v.harnesses.as_ref().unwrap().epoch;
                v.open_acp_sign_in(epoch, "codex", w, cx);
                v.acp_sign_in.as_mut().unwrap().phase = acp_sign_in::Phase::Checking;
                v.check_harnesses(false, cx);
                assert!(v.harnesses.as_ref().unwrap().catalog.is_none());
                assert!(!v.acp_sign_in.as_ref().unwrap().is_stale());
                v.acp_sign_in = None;

                // Closing during an active harness write is allowed and outcome surfaces on reopen.
                v.harness_write.saving = true;
                let epoch = v.harnesses.as_ref().unwrap().epoch;
                v.close_harnesses(epoch, w, cx);
                assert!(v.harnesses.is_none());
                v.harness_write.saving = false;
                v.harness_write.notice = Some(SAVED);
                v.open_settings(w, cx);
                v.open_harnesses(w, cx);
                assert_eq!(v.harnesses.as_ref().unwrap().notice, Some(SAVED));
                assert!(v.harness_write.notice.is_none());
                for provider in [Provider::Codex, Provider::Claude] {
                    v.open_auth(provider, w, cx);
                    assert!(v.auth.as_ref().unwrap().provider == provider);
                    v.close_auth(w, cx);
                    assert!(v.panel_is(crate::Panel::Settings));
                    v.open_harnesses(w, cx);
                }
                v.close_harnesses(v.harnesses.as_ref().unwrap().epoch, w, cx);
                assert!(v.panel_is(crate::Panel::Settings));
            });
        });
    }
}
