//! Read the workspace choices together. A workspace edit can change the effective chat
//! model without changing the chat's own revision.
use super::*;
use spark_common::agent_settings::{HarnessIdentity, is_acp_harness_default_model};

#[derive(Clone, Default, Deserialize)]
pub(super) struct Model {
    pub provider: String,
    pub id: String,
    pub display: String,
    pub supported_reasoning_efforts: Vec<String>,
    pub default_reasoning_effort: Option<String>,
    pub supported_reasoning_summaries: Vec<String>,
    pub supported_service_tiers: Vec<String>,
    pub reasoning_unverified: bool,
}

#[derive(Deserialize)]
pub(super) struct ModelDiscovery {
    pub models: Vec<Model>,
    pub providers: HashMap<String, Value>,
}

impl ModelDiscovery {
    pub fn supports(&self, choice: &ModelSettings) -> bool {
        self.find(choice).is_some_and(|m| {
            choice
                .reasoning_effort
                .as_ref()
                .is_none_or(|e| m.supported_reasoning_efforts.contains(e))
        })
    }

    // Discovery lists suggestions for native CLIs, but is authoritative for
    // ACP and for the controls offered on a listed model.
    pub(super) fn supports_custom(&self, choice: &ModelSettings) -> bool {
        let (Some(provider @ ("codex" | "claude-code")), Some(id)) =
            (choice.provider.as_deref(), choice.model.as_deref())
        else {
            return false;
        };
        let folded = id.to_lowercase();
        !id.is_empty()
            && id == id.trim()
            && !id.starts_with('-')
            // Preserve spelling (including combining marks) but reject hidden
            // separators and directional formatting that can disguise the ID.
            && !id.chars().any(|c| c.is_control() || (c != ' ' && c.is_whitespace())
                || matches!(c, '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}'
                    | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'))
            && !is_acp_harness_default_model(id)
            && self
                .providers
                .get(provider)
                .is_some_and(|s| s["status"] == "available")
            && !self
                .models
                .iter()
                .any(|m| m.provider == provider && m.id.to_lowercase() == folded)
            && choice.validate().is_ok()
    }

    pub fn find(&self, choice: &ModelSettings) -> Option<&Model> {
        let provider = HarnessIdentity::parse(choice.provider.as_deref()?)
            .ok()??
            .selector();
        if self.providers.get(&provider)?["status"] != "available" {
            return None;
        }
        let id = choice
            .model
            .as_deref()
            .filter(|id| !is_acp_harness_default_model(id))
            .unwrap_or_default();
        // A blank Claude catalog entry cannot be saved. Only ACP can
        // advertise a harness default in place of a concrete model ID.
        if id.trim().is_empty() && !HarnessIdentity::is_acp(&provider) {
            return None;
        }
        self.models
            .iter()
            .find(|m| m.provider == provider && m.id == id)
    }
}

#[derive(Debug, Deserialize, Clone, PartialEq)]
pub(super) struct ModelSettingsView {
    pub revision: String,
    pub stored: Option<ModelSettings>,
    pub effective: Option<ModelSettings>,
    pub source: String,
    #[serde(default)]
    pub validation_errors: Vec<String>,
}

impl ModelSettingsView {
    pub(super) fn confirms(&self, group: &ModelSettings) -> bool {
        self.source == "conversation"
            && self.stored.as_ref() == Some(group)
            && self.effective == self.stored
            && self.validation_errors.is_empty()
    }

    pub async fn read(request: reqwest::RequestBuilder, workspace: bool) -> Result<Self> {
        Self::parse(api::json(request).await?, workspace)
    }

    fn parse(mut data: Value, workspace: bool) -> Result<Self> {
        let scope = if workspace {
            "workspace"
        } else {
            "conversation"
        };
        ensure!(
            data["models"]["scope"] == scope,
            "Unexpected model settings scope"
        );
        Ok(serde_json::from_value(data["models"].take())?)
    }

    // Both workspace sections must come from the same document. Missing keys
    // must never be interpreted as a deliberate null (utility inference off).
    fn utility(data: &Value) -> Option<Self> {
        let value = data.get("utility_models")?;
        let view: Self = serde_json::from_value(value.clone()).ok()?;
        if value["scope"] != "workspace"
            || view.source != "workspace"
            || data["models"]["scope"] != "workspace"
            || view.revision.trim().is_empty()
            || data["models"]["revision"] != view.revision
            || value["validation_errors"] != json!([])
            || value.get("stored")? != &json!(view.stored)
            || value.get("effective")? != &value["stored"]
        {
            return None;
        }
        if let Some(group) = &view.stored {
            group.validate().ok()?;
            // Older API clients could store an ACP choice. Permit replacing it or
            // turning it off, but never offer it for new utility work.
            let provider = group.provider.as_deref()?;
            let harness = HarnessIdentity::parse(provider).ok()??;
            if harness.selector() != provider
                || (!matches!(harness, HarnessIdentity::Acp(_))
                    && is_acp_harness_default_model(group.model.as_deref()?))
            {
                return None;
            }
        }
        Some(view)
    }

    // A delayed GET may itself predate a change already received over SSE.
    pub(super) fn matches_current(&self, fetched: &Self, live: Option<&Self>) -> bool {
        self == fetched && live == Some(self)
    }

    pub async fn check_current(
        &self,
        request: reqwest::RequestBuilder,
        this: &gpui::WeakEntity<Spark>,
        cx: &mut gpui::AsyncWindowContext,
    ) -> Result<()> {
        let fetched = Self::read(request, false).await?;
        let current = this.update(cx, |view, _| {
            self.matches_current(&fetched, view.chat_model.as_ref())
                && !view.disconnected
                && view.settings_task.is_none()
                && view.model_list.is_none()
                && view
                    .picker
                    .as_ref()
                    .is_some_and(|p| p.can_save(view.discovery.as_ref()))
        })?;
        ensure!(
            current,
            "Chat or model settings changed. Review the current choice before retrying."
        );
        Ok(())
    }

    fn label(&self, workspace: bool) -> String {
        let Some(group) = self.effective.as_ref().or(self.stored.as_ref()) else {
            return if workspace {
                "Workspace default · None"
            } else {
                "Choose model"
            }
            .into();
        };
        let scope = if workspace {
            "Workspace default"
        } else if self.stored.is_none() {
            "Inherited"
        } else {
            "This chat"
        };
        format!("{scope} · {}", choice_label(group))
    }
}

pub(super) fn choice_label(group: &ModelSettings) -> String {
    let provider = group.provider.as_deref().unwrap_or("Unknown");
    let model = group.model.as_deref().unwrap_or("Harness default");
    let effort = group
        .reasoning_effort
        .as_deref()
        .unwrap_or("default effort");
    format!("{provider}/{model} · {effort}")
}

const UNCONFIRMED: &str = "Utility model change unconfirmed. Check settings before retrying.";
const REOPEN: &str = "Model settings changed. Reopen the picker to review the current choice.";

impl Spark {
    pub(super) fn model_ready(&self) -> bool {
        let Some(chat) = self
            .chat_model
            .as_ref()
            .filter(|c| c.validation_errors.is_empty())
        else {
            return false;
        };
        let Some(choice) = &chat.effective else {
            return false;
        };
        self.discovery
            .as_ref()
            .is_some_and(|d| d.supports(choice) || d.supports_custom(choice))
    }

    fn model_view(&self, scope: PickerScope) -> Option<&ModelSettingsView> {
        match scope {
            PickerScope::Workspace => self.workspace_model.as_ref(),
            PickerScope::Utility => self.utility_model.as_ref(),
            PickerScope::Chat => self.chat_model.as_ref(),
        }
    }

    pub(super) fn load_settings(&mut self, cx: &mut Context<Self>) {
        let workspace = self.api.settings(None);
        let chat = self
            .selected()
            .map(|(id, c)| self.api.settings(Some((id, &c.project_path))));
        // Replacing the task cancels late reads on navigation or a newer live event.
        self.settings_task = Some(cx.spawn(async move |this, cx| {
            let data = api::json(workspace).await;
            let utility = data.as_ref().ok().and_then(ModelSettingsView::utility);
            let default = data.and_then(|data| ModelSettingsView::parse(data, true));
            let current = match chat {
                Some(request) => ModelSettingsView::read(request, false).await.map(Some),
                None => Ok(None),
            };
            let _ = this.update(cx, |view, cx| {
                view.settings_task = None;
                if default.is_err() || current.is_err() {
                    view.error.get_or_insert_with(|| {
                        "Could not read model settings. Reload to check again.".into()
                    });
                }
                view.workspace_model = default.ok();
                view.chat_model = current.ok().flatten();
                view.utility_model = utility;
                if !view.sending
                    && let Some(picker) = &view.picker
                    && picker.scope != PickerScope::Utility
                    && view.model_view(picker.scope) != Some(&picker.original)
                {
                    view.close_models(cx);
                    view.error.get_or_insert_with(|| REOPEN.into());
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn load_models(&mut self, refresh: bool, cx: &mut Context<Self>) {
        if self.selected().is_none() && self.picker.is_none() {
            return;
        }
        // harness.checked does not identify the work area. Defer competing
        // project probes until the sign-in check has read the workspace result.
        if let Some(s) = &mut self.acp_sign_in
            && s.phase == acp_sign_in::Phase::Checking
        {
            if !refresh {
                return;
            }
            s.invalidate();
        }
        let path = if self
            .picker
            .as_ref()
            .is_some_and(|p| p.scope != PickerScope::Chat)
        {
            None
        } else {
            self.selected().map(|(_, c)| c.project_path.as_str())
        };
        let request = self.api.models(path, refresh);
        self.model_list = Some(cx.spawn(async move |this, cx| {
            let result = api::json(request)
                .await
                .and_then(|data| Ok(serde_json::from_value(data)?));
            let _ = this.update(cx, |view, cx| {
                if result.is_err() {
                    view.error.get_or_insert_with(|| {
                        "Could not list models. Reload to check again.".into()
                    });
                }
                view.discovery = result.ok();
                view.model_list = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn model_label(&self, scope: PickerScope) -> String {
        let settings = self.model_view(scope);
        if scope == PickerScope::Utility {
            return match settings {
                Some(view) => match &view.stored {
                    Some(group)
                        if group
                            .provider
                            .as_deref()
                            .is_some_and(HarnessIdentity::is_acp) =>
                    {
                        "Utility model · Unsupported ACP".into()
                    }
                    Some(group) => format!("Utility model · {}", choice_label(group)),
                    None => "Utility model · Off".into(),
                },
                None if self.settings_task.is_some() => "Utility model · Checking…".into(),
                None => "Utility model · Unavailable".into(),
            };
        }
        let workspace = scope == PickerScope::Workspace;
        let mut label = settings
            .map(|s| s.label(workspace))
            .unwrap_or_else(|| "Checking settings…".into());
        if !workspace
            && settings.is_some_and(|s| s.effective.is_some() || !s.validation_errors.is_empty())
            && !self.model_ready()
        {
            label = format!(
                "{} · {label}",
                if self.model_list.is_some() {
                    "Checking"
                } else {
                    "Unavailable"
                }
            );
        }
        label
    }

    pub(super) fn model_button(&self, scope: PickerScope, cx: &mut Context<Self>) -> Button {
        let label = self.model_label(scope);
        Button::new(match scope {
            PickerScope::Workspace => "workspace-model",
            PickerScope::Utility => "utility-model",
            PickerScope::Chat => "choose-model",
        })
        .small()
        .ghost()
        .flex_initial()
        .min_w_24()
        .disabled(self.models_locked(scope))
        .accessibility_label(label.clone())
        .child(div().min_w_0().truncate().child(label))
        .on_click(cx.listener(move |view, _, window, cx| view.open_models(scope, window, cx)))
    }

    pub(super) fn models_locked(&self, scope: PickerScope) -> bool {
        self.sending
            || self.disconnected
            || self.picker.is_some()
            || self.model_view(scope).is_none()
            || self.settings_task.is_some()
            || (scope == PickerScope::Chat
                && self.selected().is_some_and(|(id, c)| {
                    c.running
                        || !self.draft_available(c)
                        || c.registration.is_some() && self.drafts[id].attachments.pending()
                }))
    }

    pub(super) fn open_models(
        &mut self,
        scope: PickerScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.models_locked(scope)
            && let Some(settings) = self.model_view(scope)
        {
            let mut picker = ModelPicker::new(scope, settings);
            let search = cx.new(|cx| {
                InputState::new(window, cx).placeholder("Search models or enter a custom ID")
            });
            cx.subscribe(&search, |_, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            })
            .detach();
            picker.search = Some(search);
            self.favorites.reload(&self.api);
            self.picker = Some(picker);
            if self.error.as_deref() == Some(REOPEN)
                || (scope == PickerScope::Utility && self.error.as_deref() == Some(UNCONFIRMED))
            {
                self.error = None;
            }
            self.picker_focus.focus(window, cx);
            if scope != PickerScope::Chat {
                self.discovery = None;
            }
            self.load_models(false, cx);
        }
    }

    pub(super) fn close_models(&mut self, cx: &mut Context<Self>) {
        if self
            .picker
            .take()
            .is_some_and(|p| p.scope != PickerScope::Chat)
        {
            self.discovery = None;
            self.model_list = None;
            if !self.disconnected && self.selected().is_some() {
                self.load_models(false, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn patch_chat_model(
        &self,
        id: &str,
        path: &str,
        revision: &str,
        group: Option<&ModelSettings>,
    ) -> reqwest::RequestBuilder {
        self.api.patch_settings(json!({
            "section":"conversation_models","expected_revision":revision,
            "value":{"conversation_id":id, "project_path":path,"model_settings":group}
        }))
    }

    pub(super) fn save_model(
        &mut self,
        group: Option<ModelSettings>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(picker) = &self.picker else { return };
        let scope = picker.scope;
        if self.sending
            || self.disconnected
            || self.settings_task.is_some()
            || self.model_view(scope) != Some(&picker.original)
        {
            return;
        }
        if (scope == PickerScope::Utility || group.is_some())
            && (group != picker.draft
                || self.model_list.is_some()
                || !picker.can_save(self.discovery.as_ref()))
        {
            return;
        }
        let mut inherited = None;
        let mut blank = None;
        let revision = picker.original.revision.clone();
        let request = match scope {
            PickerScope::Utility => self.api.patch_settings(json!({
                "section": "utility_models",
                "expected_revision": &revision,
                "value": &group,
            })),
            PickerScope::Workspace => self.api.patch_settings(json!({
                "section": "models",
                "expected_revision": &revision,
                "value": &group,
            })),
            PickerScope::Chat => {
                let Some((id, c)) = self.selected() else {
                    return;
                };
                if !self.draft_available(c) {
                    return;
                }
                if let Some(stamp) = &c.registration {
                    blank = Some((
                        self.api.clone(),
                        id.to_owned(),
                        c.project_path.clone(),
                        stamp.clone(),
                    ));
                }
                // The chat revision alone cannot detect a newly inherited default.
                if picker.original.stored.is_none() {
                    inherited = Some((
                        picker.original.clone(),
                        self.api.settings(Some((id, &c.project_path))),
                    ));
                }
                self.patch_chat_model(id, &c.project_path, &revision, group.as_ref())
            }
        };
        self.sending = true;
        self.error = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = async {
                if let Some((api, _, path, stamp)) = &blank {
                    api.check_project(path, stamp).await?;
                }
                if let Some((expected, settings)) = inherited {
                    expected.check_current(settings, &this, cx).await?;
                }
                if let Some((_, id, _, stamp)) = &blank {
                    ensure!(
                        this.update(cx, |v, _| v.active.as_ref() == Some(id)
                            && v.blank_current(id, stamp)
                            && v.chat_model.as_ref().is_some_and(|m| m.revision == "0")
                            && v.settings_task.is_none())?,
                        "Draft changed."
                    );
                }
                if scope == PickerScope::Utility {
                    let data = api::json(request).await?;
                    let ack = ModelSettingsView::utility(&data);
                    ensure!(
                        ack.is_some_and(|ack| ack.stored == group && ack.revision != revision),
                        UNCONFIRMED
                    );
                } else {
                    let ack =
                        ModelSettingsView::read(request, scope == PickerScope::Workspace).await?;
                    ensure!(ack.stored == group, "Unexpected saved model");
                }
                Ok::<_, anyhow::Error>(())
            }
            .await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.sending = false;
                view.close_models(cx);
                if !view.overview.open
                    && view.selected().is_none()
                    && let Some(id) = view.first_chat()
                {
                    view.select(id, window, cx);
                }
                if let Err(error) = result {
                    view.error = Some(if scope == PickerScope::Utility {
                        UNCONFIRMED.into()
                    } else if blank.is_some() {
                        "Model change not confirmed. Check this draft and project.".into()
                    } else {
                        format!("Model change not confirmed. {error}")
                    });
                }
                // Never apply the acknowledgement over newer live settings.
                if !view.disconnected {
                    view.load_settings(cx);
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_native_choices_need_an_available_provider_and_cannot_bypass_listed_efforts() {
        let mut discovery = ModelDiscovery {
            models: vec![Model {
                provider: "codex".into(),
                id: "Birch".into(),
                supported_reasoning_efforts: vec!["low".into()],
                ..Default::default()
            }],
            providers: ["codex", "claude-code", "acp:codex"]
                .map(|p| (p.into(), json!({"status":"available"})))
                .into(),
        };
        let choice = |provider: &str, model: &str| ModelSettings {
            provider: Some(provider.into()),
            model: Some(model.into()),
            reasoning_effort: Some("high".into()),
            ..Default::default()
        };
        for id in [
            "Slate-32[1m]",
            "Pine/北",
            "Cafe\u{301}/Elm",
            "जंगल/1",
            "Café Peak [1m]",
            "مكتبة/ألف",
        ] {
            assert!(discovery.supports_custom(&choice("claude-code", id)));
        }
        assert!(!discovery.supports_custom(&choice("acp:codex", "Maple")));
        for id in [
            "",
            " two words",
            "ab\u{200b}cd",
            "foo\nbar",
            "-flag",
            "a\u{202e}b",
            "Birch",
            "birch",
            spark_common::agent_settings::ACP_HARNESS_DEFAULT_MODEL,
        ] {
            let invalid = choice("codex", id);
            assert!(!discovery.supports(&invalid) && !discovery.supports_custom(&invalid));
        }
        let saved = choice("codex", "Maple/Field.V2");
        assert!(discovery.supports_custom(&saved));
        discovery
            .providers
            .insert("codex".into(), json!({"status":"checking"}));
        assert!(!discovery.supports_custom(&saved));
    }

    #[test]
    fn utility_requires_an_explicit_complete_selection_at_the_workspace_revision() {
        let mut data = json!({
            "models": {"scope": "workspace", "revision": "one"},
            "utility_models": {"scope": "workspace", "source": "workspace", "revision": "one",
                "stored": null, "effective": null, "validation_errors": []}
        });
        let read = ModelSettingsView::utility;
        assert!(read(&data).unwrap().stored.is_none());
        for key in ["stored", "effective", "validation_errors"] {
            let mut missing = data.clone();
            missing["utility_models"]
                .as_object_mut()
                .unwrap()
                .remove(key);
            assert!(read(&missing).is_none());
        }
        let group = ModelSettings {
            provider: Some("codex".into()),
            model: Some("custom".into()),
            service_tier: Some("fast".into()),
            ..Default::default()
        };
        data["utility_models"]["stored"] = json!(group);
        assert!(read(&data).is_none());
        data["utility_models"]["effective"] = json!(group);
        assert_eq!(read(&data).unwrap().stored, Some(group));
        for (key, value) in [
            ("scope", json!("conversation")),
            ("source", json!("conversation")),
            ("revision", json!("other")),
            ("validation_errors", json!(["invalid"])),
        ] {
            let mut bad = data.clone();
            bad["utility_models"][key] = value;
            assert!(read(&bad).is_none());
        }
        for model in [json!(null), json!(""), json!("   ")] {
            for key in ["stored", "effective"] {
                data["utility_models"][key]["model"] = model.clone();
            }
            assert!(read(&data).is_none());
        }
    }

    #[test]
    fn an_inherited_change_invalidates_a_pending_action_even_at_the_same_chat_revision() {
        let inherited = |effort| {
            serde_json::from_value::<ModelSettingsView>(json!({
                "revision":"4", "source":"workspace", "stored":null,
                "effective":{"provider":"codex","model":"ridge","reasoning_effort":effort}
            }))
            .unwrap()
        };
        let shown = inherited("high");
        let changed = inherited("low");
        assert!(shown.matches_current(&shown, Some(&shown)));
        assert!(!shown.matches_current(&changed, Some(&shown)));
        assert!(!shown.matches_current(&shown, Some(&changed)));
        assert!(!shown.matches_current(&shown, None));
        let (turn, _, _) = Draft::default().turn("/atlas", "Which trail?", None);
        assert_eq!(
            turn,
            json!({"project_path":"/atlas", "message":"Which trail?"})
        );
    }

    #[cfg(not(target_family = "wasm"))]
    mod utility_save_tests {
        use super::*;
        use std::sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        };
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        fn utility_doc(rev: &str, stored: Option<&ModelSettings>) -> Value {
            json!({
                "models": {
                    "scope": "workspace",
                    "source": "workspace",
                    "revision": rev,
                    "stored": null,
                    "effective": null,
                    "validation_errors": []
                },
                "utility_models": {
                    "scope": "workspace",
                    "source": "workspace",
                    "revision": rev,
                    "stored": stored,
                    "effective": stored,
                    "validation_errors": []
                }
            })
        }

        fn utility_view(rev: &str, stored: Option<ModelSettings>) -> ModelSettingsView {
            ModelSettingsView::utility(&utility_doc(rev, stored.as_ref())).unwrap()
        }

        fn native_discovery() -> ModelDiscovery {
            ModelDiscovery {
                models: vec![Model {
                    provider: "codex".into(),
                    id: "gpt-5".into(),
                    display: "GPT-5".into(),
                    ..Default::default()
                }],
                providers: HashMap::from([("codex".into(), json!({"status": "available"}))]),
            }
        }

        fn choice(model: &str) -> ModelSettings {
            ModelSettings {
                provider: Some("codex".into()),
                model: Some(model.into()),
                ..Default::default()
            }
        }

        fn http_response(status: &str, body: &str) -> String {
            format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
        }

        fn start_stub(
            rt: &tokio::runtime::Runtime,
            handler: impl Fn(String, String) -> futures_util::future::BoxFuture<'static, String>
            + Send
            + Sync
            + 'static,
        ) -> std::net::SocketAddr {
            let handler = Arc::new(handler);
            let listener = rt
                .block_on(tokio::net::TcpListener::bind(("127.0.0.1", 0)))
                .unwrap();
            let addr = listener.local_addr().unwrap();
            rt.spawn(async move {
                while let Ok((mut stream, _)) = listener.accept().await {
                    let handler = handler.clone();
                    tokio::spawn(async move {
                        let mut buf = vec![0u8; 8192];
                        let n = stream.read(&mut buf).await.unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let mut parts = req.lines().next().unwrap_or_default().split_whitespace();
                        let method = parts.next().unwrap_or_default().to_owned();
                        let target = parts.next().unwrap_or_default().to_owned();
                        let reply = handler(method, target).await;
                        let _ = stream.write_all(reply.as_bytes()).await;
                        let _ = stream.shutdown().await;
                    });
                }
            });
            addr
        }

        fn pump_until(
            window: &mut gpui::VisualTestContext,
            mut done: impl FnMut(&mut gpui::VisualTestContext) -> bool,
        ) {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            loop {
                window.run_until_parked();
                if done(window) {
                    return;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "Timed out waiting for async GPUI state"
                );
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        #[gpui::test]
        fn rejected_utility_save_releases_recovery_when_chat_deletion_cancels_follow_up_read(
            cx: &mut gpui::TestAppContext,
        ) {
            let rt = tokio::runtime::Runtime::new().unwrap();
            let _guard = rt.enter();
            let log = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
            let patches = Arc::new(AtomicUsize::new(0));
            let hold_read = Arc::new(tokio::sync::Notify::new());
            let read_arrived = Arc::new(AtomicUsize::new(0));

            let log_s = log.clone();
            let patches_s = patches.clone();
            let hold_s = hold_read.clone();
            let arrived_s = read_arrived.clone();
            let addr = start_stub(&rt, move |method, target| {
                let log = log_s.clone();
                let patches = patches_s.clone();
                let hold = hold_s.clone();
                let arrived = arrived_s.clone();
                Box::pin(async move {
                    log.lock().unwrap().push((method.clone(), target.clone()));
                    if method == "PATCH" && target == "/workspace/api/settings" {
                        patches.fetch_add(1, Ordering::SeqCst);
                        http_response("500 Internal Server Error", r#"{"detail":"rejected"}"#)
                    } else if method == "GET" && target.starts_with("/workspace/api/settings") {
                        arrived.fetch_add(1, Ordering::SeqCst);
                        hold.notified().await;
                        http_response("200 OK", &utility_doc("rev-1", None).to_string())
                    } else {
                        http_response(
                            "503 Service Unavailable",
                            r#"{"detail":"stream unavailable"}"#,
                        )
                    }
                })
            });

            cx.background_executor.allow_parking();
            cx.update(gpui_component::init);
            let window = cx.add_empty_window();
            let spark = window.update(|w, cx| {
                let app = cx.new(|cx| Spark::new(Api::loopback(addr), w, cx));
                app.update(cx, |v, cx| {
                    // Start from a connected state with an active chat and open Utility picker.
                    v.live = None;
                    v.disconnected = false;
                    v.error = None;
                    v.overview.open = true;
                    v.active = Some("chat-1".into());
                    v.chats.insert(
                        "chat-1".into(),
                        Chat {
                            title: "Test chat".into(),
                            project_path: "/atlas".into(),
                            ..Default::default()
                        },
                    );
                    let original = utility_view("rev-1", None);
                    v.utility_model = Some(original.clone());
                    v.discovery = Some(native_discovery());
                    let mut picker = ModelPicker::new(PickerScope::Utility, &original);
                    picker.draft = Some(choice("gpt-5"));
                    v.picker = Some(picker);
                    v.save_model(Some(choice("gpt-5")), w, cx);
                    assert!(v.sending);
                });
                app
            });

            // Wait until the rejected PATCH finishes and starts the held follow-up GET /settings.
            pump_until(window, |_| read_arrived.load(Ordering::SeqCst) == 1);
            // Completion must already have released sending even while the follow-up read is held.
            spark.read_with(window, |v, _| {
                assert!(!v.sending);
                assert!(v.settings_task.is_some());
                assert!(v.picker.is_none());
                assert_eq!(v.error.as_deref(), Some(UNCONFIRMED));
            });

            // Delete the selected chat while the follow-up read is held, forcing reconnect -> 503.
            window.update(|w, cx| {
                spark.update(cx, |v, cx| {
                    v.receive(
                        json!({
                            "type": "conversations.changes",
                            "payload": {
                                "generation": "1",
                                "watermark": "2",
                                "rows": [{
                                    "id": "chat-1",
                                    "conversation_id": "chat-1",
                                    "revision": "2",
                                    "kind": "conversation",
                                    "deleted": true,
                                    "payload": null
                                }]
                            }
                        }),
                        w,
                        cx,
                    )
                    .unwrap();
                });
            });

            pump_until(window, |window| {
                spark.read_with(window, |v, _| v.disconnected)
            });
            spark.read_with(window, |v, _| {
                assert!(v.disconnected);
                // Both recovery controls (Reload and Overview Refresh) are gated on sending/action_pending.
                assert!(!v.sending);
                assert!(!v.action_pending);
                assert!(v.settings_task.is_none());
            });
            assert_eq!(patches.load(Ordering::SeqCst), 1);
            // No preliminary GET /settings before the PATCH.
            let recorded = log.lock().unwrap();
            let first_settings = recorded
                .iter()
                .find(|(_, path)| path.starts_with("/workspace/api/settings"))
                .unwrap();
            assert_eq!(first_settings.0, "PATCH");
            hold_read.notify_waiters();
        }

        #[gpui::test]
        fn utility_save_does_not_overwrite_newer_live_settings_and_keeps_uncertain_errors(
            cx: &mut gpui::TestAppContext,
        ) {
            let rt = tokio::runtime::Runtime::new().unwrap();
            let _guard = rt.enter();
            let patch_arrived = Arc::new(AtomicUsize::new(0));
            let release_patch = Arc::new(tokio::sync::Notify::new());
            let phase = Arc::new(AtomicUsize::new(0));
            let patch_arrived_s = patch_arrived.clone();
            let release_patch_s = release_patch.clone();
            let phase_s = phase.clone();
            let group_a = choice("gpt-5");
            let group_b = choice("claude-sonnet");
            let group_a_s = group_a.clone();
            let group_b_s = group_b.clone();

            let addr = start_stub(&rt, move |method, target| {
                let arrived = patch_arrived_s.clone();
                let release = release_patch_s.clone();
                let phase = phase_s.clone();
                let group_a = group_a_s.clone();
                let group_b = group_b_s.clone();
                Box::pin(async move {
                    if phase.load(Ordering::SeqCst) == 0 {
                        if method == "PATCH" && target == "/workspace/api/settings" {
                            arrived.fetch_add(1, Ordering::SeqCst);
                            release.notified().await;
                            http_response(
                                "200 OK",
                                &utility_doc("rev-2", Some(&group_a)).to_string(),
                            )
                        } else if method == "GET" && target.starts_with("/workspace/api/settings") {
                            http_response(
                                "200 OK",
                                &utility_doc("rev-3", Some(&group_b)).to_string(),
                            )
                        } else {
                            http_response("503 Service Unavailable", "{}")
                        }
                    } else if method == "PATCH" && target == "/workspace/api/settings" {
                        // Unchanged revision must be treated as unconfirmed.
                        http_response("200 OK", &utility_doc("rev-3", Some(&group_a)).to_string())
                    } else {
                        http_response("500 Internal Server Error", r#"{"detail":"read failed"}"#)
                    }
                })
            });

            cx.background_executor.allow_parking();
            cx.update(gpui_component::init);
            let window = cx.add_empty_window();
            let spark = window.update(|w, cx| {
                let app = cx.new(|cx| Spark::new(Api::loopback(addr), w, cx));
                app.update(cx, |v, cx| {
                    v.live = None;
                    v.disconnected = false;
                    v.error = None;
                    v.overview.open = true;
                    let original = utility_view("rev-1", None);
                    v.utility_model = Some(original.clone());
                    v.discovery = Some(native_discovery());
                    let mut picker = ModelPicker::new(PickerScope::Utility, &original);
                    picker.draft = Some(group_a.clone());
                    v.picker = Some(picker);
                    v.save_model(Some(group_a.clone()), w, cx);
                    assert!(v.sending);
                });
                app
            });

            pump_until(window, |_| patch_arrived.load(Ordering::SeqCst) == 1);
            // Newer live settings arrive while the PATCH is still in flight.
            let newer = utility_view("rev-3", Some(group_b.clone()));
            window.update(|_, cx| {
                spark.update(cx, |v, _| v.utility_model = Some(newer.clone()));
            });
            release_patch.notify_waiters();

            pump_until(window, |window| {
                spark.read_with(window, |v, _| !v.sending && v.settings_task.is_none())
            });
            spark.read_with(window, |v, _| {
                assert!(v.picker.is_none());
                assert!(v.error.is_none());
                assert_eq!(v.utility_model, Some(newer.clone()));
            });

            // Phase 2: unchanged-revision ACK plus failing follow-up read must keep UNCONFIRMED visible.
            phase.store(1, Ordering::SeqCst);
            window.update(|w, cx| {
                spark.update(cx, |v, cx| {
                    v.discovery = Some(native_discovery());
                    let mut picker = ModelPicker::new(PickerScope::Utility, &newer);
                    picker.draft = Some(group_a.clone());
                    v.picker = Some(picker);
                    v.save_model(Some(group_a.clone()), w, cx);
                    assert!(v.sending);
                });
            });
            pump_until(window, |window| {
                spark.read_with(window, |v, _| !v.sending && v.settings_task.is_none())
            });
            spark.read_with(window, |v, _| {
                assert!(v.picker.is_none());
                assert_eq!(v.error.as_deref(), Some(UNCONFIRMED));
            });

            // Existing guard conditions refuse stale/mismatched/busy Utility saves without sending.
            window.update(|w, cx| {
                spark.update(cx, |v, cx| {
                    let stale_base = utility_view("rev-old", None);
                    v.utility_model = Some(newer.clone());
                    let mut picker = ModelPicker::new(PickerScope::Utility, &stale_base);
                    picker.draft = Some(group_a.clone());
                    v.picker = Some(picker);
                    v.save_model(Some(group_a.clone()), w, cx);
                    assert!(!v.sending);

                    let mut picker = ModelPicker::new(PickerScope::Utility, &newer);
                    picker.draft = Some(group_a.clone());
                    v.picker = Some(picker);
                    v.save_model(None, w, cx);
                    assert!(!v.sending);

                    v.disconnected = true;
                    v.save_model(Some(group_a.clone()), w, cx);
                    assert!(!v.sending);
                });
            });
        }
    }
}
