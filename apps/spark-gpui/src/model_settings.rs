//! Read the workspace choices together. A workspace edit can change the effective chat
//! model without changing the chat's own revision.
use super::*;
use anyhow::Context as _;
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
        if workspace {
            return Self::workspace(&data["models"]).context("Unavailable workspace model");
        }
        ensure!(
            data["models"]["scope"] == "conversation",
            "Unexpected model settings scope"
        );
        Ok(serde_json::from_value(data["models"].take())?)
    }

    // Both workspace sections must come from the same document.
    fn utility(data: &Value) -> Option<Self> {
        let view = Self::workspace(&data["utility_models"])?;
        (data["models"]["scope"] == "workspace"
            && data["models"]["revision"] == view.revision
            && (view.validation_errors.is_empty() || view.stored.is_none()))
        .then_some(view)
    }

    fn workspace(value: &Value) -> Option<Self> {
        let revision = value["revision"].as_str()?;
        if value["scope"] != "workspace"
            || value["source"] != "workspace"
            || revision.trim().is_empty()
        {
            return None;
        }
        let stored = value.get("stored")?;
        let effective = value.get("effective")?;
        let errors = value["validation_errors"].as_array()?;
        let group = Self::valid_group(stored);
        if !errors.is_empty() {
            // A readable workspace default can fail an ACP probe. Keep the
            // typed choice editable without treating it as a working model.
            if stored.is_null()
                || (group.is_some() && *stored != json!(group))
                || !effective.is_null()
                || !value.get("repair_defaults")?.is_null()
                || !errors
                    .iter()
                    .all(|e| e.as_str().is_some_and(|s| !s.trim().is_empty()))
            {
                return None;
            }
            // Never retain malformed settings or diagnostics for display.
            return Some(Self {
                revision: revision.into(),
                source: "workspace".into(),
                stored: group,
                effective: None,
                validation_errors: vec!["Model unavailable".into()],
            });
        }
        if value.get("repair_defaults").is_some() || *stored != json!(group) || effective != stored
        {
            return None;
        }
        serde_json::from_value(value.clone()).ok()
    }

    fn valid_group(stored: &Value) -> Option<ModelSettings> {
        let group: ModelSettings = serde_json::from_value(stored.clone()).ok()?;
        group.validate().ok()?;
        // Older API clients could store an ACP choice for utility work.
        let provider = group.provider.as_deref()?;
        let harness = HarnessIdentity::parse(provider).ok()??;
        if harness.selector() != provider
            || (!matches!(harness, HarnessIdentity::Acp(_))
                && is_acp_harness_default_model(group.model.as_deref()?))
        {
            return None;
        }
        Some(group)
    }

    pub(super) fn needs_reset(&self, scope: PickerScope) -> bool {
        scope != PickerScope::Chat && self.stored.is_none() && !self.validation_errors.is_empty()
    }

    fn confirms_workspace(&self, expected_revision: &str, group: &Option<ModelSettings>) -> bool {
        self.validation_errors.is_empty()
            && &self.stored == group
            && self.revision != expected_revision
    }

    // A delayed GET may itself predate a change already received over SSE.
    pub(super) fn matches_current(&self, fetched: &Self, live: Option<&Self>) -> bool {
        self == fetched && live.is_none_or(|known| known == self)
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

const UNCONFIRMED: &str = "Model change unconfirmed. Check settings before retrying.";
const REJECTED: &str = "Model change rejected. Check the model and provider access.";
const CONFLICT: &str = "Model change not saved. Settings changed. Reopen the picker to review.";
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

    pub(super) fn settings_busy(&self) -> bool {
        self.chat_settings_task.is_some() || self.awaiting_live_sync
    }

    pub(super) fn model_busy(&self, scope: PickerScope) -> bool {
        if scope == PickerScope::Chat {
            self.settings_busy()
                || self.chat_settings_failed
                || self
                    .active
                    .as_deref()
                    .is_some_and(|id| self.chat_write_pending(id) || self.chat_action_pending(id))
        } else {
            self.awaiting_live_sync
                || (scope == PickerScope::Workspace && self.workspace_settings_failed)
                || self.settings_task.is_some()
                || self.saving_workspace_model.is_some()
        }
    }

    pub(super) fn model_saving(&self) -> bool {
        self.picker.as_ref().is_some_and(|p| match p.scope {
            PickerScope::Chat => self
                .active
                .as_ref()
                .and_then(|id| self.drafts.get(id))
                .is_some_and(|d| d.saving_model.is_some()),
            _ => self.saving_workspace_model.is_some(),
        })
    }

    pub(super) fn load_settings(&mut self, cx: &mut Context<Self>) {
        self.load_workspace_settings(cx);
        self.load_chat_settings(cx);
    }

    pub(super) fn load_workspace_settings(&mut self, cx: &mut Context<Self>) {
        let workspace = self.api.settings(None);
        self.settings_task = Some(cx.spawn(async move |this, cx| {
            let data = api::json(workspace).await;
            let utility = data.as_ref().ok().and_then(ModelSettingsView::utility);
            let agents = data
                .as_ref()
                .ok()
                .and_then(|d| harnesses::Agents::parse(json!({"agents": d["agents"]})));
            let _ = this.update_in(cx, |view, window, cx| {
                view.apply_server_settings(data.as_ref().ok(), window, cx);
                let default = data.and_then(|data| ModelSettingsView::parse(data, true));
                view.apply_workspace_settings(default, utility, agents, cx)
            });
        }));
        cx.notify();
    }

    pub(super) fn load_chat_settings(&mut self, cx: &mut Context<Self>) {
        let Some((id, c)) = self.selected() else {
            return;
        };
        let request = self.api.settings(Some((id, &c.project_path)));
        let id = id.to_owned();
        let epoch = self.chat_epoch;
        self.chat_settings_task = Some(cx.spawn(async move |this, cx| {
            let result = ModelSettingsView::read(request, false).await;
            let _ = this.update(cx, |v, cx| v.apply_chat_settings(&id, epoch, result, cx));
        }));
        cx.notify();
    }

    pub(super) fn apply_chat_settings(
        &mut self,
        id: &str,
        epoch: u64,
        result: Result<ModelSettingsView>,
        cx: &mut Context<Self>,
    ) {
        if self.active.as_deref() != Some(id) || self.chat_epoch != epoch {
            return;
        }
        self.chat_settings_task = None;
        self.chat_settings_failed = result.is_err();
        if let Ok(settings) = result {
            self.chat_model = Some(settings);
        }
        self.check_picker(PickerScope::Chat, self.chat_settings_failed, cx);
    }

    pub(super) fn apply_workspace_settings(
        &mut self,
        default: Result<ModelSettingsView>,
        utility: Option<ModelSettingsView>,
        agents: Option<harnesses::Agents>,
        cx: &mut Context<Self>,
    ) {
        self.settings_task = None;
        self.workspace_settings_failed = default.is_err();
        if let Ok(settings) = default {
            self.workspace_model = Some(settings);
        }
        self.utility_model = utility;
        if let Some(s) = &mut self.acp_sign_in
            && !s.matches(agents.as_ref())
        {
            s.invalidate();
        }
        self.check_picker(PickerScope::Workspace, self.workspace_settings_failed, cx);
    }

    fn check_picker(&mut self, scope: PickerScope, failed: bool, cx: &mut Context<Self>) {
        if failed {
            self.error.get_or_insert_with(|| "Could not refresh model settings. Shown choices may be stale. Reload to check again.".into());
        } else if !self.model_saving()
            && self
                .picker
                .as_ref()
                .is_some_and(|p| p.scope == scope && self.model_view(scope) != Some(&p.original))
        {
            self.close_models(cx);
            self.error.get_or_insert_with(|| REOPEN.into());
        }
        cx.notify();
    }

    pub(super) fn model_scope(&self) -> Option<String> {
        if self
            .picker
            .as_ref()
            .is_some_and(|p| p.scope != PickerScope::Chat && !p.repairing())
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
                view.catalog_failed = result.is_err();
                if result.is_err() {
                    view.error.get_or_insert_with(|| {
                        "Could not list models. Reload to check again.".into()
                    });
                }
                if let Ok(catalog) = result {
                    view.discovery = Some(catalog);
                }
                view.model_list = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn model_label(&self, scope: PickerScope) -> String {
        let settings = self.model_view(scope);
        if scope == PickerScope::Workspace && self.workspace_settings_failed {
            return "Workspace default · Unavailable".into();
        }
        if settings.is_some_and(|s| s.needs_reset(scope)) {
            return if scope == PickerScope::Utility {
                "Utility model · Review reset"
            } else {
                "Workspace default · Review reset"
            }
            .into();
        }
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

    pub(super) fn chat_picker_open(&self) -> bool {
        self.picker
            .as_ref()
            .is_some_and(|p| p.scope == PickerScope::Chat)
    }

    pub(super) fn close_chat_picker(&mut self, cx: &mut Context<Self>) {
        if self.chat_picker_open() {
            self.close_models(cx);
        }
    }

    pub(super) fn model_button(&self, scope: PickerScope, cx: &mut Context<Self>) -> Button {
        let label = self.model_label(scope);
        let open =
            scope == PickerScope::Chat && self.picker.as_ref().is_some_and(|p| !p.effort_only);
        let caption = if scope == PickerScope::Chat
            && self.model_ready()
            && let Some(group) = &self.chat_model
            && let Some(choice) = &group.effective
        {
            let provider = choice.provider.as_deref().unwrap_or_default();
            let model = choice.model.as_deref().unwrap_or("Harness default");
            let prefix = if group.stored.is_none() {
                "Default · "
            } else {
                ""
            };
            format!("{prefix}{provider}/{model} ⌄")
        } else {
            label.clone()
        };
        let id = match scope {
            PickerScope::Workspace => "workspace-model",
            PickerScope::Utility => "utility-model",
            // Outside mouse-down dismisses the popover. Give the close button
            // its own identity so mouse-up cannot click the newly exposed opener.
            PickerScope::Chat if open => "close-model",
            PickerScope::Chat => "choose-model",
        };
        ui::colors(cx)
            .panel_button(id, self.models_locked(scope))
            .when(scope == PickerScope::Chat, |b| {
                b.ghost().aria_expanded(open).max_w(px(220.))
            })
            .small()
            .flex_initial()
            .min_w_24()
            .accessibility_label(label.clone())
            .child(
                div()
                    .debug_selector(move || id.into())
                    .min_w_0()
                    .truncate()
                    .child(caption),
            )
            .on_click(cx.listener(move |view, _, window, cx| {
                // Mouse-up can arrive before the outside dismissal redraws the trigger.
                if open {
                    view.cancel_models(window, cx);
                } else {
                    if scope == PickerScope::Chat {
                        view.close_chat_picker(cx);
                    }
                    view.open_models(scope, window, cx);
                }
            }))
    }

    pub(super) fn models_locked(&self, scope: PickerScope) -> bool {
        if scope == PickerScope::Chat && self.chat_picker_open() {
            return false;
        }
        self.model_busy(scope)
            || self.disconnected
            || self.dictating()
            || self.picker.is_some()
            || self.model_view(scope).is_none()
            || (scope == PickerScope::Chat
                && (self
                    .composer_draft()
                    .is_none_or(|(_, d)| d.questions.is_pending())
                    || self.selected().is_some_and(|(id, c)| {
                        !self.draft_available(c)
                            || c.registration.is_some() && self.drafts[id].attachments.pending()
                    })))
    }

    pub(super) fn open_models(
        &mut self,
        scope: PickerScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if scope == PickerScope::Chat && self.chat_picker_open() {
            self.cancel_models(window, cx);
            return;
        }
        if !self.models_locked(scope)
            && let Some(settings) = self.model_view(scope).cloned()
        {
            self.enter_settings_panel(cx);
            let mut picker = ModelPicker::new(scope, &settings);
            let repairing = picker.repairing();
            if !repairing {
                let search = cx.new(|cx| {
                    InputState::new(window, cx).placeholder("Search models or enter a custom ID")
                });
                cx.subscribe(&search, |v, _, event, cx| {
                    if matches!(event, InputEvent::Change) {
                        if let Some(p) = &mut v.picker {
                            p.highlight = 0;
                        }
                        cx.notify();
                    }
                })
                .detach();
                if scope == PickerScope::Chat {
                    search.update(cx, |s, cx| s.focus(window, cx));
                }
                picker.search = Some(search);
                self.favorites.reload(&self.api);
            }
            self.picker = Some(picker);
            if self.error.as_deref() == Some(REOPEN)
                || (scope != PickerScope::Chat
                    && matches!(
                        self.error.as_deref(),
                        Some(UNCONFIRMED | CONFLICT | REJECTED)
                    ))
            {
                self.error = None;
            }
            if scope != PickerScope::Chat {
                self.picker_focus.focus(window, cx);
            }
            if repairing {
                cx.notify();
                return;
            }
            if scope != PickerScope::Chat {
                self.discovery = None;
            }
            if scope != PickerScope::Chat || self.discovery.is_none() || self.catalog_failed {
                self.load_models(false, cx);
            }
            cx.notify();
        }
    }

    pub(super) fn close_models(&mut self, cx: &mut Context<Self>) {
        if self
            .picker
            .take()
            .is_some_and(|p| p.scope != PickerScope::Chat && !p.repairing())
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

    pub(super) fn model_draft_ready(&self, picker: &ModelPicker) -> bool {
        (picker.repairing()
            || (self.model_list.is_none() && (!self.catalog_failed || picker.draft.is_none())))
            && picker.can_save(self.discovery.as_ref())
    }

    pub(super) fn save_model(
        &mut self,
        group: Option<ModelSettings>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(picker) = &self.picker else { return };
        let scope = picker.scope;
        if self.model_busy(scope)
            || self.disconnected
            || self.model_view(scope) != Some(&picker.original)
        {
            return;
        }
        // Ordinary chat/workspace clears are immediate. A repair always
        // goes through the reviewed draft, even though its value is null.
        if (picker.repairing() || scope == PickerScope::Utility || group.is_some())
            && (group != picker.draft || !self.model_draft_ready(picker))
        {
            return;
        }
        let mut inherited = None;
        let mut target = None;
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
                target = Some((
                    id.to_owned(),
                    c.project_path.clone(),
                    c.handle.clone(),
                    c.created_at.clone(),
                ));
                if let Some(stamp) = &c.registration {
                    blank = Some((self.api.clone(), c.project_path.clone(), stamp.clone()));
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
        let generation = self.summary_generation.clone();
        let model_epoch = self.model_epoch;
        self.error = None;
        cx.notify();
        let chat = target.as_ref().map(|t| t.0.clone());
        // Keep the exact choice for the preflight check after dismissing the popover.
        let selection = if chat.is_some() {
            self.return_from_panel(window, cx);
            self.picker.take()
        } else {
            None
        };
        let task = cx.spawn(async move |this, cx| {
            let result = async {
                if let Some((id, path, handle, created)) = &target {
                    let registration = async {
                        if let Some((api, path, stamp)) = &blank {
                            api.check_project(path, stamp).await?;
                        }
                        Ok::<_, anyhow::Error>(())
                    };
                    let current = async {
                        if let Some((expected, settings)) = inherited {
                            Ok(Some((
                                expected,
                                ModelSettingsView::read(settings, false).await?,
                            )))
                        } else {
                            Ok(None)
                        }
                    };
                    let (_, checked) = futures_util::try_join!(registration, current)?;
                    ensure!(
                        this.update(cx, |v, _| {
                            let Some(c) = v.chat_or_draft(id) else {
                                return false;
                            };
                            if v.disconnected
                                || v.summary_generation != generation
                                || c.project_path != *path
                                || c.handle != *handle
                                || c.created_at != *created
                                || c.metadata
                                    .settings_revision
                                    .is_none_or(|r| r.to_string() != revision)
                                || blank
                                    .as_ref()
                                    .is_some_and(|(_, _, stamp)| !v.blank_current(id, stamp))
                            {
                                return false;
                            }
                            let active = v.active.as_ref() == Some(id);
                            if let Some((expected, fetched)) = &checked
                                && (v.model_epoch != model_epoch
                                    || !expected.matches_current(
                                        fetched,
                                        v.chat_model.as_ref().filter(|_| active),
                                    ))
                            {
                                return false;
                            }
                            !active
                                || group.is_none()
                                || selection
                                    .as_ref()
                                    .is_some_and(|p| p.can_save(v.discovery.as_ref()))
                        })?,
                        "Chat or model settings changed."
                    );
                }
                let ack = if scope == PickerScope::Utility {
                    ModelSettingsView::utility(&api::json(request).await?).context(UNCONFIRMED)?
                } else {
                    ModelSettingsView::read(request, scope == PickerScope::Workspace).await?
                };
                if scope == PickerScope::Chat {
                    ensure!(ack.stored == group, "Unexpected saved model");
                } else {
                    ensure!(ack.confirms_workspace(&revision, &group), UNCONFIRMED);
                }
                Ok::<_, anyhow::Error>(())
            }
            .await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.finish_model_save(
                    scope,
                    target.as_ref().map(|t| t.0.as_str()),
                    blank.is_some(),
                    result,
                    window,
                    cx,
                );
            });
        });
        if let Some(id) = chat {
            let draft = self.drafts.entry(id).or_default();
            draft.saving_model = Some(task);
            draft.error = None;
            draft.turn_error = None;
        } else {
            self.saving_workspace_model = Some(task);
        }
    }

    fn finish_model_save(
        &mut self,
        scope: PickerScope,
        chat: Option<&str>,
        blank: bool,
        result: Result<()>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let error = result.err().map(|error| {
            if scope != PickerScope::Chat {
                match api::http_error(&error).map(|e| e.status.as_u16()) {
                    Some(409) => CONFLICT.into(),
                    Some(400 | 401 | 403 | 404 | 422) => REJECTED.into(),
                    _ => UNCONFIRMED.into(),
                }
            } else if blank {
                "Model change not confirmed. Check this draft and project.".into()
            } else {
                format!("Model change not confirmed. {error}")
            }
        });
        if let Some(id) = chat {
            let Some(draft) = self.drafts.get_mut(id) else {
                return;
            };
            draft.saving_model = None;
            draft.error = error;
            cx.notify();
            if self.active.as_deref() != Some(id) {
                return;
            }
        } else {
            self.saving_workspace_model = None;
            if error.is_some() {
                self.error = error;
            }
        }
        if self.picker.as_ref().is_some_and(|p| p.scope == scope) {
            self.cancel_models(window, cx);
        }
        // Never apply the acknowledgement over newer live settings.
        if !self.disconnected {
            match scope {
                PickerScope::Chat => self.load_chat_settings(cx),
                PickerScope::Utility => self.load_workspace_settings(cx),
                PickerScope::Workspace => self.load_settings(cx),
            }
        }
        cx.notify();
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

    fn invalid_section(stored: Value) -> Value {
        json!({"scope":"workspace", "source":"workspace", "revision":"one",
            "stored":stored, "effective":null, "validation_errors":["private field"],
            "repair_defaults":null})
    }

    #[test]
    fn reset_requires_explicit_null_and_invalid_stored_fields() {
        let section = invalid_section(json!({"provider":42, "model":"private model"}));
        let read = ModelSettingsView::workspace;
        for key in section.as_object().unwrap().keys() {
            let mut missing = section.clone();
            missing.as_object_mut().unwrap().remove(key);
            assert!(read(&missing).is_none(), "{key}");
        }
        for (key, value) in [
            ("repair_defaults", json!({})),
            ("scope", json!("conversation")),
            ("source", json!("conversation")),
            ("revision", json!(" ")),
            ("effective", json!({})),
            ("stored", Value::Null),
            ("stored", json!({"provider":"codex","model":"oak"})),
            ("stored", json!({"provider":"acp:trail"})),
            ("validation_errors", json!([])),
            ("validation_errors", json!([null])),
            ("validation_errors", json!([" "])),
        ] {
            let mut bad = section.clone();
            bad[key] = value;
            assert!(read(&bad).is_none(), "{key}");
        }
        for stored in [
            json!({"provider":"codex"}),
            json!({"provider":"CODEX","model":"oak"}),
        ] {
            let view = read(&invalid_section(stored)).unwrap();
            assert!(view.needs_reset(PickerScope::Workspace));
        }
        let repair = read(&section).unwrap();
        assert!(!format!("{repair:?}").contains("private"));
        assert!(!repair.confirms_workspace("old", &None));
        let mut unset = section;
        unset["validation_errors"] = json!([]);
        unset["stored"] = Value::Null;
        assert!(read(&unset).is_none());
        unset.as_object_mut().unwrap().remove("repair_defaults");
        let unset = read(&unset).unwrap();
        assert_ne!(repair, unset);
        assert!(unset.confirms_workspace("old", &None));
        assert!(!unset.confirms_workspace("one", &None));
    }

    #[test]
    fn unavailable_acp_default_can_still_be_replaced_or_cleared() {
        let choice = ModelSettings {
            provider: Some("acp:trail".into()),
            ..Default::default()
        };
        let section = invalid_section(json!(choice));
        let data = json!({"models":section,"utility_models":section});
        let view = ModelSettingsView::parse(data.clone(), true).unwrap();
        assert!(!view.confirms_workspace("old", &Some(choice.clone())));
        assert!(view.effective.is_none());
        assert!(!format!("{view:?}").contains("private"));
        let picker = ModelPicker::new(PickerScope::Workspace, &view);
        assert!(!picker.repairing());
        assert_eq!(picker.draft, Some(choice));
        assert!(ModelSettingsView::utility(&data).is_none());
    }

    #[gpui::test]
    fn review_only_stages_a_clear_for_the_current_workspace_section(cx: &mut gpui::TestAppContext) {
        let data = json!({"models":invalid_section(json!({"provider":42})),
            "utility_models":invalid_section(json!({}))});
        let default = ModelSettingsView::parse(data.clone(), true).unwrap();
        let utility = ModelSettingsView::utility(&data).unwrap();
        assert!(!ModelPicker::new(PickerScope::Chat, &default).repairing());
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let app = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            app.update(cx, |v, cx| {
                v.live = None;
                v.disconnected = false;
                v.open_settings(w, cx);
                v.catalog_failed = true;
                for scope in [PickerScope::Workspace, PickerScope::Utility] {
                    v.apply_workspace_settings(
                        Ok(default.clone()),
                        Some(utility.clone()),
                        None,
                        cx,
                    );
                    assert!(v.model_label(scope).contains("Review reset"));
                    v.open_models(scope, w, cx);
                    let picker = v.picker.as_ref().unwrap();
                    assert!(
                        picker.repairing() && picker.draft.is_none() && v.model_draft_ready(picker)
                    );
                    assert!(picker.search.is_none() && v.model_list.is_none());
                    v.cancel_models(w, cx);
                    assert!(v.panel_is(Panel::Settings) && v.saving_workspace_model.is_none());
                    v.open_models(scope, w, cx);
                    v.save_model(Some(ModelSettings::default()), w, cx);
                    assert!(v.saving_workspace_model.is_none());
                    v.disconnected = true;
                    v.save_model(None, w, cx);
                    assert!(v.saving_workspace_model.is_none());
                    v.disconnected = false;
                    let mut newer = utility.clone();
                    newer.revision = "two".into();
                    v.apply_workspace_settings(Ok(newer.clone()), Some(newer), None, cx);
                    v.save_model(None, w, cx);
                    assert!(v.saving_workspace_model.is_none());
                    if scope == PickerScope::Workspace {
                        assert!(v.picker.is_none());
                        assert_eq!(v.error.as_deref(), Some(REOPEN));
                    } else {
                        assert!(v.picker.is_some());
                        v.close_models(cx);
                    }
                }
                v.apply_workspace_settings(
                    Err(anyhow::anyhow!("unavailable")),
                    Some(utility),
                    None,
                    cx,
                );
                assert!(v.models_locked(PickerScope::Workspace));
                assert!(!v.models_locked(PickerScope::Utility));
                v.apply_workspace_settings(Err(anyhow::anyhow!("unavailable")), None, None, cx);
                assert!(
                    v.models_locked(PickerScope::Workspace)
                        && v.models_locked(PickerScope::Utility)
                );
            });
        });
    }

    #[gpui::test]
    fn chat_save_and_use_default_restore_the_draft(cx: &mut gpui::TestAppContext) {
        use gpui::Focusable as _;
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let app = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            app.update(cx, |v, cx| {
                v.live = None;
                v.page = BasePage::Chat;
                v.active = Some("a".into());
                v.chats.insert("a".into(), Chat::default());
                v.drafts.insert("a".into(), Draft::default());
                v.history.generation = Some("db".into());
                v.composer.update(cx, |s, cx| s.set_value("Unsent", w, cx));
                v.chat_model = Some(
                    serde_json::from_value(json!({
                        "revision":"1", "source":"conversation",
                        "stored":{"provider":"codex","model":"lake"}
                    }))
                    .unwrap(),
                );
                let scope = PickerScope::Chat;
                for reset in [false, true] {
                    v.open_models(scope, w, cx);
                    v.model_list = None;
                    v.discovery = Some(ModelDiscovery {
                        models: vec![Model {
                            provider: "codex".into(),
                            id: "ridge".into(),
                            ..Default::default()
                        }],
                        providers: [("codex".into(), json!({"status":"available"}))].into(),
                    });
                    if reset {
                        v.save_model(None, w, cx);
                    } else {
                        v.choose_listed(scope, "codex", "ridge", None, w, cx);
                    }
                    assert!(v.picker.is_none() && v.drafts["a"].saving_model.is_some());
                    v.finish_model_save(scope, Some("a"), false, Ok(()), w, cx);
                    assert!(v.picker.is_none() && v.composer.focus_handle(cx).is_focused(w));
                    assert_eq!(v.composer.read(cx).value(), "Unsent");
                    v.chat_settings_task = None;
                }
            });
        });
    }

    #[gpui::test]
    fn model_save_reports_rejection_without_exposing_server_details(cx: &mut gpui::TestAppContext) {
        let view = ModelSettingsView::workspace(&invalid_section(json!({}))).unwrap();
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let app = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            app.update(cx, |v, cx| {
                v.live = None;
                v.disconnected = false;
                v.error = None;
                let scope = PickerScope::Workspace;
                for (code, message) in [(400, REJECTED), (409, CONFLICT), (500, UNCONFIRMED)] {
                    v.apply_workspace_settings(Ok(view.clone()), None, None, cx);
                    v.open_models(scope, w, cx);
                    assert!(v.error.is_none());
                    v.save_model(None, w, cx);
                    assert!(v.saving_workspace_model.is_some());
                    let error = api::HttpError {
                        status: reqwest::StatusCode::from_u16(code).unwrap(),
                        detail: "private probe error".into(),
                    };
                    v.finish_model_save(scope, None, false, Err(error.into()), w, cx);
                    assert_eq!(v.error.as_deref(), Some(message));
                }
            });
        });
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
        // A different active chat has no live settings for this operation.
        assert!(shown.matches_current(&shown, None));
        assert!(!shown.matches_current(&changed, None));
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
        let expected = Some(group_a.clone());
        assert!(view_of("rev-2", Some(&group_a)).confirms_workspace("rev-1", &expected));
        assert!(view_of("rev-2", None).confirms_workspace("rev-1", &None));
        assert!(!view_of("rev-1", Some(&group_a)).confirms_workspace("rev-1", &expected));
        assert!(!view_of("rev-2", Some(&group_b)).confirms_workspace("rev-1", &expected));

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
                assert!(v.saving_workspace_model.is_none());

                let mut picker = ModelPicker::new(PickerScope::Utility, &original);
                picker.draft = Some(group_a.clone());
                v.picker = Some(picker);
                v.save_model(None, w, cx);
                assert!(v.saving_workspace_model.is_none());

                // Rejected save completion releases sending immediately and starts a replaceable read.
                v.saving_workspace_model = Some(Task::ready(()));
                v.finish_model_save(
                    PickerScope::Utility,
                    None,
                    false,
                    Err(anyhow::anyhow!("500 rejected")),
                    w,
                    cx,
                );
                assert!(v.saving_workspace_model.is_none());
                assert!(v.picker.is_none());
                assert!(v.settings_task.is_some());
                assert_eq!(v.error.as_deref(), Some(UNCONFIRMED));

                // A failing follow-up read must not clobber UNCONFIRMED.
                v.apply_workspace_settings(Err(anyhow::anyhow!("read failed")), None, None, cx);
                assert_eq!(v.error.as_deref(), Some(UNCONFIRMED));
                assert!(v.utility_model.is_none());
                v.load_settings(cx);
                assert!(v.settings_task.is_some());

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
                assert!(v.settings_task.is_none());
                v.live = None;
                v.disconnected = true;
                v.error = Some("503 stream failed".into());
                assert!(v.saving_workspace_model.is_none() && v.pending_actions.is_empty());

                // Successful save completion never overwrites newer live utility settings.
                let newer = view_of("rev-3", Some(&group_b));
                v.disconnected = false;
                v.error = None;
                v.utility_model = Some(newer.clone());
                v.picker = Some(ModelPicker::new(PickerScope::Utility, &original));
                v.saving_workspace_model = Some(Task::ready(()));
                v.finish_model_save(PickerScope::Utility, None, false, Ok(()), w, cx);
                assert!(v.saving_workspace_model.is_none());
                assert!(v.picker.is_none());
                assert!(v.error.is_none());
                assert_eq!(v.utility_model, Some(newer));
                v.settings_task = None;
            });
        });
    }
}
