//! Read both scopes together. A workspace edit can change the effective chat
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
        self.models
            .iter()
            .find(|m| m.provider == provider && m.id == id)
    }
}

#[derive(Deserialize, Clone, PartialEq)]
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
        let mut data = api::json(request).await?;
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
        self.discovery.as_ref().is_some_and(|d| d.supports(choice))
    }

    fn model_view(&self, workspace: bool) -> Option<&ModelSettingsView> {
        if workspace {
            self.workspace_model.as_ref()
        } else {
            self.chat_model.as_ref()
        }
    }

    pub(super) fn load_settings(&mut self, cx: &mut Context<Self>) {
        let workspace = self.api.settings(None);
        let chat = self
            .selected()
            .map(|(id, c)| self.api.settings(Some((id, &c.project_path))));
        // Replacing the task cancels late reads on navigation or a newer live event.
        self.settings_task = Some(cx.spawn(async move |this, cx| {
            let default = ModelSettingsView::read(workspace, true).await;
            let current = match chat {
                Some(request) => ModelSettingsView::read(request, false).await.map(Some),
                None => Ok(None),
            };
            let _ = this.update(cx, |view, cx| {
                view.settings_task = None;
                if default.is_err() || current.is_err() {
                    view.error =
                        Some("Could not read model settings. Reload to check again.".into());
                }
                view.workspace_model = default.ok();
                view.chat_model = current.ok().flatten();
                if !view.sending
                    && let Some(picker) = &view.picker
                    && view.model_view(picker.workspace) != Some(&picker.original)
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
        let path = if self.picker.as_ref().is_some_and(|p| p.workspace) {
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
                    view.error = Some("Could not list models. Reload to check again.".into());
                }
                view.discovery = result.ok();
                view.model_list = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn model_label(&self, workspace: bool) -> String {
        let settings = self.model_view(workspace);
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

    pub(super) fn model_button(&self, workspace: bool, cx: &mut Context<Self>) -> Button {
        let label = self.model_label(workspace);
        Button::new(if workspace {
            "workspace-model"
        } else {
            "choose-model"
        })
        .small()
        .ghost()
        .flex_initial()
        .min_w_24()
        .disabled(self.models_locked(workspace))
        .accessibility_label(label.clone())
        .child(div().min_w_0().truncate().child(label))
        .on_click(cx.listener(move |view, _, window, cx| view.open_models(workspace, window, cx)))
    }

    pub(super) fn models_locked(&self, workspace: bool) -> bool {
        self.sending
            || self.disconnected
            || self.picker.is_some()
            || self.model_view(workspace).is_none()
            || self.settings_task.is_some()
            || (!workspace
                && self.selected().is_some_and(|(id, c)| {
                    c.running
                        || !self.draft_available(c)
                        || c.registration.is_some() && self.drafts[id].attachments.pending()
                }))
    }

    pub(super) fn open_models(
        &mut self,
        workspace: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.models_locked(workspace)
            && let Some(settings) = self.model_view(workspace)
        {
            self.picker = Some(ModelPicker::new(workspace, settings));
            if self.error.as_deref() == Some(REOPEN) {
                self.error = None;
            }
            self.picker_focus.focus(window, cx);
            if workspace {
                self.discovery = None;
            }
            self.load_models(false, cx);
        }
    }

    pub(super) fn close_models(&mut self, cx: &mut Context<Self>) {
        if self.picker.take().is_some_and(|p| p.workspace) {
            self.discovery = None;
            self.model_list = None;
            if self.selected().is_some() {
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
        if self.sending || self.disconnected || self.settings_task.is_some() {
            return;
        }
        let workspace = picker.workspace;
        let mut inherited = None;
        let mut blank = None;
        let revision = &picker.original.revision;
        let request = if workspace {
            self.api.patch_settings(
                json!({"section":"models","expected_revision":revision,"value":group}),
            )
        } else {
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
            self.patch_chat_model(id, &c.project_path, revision, group.as_ref())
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
                let ack = ModelSettingsView::read(request, workspace).await?;
                ensure!(ack.stored == group, "Unexpected saved model");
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
                    view.error = Some(if blank.is_some() {
                        "Model change not confirmed. Check this draft and project.".into()
                    } else {
                        format!("Model change not confirmed. {error}")
                    });
                }
                // Never apply the acknowledgement over newer live settings.
                view.load_settings(cx);
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
