//! Workspace discovery. Only a currently detected program can become a new registration.
use super::*;
use auth::{Action, Provider};
use spark_common::agent_settings::validate_harness_id;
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
    pub rows: Vec<Row>,
    pub review: Option<Review>,
    pub notice: Option<&'static str>,
    accounts: [&'static str; 2],
    agents: Option<Agents>,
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
struct Agents {
    revision: String,
    acp_harnesses: BTreeMap<String, Value>,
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

impl Agents {
    fn parse(mut data: Value) -> Option<Self> {
        let view: Self = serde_json::from_value(data["agents"].take()).ok()?;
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

    async fn read(api: &Api) -> Option<Self> {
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

    // Build the single-ID patch and the complete registration map expected back.
    fn patch(&mut self, review: &Review) -> Option<Value> {
        let id = &review.id;
        let registration = if review.command.is_some() {
            let d = self.detected(id)?;
            let value = json!({"name":d.name, "executable":d.executable, "args":d.args,
                "env":{}, "permission_policy":if review.deny {"deny"} else {"allow"}});
            self.acp_harnesses
                .insert(id.clone(), json!({"registration":value,"error":null}));
            value
        } else {
            self.acp_harnesses.remove(id)?;
            Value::Null
        };
        Some(
            json!({"section":"acp_harness","expected_revision":self.revision,
            "value":{"id":id,"registration":registration}}),
        )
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
                capabilities,
            });
        }
        for d in &self.detected_acp_harnesses {
            rows.push(Row {
                id: d.id.clone(),
                name: d.name.clone(),
                kind: Kind::Detected,
                status: "Available to add".into(),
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

const UNCONFIRMED: &str = "Change unconfirmed. Check the registrations before trying again.";
const SAVED: &str = "Registration change saved.";
const CHANGED: &str = "Settings or detected programs changed. Review the list again.";

impl Spark {
    pub(super) fn open_harnesses(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.overview_visible() || self.sending || self.action_pending {
            return;
        }
        self.harnesses = Some(Panel::default());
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
                p.agents = next;
                p.accounts = accounts;
                p.notice = match (&p.agents, receipt) {
                    (None, None) => Some("Could not verify registrations. Recheck to try again."),
                    (_, Some(Err(msg))) => Some(msg),
                    (Some(now), Some(Ok(saved)))
                        if now.revision == saved.revision
                            && now.acp_harnesses == saved.acp_harnesses =>
                    {
                        Some(SAVED)
                    }
                    (_, Some(Ok(_))) => Some(UNCONFIRMED),
                    (_, None) if changed && p.notice == Some(SAVED) => None,
                    _ => p.notice,
                };
                v.check_harnesses(refresh, cx);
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
        if p.agents.is_none() || p.review.is_none() {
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
                    let patch = expected.patch(p.review.as_ref()?)?;
                    Some((patch, expected))
                })
                .ok()
                .flatten();
            let receipt = if let Some((patch, expected)) = change {
                api::json(api.patch_settings(patch))
                    .await
                    .ok()
                    .and_then(Agents::parse)
                    .filter(|a| {
                        a.revision != expected.revision && a.acp_harnesses == expected.acp_harnesses
                    })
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
}
