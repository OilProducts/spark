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

    fn confirm_utility(
        data: &Value,
        expected_revision: &str,
        group: &Option<ModelSettings>,
    ) -> Result<()> {
        ensure!(
            Self::utility(data)
                .is_some_and(|ack| &ack.stored == group && ack.revision != expected_revision),
            UNCONFIRMED
        );
        Ok(())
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
                && !view.settings_busy(PickerScope::Chat)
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

    pub(super) fn settings_busy(&self, scope: PickerScope) -> bool {
        match scope {
            PickerScope::Workspace | PickerScope::Utility => self.workspace_settings_task.is_some(),
            PickerScope::Chat => {
                self.workspace_settings_task.is_some() || self.chat_settings_task.is_some()
            }
        }
    }

    pub(super) fn load_settings(&mut self, cx: &mut Context<Self>) {
        self.load_workspace_settings(cx);
        self.load_chat_settings(cx);
    }

    pub(super) fn load_workspace_settings(&mut self, cx: &mut Context<Self>) {
        let workspace = self.api.settings(None);
        self.workspace_settings_epoch += 1;
        let epoch = self.workspace_settings_epoch;
        // Replacing the task cancels late reads on reconnect or a newer live event.
        self.workspace_settings_task = Some(cx.spawn(async move |this, cx| {
            let data = api::json(workspace).await;
            let utility = data.as_ref().ok().and_then(ModelSettingsView::utility);
            let default = data.and_then(|data| ModelSettingsView::parse(data, true));
            let _ = this.update(cx, |view, cx| {
                if view.workspace_settings_epoch != epoch {
                    return;
                }
                view.apply_workspace_settings(default, utility, cx);
            });
        }));
        cx.notify();
    }

    fn apply_workspace_settings(
        &mut self,
        default: Result<ModelSettingsView>,
        utility: Option<ModelSettingsView>,
        cx: &mut Context<Self>,
    ) {
        self.workspace_settings_task = None;
        if default.is_err() {
            self.error.get_or_insert_with(|| {
                "Could not read model settings. Reload to check again.".into()
            });
        }
        let previous = self.workspace_model.clone();
        self.workspace_model = default.ok();
        self.utility_model = utility;
        if !self.sending
            && let Some(picker) = &self.picker
            && picker.scope == PickerScope::Workspace
            && self.workspace_model.as_ref() != Some(&picker.original)
        {
            self.close_models(cx);
            self.error.get_or_insert_with(|| REOPEN.into());
        }
        // A workspace default change can update an inheriting chat even if a
        // chat switch read completed just before this workspace read returned.
        if self.workspace_model != previous
            && !self.disconnected
            && self.selected().is_some()
            && self.chat_settings_task.is_none()
            && self.chat_model.as_ref().is_some_and(|c| c.stored.is_none())
        {
            self.load_chat_settings(cx);
        }
        cx.notify();
    }

    pub(super) fn load_chat_settings(&mut self, cx: &mut Context<Self>) {
        let Some((id, c)) = self.selected() else {
            self.chat_settings_task = None;
            self.chat_model = None;
            return;
        };
        let request = self.api.settings(Some((id, &c.project_path)));
        let scope = self.active.clone();
        let epoch = self.chat_epoch;
        // Replacing the task cancels late reads on chat switch or a newer live event.
        self.chat_settings_task = Some(cx.spawn(async move |this, cx| {
            let current = ModelSettingsView::read(request, false).await;
            let _ = this.update(cx, |view, cx| {
                view.apply_chat_settings(scope, epoch, current, cx);
            });
        }));
        cx.notify();
    }

    pub(super) fn apply_chat_settings(
        &mut self,
        scope: Option<String>,
        epoch: u64,
        current: Result<ModelSettingsView>,
        cx: &mut Context<Self>,
    ) {
        if self.active != scope || self.chat_epoch != epoch {
            return;
        }
        self.chat_settings_task = None;
        if current.is_err() {
            self.error.get_or_insert_with(|| {
                "Could not read model settings. Reload to check again.".into()
            });
        }
        self.chat_model = current.ok();
        if !self.sending
            && let Some(picker) = &self.picker
            && picker.scope == PickerScope::Chat
            && self.chat_model.as_ref() != Some(&picker.original)
        {
            self.close_models(cx);
            self.error.get_or_insert_with(|| REOPEN.into());
        }
        cx.notify();
    }

    fn model_scope(&self) -> Option<String> {
        if self
            .picker
            .as_ref()
            .is_some_and(|p| p.scope != PickerScope::Chat)
        {
            None
        } else {
            self.selected().map(|(_, c)| c.project_path.clone())
        }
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
        let scope_path = self.model_scope();
        let request = self.api.models(scope_path.as_deref(), refresh);
        self.model_list = Some(cx.spawn(async move |this, cx| {
            let result = api::json(request)
                .await
                .and_then(|data| Ok(serde_json::from_value(data)?));
            let _ = this.update(cx, |view, cx| {
                if view.model_scope() != scope_path {
                    return;
                }
                if result.is_err() {
                    view.error.get_or_insert_with(|| {
                        "Could not list models. Reload to check again.".into()
                    });
                }
                view.discovery = result.ok();
                view.discovery_project = view.discovery.as_ref().map(|_| scope_path);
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
                None if self.settings_busy(PickerScope::Utility) => {
                    "Utility model · Checking…".into()
                }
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
            || self.settings_busy(scope)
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
            && let Some(settings) = self.model_view(scope).cloned()
        {
            self.leave_overlays(cx);
            let mut picker = ModelPicker::new(scope, &settings);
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
                self.discovery_project = None;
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
            self.discovery_project = None;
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
            || self.settings_busy(scope)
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
                            && !v.settings_busy(PickerScope::Chat))?,
                        "Draft changed."
                    );
                }
                if scope == PickerScope::Utility {
                    let data = api::json(request).await?;
                    ModelSettingsView::confirm_utility(&data, &revision, &group)?;
                } else {
                    let ack =
                        ModelSettingsView::read(request, scope == PickerScope::Workspace).await?;
                    ensure!(ack.stored == group, "Unexpected saved model");
                }
                Ok::<_, anyhow::Error>(())
            }
            .await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.finish_model_save(scope, blank.is_some(), result, window, cx);
            });
        })
        .detach();
    }

    fn finish_model_save(
        &mut self,
        scope: PickerScope,
        blank: bool,
        result: Result<()>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sending = false;
        self.close_models(cx);
        if self.page == BasePage::Chat
            && self.selected().is_none()
            && let Some(id) = self.first_chat()
        {
            self.select(id, window, cx);
        }
        if let Err(error) = result {
            self.error = Some(if scope == PickerScope::Utility {
                UNCONFIRMED.into()
            } else if blank {
                "Model change not confirmed. Check this draft and project.".into()
            } else {
                format!("Model change not confirmed. {error}")
            });
        }
        // Never apply the acknowledgement over newer live settings.
        if !self.disconnected {
            match scope {
                PickerScope::Utility => self.load_workspace_settings(cx),
                PickerScope::Workspace => self.load_settings(cx),
                PickerScope::Chat => self.load_chat_settings(cx),
            }
        }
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

    #[gpui::test]
    fn utility_save_completion_releases_window_independently_of_follow_up_read(
        cx: &mut gpui::TestAppContext,
    ) {
        let doc = |rev: &str, stored: Option<&ModelSettings>| {
            json!({
                "models": {"scope": "workspace", "source": "workspace", "revision": rev,
                    "stored": null, "effective": null, "validation_errors": []},
                "utility_models": {"scope": "workspace", "source": "workspace", "revision": rev,
                    "stored": stored, "effective": stored, "validation_errors": []}
            })
        };
        let view_of = |rev: &str, stored: Option<&ModelSettings>| {
            ModelSettingsView::utility(&doc(rev, stored)).unwrap()
        };
        let choice = |model: &str| ModelSettings {
            provider: Some("codex".into()),
            model: Some(model.into()),
            ..Default::default()
        };
        let group_a = choice("gpt-5");
        let group_b = choice("claude-sonnet");

        // Response validation requires both matching stored choice and a new revision.
        assert!(
            ModelSettingsView::confirm_utility(
                &doc("rev-2", Some(&group_a)),
                "rev-1",
                &Some(group_a.clone())
            )
            .is_ok()
        );
        assert!(ModelSettingsView::confirm_utility(&doc("rev-2", None), "rev-1", &None).is_ok());
        assert!(
            ModelSettingsView::confirm_utility(
                &doc("rev-1", Some(&group_a)),
                "rev-1",
                &Some(group_a.clone())
            )
            .is_err()
        );
        assert!(
            ModelSettingsView::confirm_utility(
                &doc("rev-2", Some(&group_b)),
                "rev-1",
                &Some(group_a.clone())
            )
            .is_err()
        );

        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let app = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            app.update(cx, |v, cx| {
                v.live = None;
                v.disconnected = false;
                v.error = None;
                v.page = BasePage::Overview;
                v.active = Some("chat-1".into());
                v.chats.insert(
                    "chat-1".into(),
                    Chat {
                        title: "Test chat".into(),
                        project_path: "/atlas".into(),
                        ..Default::default()
                    },
                );
                let original = view_of("rev-1", None);
                v.utility_model = Some(original.clone());
                v.discovery = Some(ModelDiscovery {
                    models: vec![Model {
                        provider: "codex".into(),
                        id: "gpt-5".into(),
                        ..Default::default()
                    }],
                    providers: [("codex".into(), json!({"status": "available"}))].into(),
                });

                // Guards refuse stale base, mismatched draft, or disconnected state before sending.
                let mut stale = ModelPicker::new(PickerScope::Utility, &view_of("rev-0", None));
                stale.draft = Some(group_a.clone());
                v.picker = Some(stale);
                v.save_model(Some(group_a.clone()), w, cx);
                assert!(!v.sending);

                let mut picker = ModelPicker::new(PickerScope::Utility, &original);
                picker.draft = Some(group_a.clone());
                v.picker = Some(picker);
                v.save_model(None, w, cx);
                assert!(!v.sending);

                // Rejected save completion releases sending immediately and starts a replaceable read.
                v.sending = true;
                v.finish_model_save(
                    PickerScope::Utility,
                    false,
                    Err(anyhow::anyhow!("500 rejected")),
                    w,
                    cx,
                );
                assert!(!v.sending);
                assert!(v.picker.is_none());
                assert!(v.workspace_settings_task.is_some());
                assert_eq!(v.error.as_deref(), Some(UNCONFIRMED));

                // A failing follow-up read must not clobber UNCONFIRMED.
                v.apply_workspace_settings(Err(anyhow::anyhow!("read failed")), None, cx);
                assert_eq!(v.error.as_deref(), Some(UNCONFIRMED));
                assert!(v.utility_model.is_none());
                v.load_workspace_settings(cx);
                assert!(v.workspace_settings_task.is_some());

                // Deleting the active chat cancels the pending read via reconnect; a subsequent
                // stream failure must leave Reload and Overview Refresh enabled.
                v.receive(
                    json!({"type": "conversations.changes", "payload": {
                        "generation": "1", "watermark": "2", "rows": [{
                            "id": "chat-1", "conversation_id": "chat-1", "revision": "2",
                            "kind": "conversation", "deleted": true, "payload": null
                        }]
                    }}),
                    w,
                    cx,
                )
                .unwrap();
                assert!(v.workspace_settings_task.is_none());
                v.live = None;
                v.disconnected = true;
                v.error = Some("503 stream failed".into());
                assert!(!v.sending && !v.action_pending);

                // Successful save completion never overwrites newer live utility settings.
                let newer = view_of("rev-3", Some(&group_b));
                v.disconnected = false;
                v.error = None;
                v.utility_model = Some(newer.clone());
                v.picker = Some(ModelPicker::new(PickerScope::Utility, &original));
                v.sending = true;
                v.finish_model_save(PickerScope::Utility, false, Ok(()), w, cx);
                assert!(!v.sending);
                assert!(v.picker.is_none());
                assert!(v.error.is_none());
                assert_eq!(v.utility_model, Some(newer));
                v.workspace_settings_task = None;
            });
        });
    }
}
