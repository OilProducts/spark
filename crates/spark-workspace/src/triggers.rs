use serde_json::{Map, Value};
use spark_common::settings::SparkSettings;
use spark_storage::workspace_records::RecordRepository;
use spark_storage::{ConversationStore, TriggerRepositories};
use spark_triggers::{
    SerializedTrigger, TriggerActivationOutcome, TriggerActivationRequest, TriggerActivationSink,
    TriggerActivationSinkOutcome, TriggerCreateRequest, TriggerDefinition, TriggerDeleteResponse,
    TriggerError, TriggerService, TriggerSourceRuntime, TriggerUpdateRequest,
    WebhookDispatchOutcome, WebhookHandleRequest, TERMINAL_PIPELINE_STATUSES,
};
use std::sync::Arc;
use time::OffsetDateTime;

use crate::conversations::WorkspaceConversationService;
use crate::errors::{WorkspaceError, WorkspaceResult};
use crate::flows::WorkspaceFlowService;
use crate::inbox;

#[derive(Clone)]
pub struct WorkspaceTriggerService {
    settings: SparkSettings,
    store: Arc<ConversationStore>,
}

impl WorkspaceTriggerService {
    pub fn new(settings: SparkSettings, store: Arc<ConversationStore>) -> Self {
        Self { settings, store }
    }

    /// The triggers of `project_path`, or of every registered project.
    pub fn list_triggers(
        &self,
        project_path: Option<&str>,
    ) -> WorkspaceResult<Vec<SerializedTrigger>> {
        TriggerService::new(self.settings.clone())
            .list_triggers(project_path)
            .map_err(Into::into)
    }

    pub fn get_trigger(
        &self,
        project_path: &str,
        trigger_id: &str,
    ) -> WorkspaceResult<SerializedTrigger> {
        TriggerService::new(self.settings.clone())
            .get_trigger(project_path, trigger_id)?
            .ok_or_else(|| WorkspaceError::NotFound("Unknown trigger.".to_string()))
    }

    /// Creates the trigger in a registered project's definitions. The
    /// definition is saved first; `enabled` then activates it, and a failed
    /// activation leaves it inactive with `state.activation_error`.
    pub fn create_trigger(
        &self,
        mut request: TriggerCreateRequest,
    ) -> WorkspaceResult<SerializedTrigger> {
        if spark_storage::ProjectRegistry::new(self.settings.data_dir.clone())
            .read_project_record(&request.project_path)?
            .is_none()
        {
            return Err(WorkspaceError::Validation(
                "Triggers are created in a registered project.".into(),
            ));
        }
        let enabled = std::mem::replace(&mut request.enabled, false);
        let created = TriggerService::new(self.settings.clone()).create_trigger(request)?;
        if !enabled {
            return Ok(created);
        }
        let mut trigger = self.activate_trigger(&created.project_path, &created.id)?;
        trigger.webhook_secret = created.webhook_secret.or(trigger.webhook_secret);
        Ok(trigger)
    }

    /// `enabled: true` revalidates and activates the trigger as updated.
    pub fn update_trigger(
        &self,
        project_path: &str,
        trigger_id: &str,
        mut request: TriggerUpdateRequest,
    ) -> WorkspaceResult<SerializedTrigger> {
        let activate = request.enabled == Some(true);
        if activate {
            request.enabled = None;
        }
        let updated = TriggerService::new(self.settings.clone()).update_trigger(
            project_path,
            trigger_id,
            request,
        )?;
        if !activate {
            return Ok(updated);
        }
        let mut trigger = self.activate_trigger(&updated.project_path, trigger_id)?;
        trigger.webhook_secret = updated.webhook_secret.or(trigger.webhook_secret);
        Ok(trigger)
    }

    /// Explicitly activates a trigger after validating its effective
    /// execution profile and its target in the trigger's project. Held under
    /// the project's mission lock, so a mission closing meanwhile either
    /// sees the activation or rejects it.
    pub fn activate_trigger(
        &self,
        project_path: &str,
        trigger_id: &str,
    ) -> WorkspaceResult<SerializedTrigger> {
        let project = spark_storage::ProjectRegistry::new(self.settings.data_dir.clone())
            .project_paths(project_path)?;
        RecordRepository::missions(&self.settings.data_dir, &project.project_id).locked(|_| {
            TriggerService::new(self.settings.clone())
                .activate_trigger_with(&project.project_path, trigger_id, |definition| {
                    self.validate_activation(definition)
                        .map_err(|error| TriggerError::Validation(error.detail()))
                })
                .map_err(Into::into)
        })
    }

    pub fn delete_trigger(
        &self,
        project_path: &str,
        trigger_id: &str,
        expected_revision: &str,
    ) -> WorkspaceResult<TriggerDeleteResponse> {
        TriggerService::new(self.settings.clone())
            .delete_trigger(project_path, trigger_id, expected_revision)
            .map_err(Into::into)
    }

    pub fn dispatch_webhook(
        &self,
        request: WebhookHandleRequest,
    ) -> WorkspaceResult<WebhookDispatchOutcome> {
        self.source_runtime()
            .process_webhook(request)
            .map_err(Into::into)
    }

    /// One background tick: the activations it ran and what its
    /// reconciliation could not read.
    pub async fn process_due_trigger_sources(
        &self,
    ) -> WorkspaceResult<(
        Vec<TriggerActivationOutcome>,
        Vec<spark_storage::TriggerIssue>,
    )> {
        self.source_runtime()
            .process_due_sources_reporting(OffsetDateTime::now_utc())
            .await
            .map_err(Into::into)
    }

    /// Synchronous reconciliation, schedule execution, and poll claim step for
    /// a background tick; callers on an async runtime run this via
    /// `spawn_blocking`, await [`Self::fetch_due_poll`] for each claimed poll,
    /// then finish via [`Self::finish_due_poll`] in `spawn_blocking`.
    pub fn prepare_due_trigger_sources(&self) -> WorkspaceResult<spark_triggers::DueTriggerTick> {
        self.source_runtime()
            .prepare_due_sources(OffsetDateTime::now_utc())
            .map_err(Into::into)
    }

    pub async fn fetch_due_poll(
        &self,
        due: &spark_triggers::DuePollTrigger,
    ) -> Result<Value, String> {
        self.source_runtime().fetch_due_poll(due).await
    }

    pub fn finish_due_poll(
        &self,
        due: spark_triggers::DuePollTrigger,
        fetch_result: Result<Value, String>,
    ) -> WorkspaceResult<Vec<TriggerActivationOutcome>> {
        self.source_runtime()
            .finish_due_poll(due, fetch_result)
            .map_err(Into::into)
    }

    pub async fn process_due_trigger_sources_at(
        &self,
        now: OffsetDateTime,
    ) -> WorkspaceResult<Vec<TriggerActivationOutcome>> {
        self.source_runtime()
            .process_due_sources(now)
            .await
            .map_err(Into::into)
    }

    pub fn emit_flow_event(
        &self,
        payload: Map<String, Value>,
    ) -> WorkspaceResult<Vec<TriggerActivationOutcome>> {
        self.source_runtime()
            .emit_flow_event(payload)
            .map_err(Into::into)
    }

    pub fn emit_terminal_flow_event_for_run(
        &self,
        run_id: &str,
    ) -> WorkspaceResult<Vec<TriggerActivationOutcome>> {
        // Record-only read: runs on every publish cycle, and a full bundle
        // read reparses the entire event log.
        let store = attractor_runtime::RunStore::for_settings(&self.settings);
        let Some(paths) = store
            .find_run_root(run_id)
            .map_err(|error| WorkspaceError::Internal(error.to_string()))?
        else {
            return Ok(Vec::new());
        };
        let Some(record) = store
            .read_run_record(&paths)
            .map_err(|error| WorkspaceError::Internal(error.to_string()))?
        else {
            return Ok(Vec::new());
        };
        let status = record.status.trim().to_ascii_lowercase();
        if !TERMINAL_PIPELINE_STATUSES.contains(&status.as_str()) {
            return Ok(Vec::new());
        }
        let project_path = match record.project_path.trim() {
            "" => record.working_directory.trim().to_string(),
            project_path => project_path.to_string(),
        };
        self.emit_flow_event(Map::from_iter([
            ("run_id".to_string(), Value::String(record.run_id)),
            ("flow_name".to_string(), Value::String(record.flow_name)),
            (
                "project_path".to_string(),
                if project_path.is_empty() {
                    Value::Null
                } else {
                    Value::String(project_path)
                },
            ),
            ("status".to_string(), Value::String(status)),
        ]))
    }

    /// The checks an activation runs: the action's target in the trigger's
    /// project, and the execution profile a flow launch would use.
    fn validate_activation(&self, definition: &TriggerDefinition) -> WorkspaceResult<()> {
        let project_path = definition.project_path.as_str();
        let action = &definition.action;
        if action.mode == "mission" {
            let mission = crate::missions::WorkspaceMissionService::new(
                self.settings.clone(),
                self.store.clone(),
            )
            .get(
                project_path,
                action.mission_id.as_deref().unwrap_or_default(),
            )?;
            if mission.closed.is_some() {
                return Err(WorkspaceError::Validation("Mission is closed".into()));
            }
        } else if action.mode == "conversation" {
            conversation_target(&self.store, project_path, action.conversation_id.as_deref())?;
        } else if action.mode == "role" {
            crate::roles::role_file(
                &self.settings,
                project_path,
                action.role.as_deref().unwrap_or_default(),
            )?;
        } else {
            WorkspaceFlowService::new(self.settings.clone())
                .ensure_flow_exists(&action.flow_name, Some(project_path))?;
        }
        Ok(())
    }

    /// Reconciles every registered project's triggers with their activation
    /// rows, returning what could not be read.
    pub fn reconcile_triggers(&self) -> WorkspaceResult<Vec<spark_storage::TriggerIssue>> {
        TriggerService::new(self.settings.clone())
            .reconcile()
            .map_err(Into::into)
    }

    /// The definitions that cannot run; reads only.
    pub fn trigger_issues(
        &self,
        project_path: Option<&str>,
    ) -> WorkspaceResult<Vec<spark_storage::TriggerIssue>> {
        TriggerService::new(self.settings.clone())
            .trigger_issues(project_path)
            .map_err(Into::into)
    }

    fn source_runtime(&self) -> TriggerSourceRuntime {
        TriggerSourceRuntime::with_sink(
            TriggerRepositories::from_settings(&self.settings),
            WorkspaceTriggerActivationSink {
                settings: self.settings.clone(),
                store: self.store.clone(),
            },
        )
    }
}

/// Check at activation and again at delivery. Missions and roles have their
/// own action modes and gates, and run nodes cannot receive inbox events.
fn conversation_target<'a>(
    store: &ConversationStore,
    project_path: &str,
    target: Option<&'a str>,
) -> WorkspaceResult<&'a str> {
    let id = target.unwrap_or_default();
    let row = store.database().read(|read| read.conversation_row(id))?;
    if !row.and_then(|row| row.payload).is_some_and(|chat| {
        chat["scope"] == "workspace"
            && chat["project_path"] == project_path
            && chat["metadata"]["revision"].as_i64().unwrap_or(0) > 0
    }) {
        return Err(WorkspaceError::Validation(
            "Choose an existing conversation in this trigger's project.".into(),
        ));
    }
    let home = store.home_dir();
    let project = spark_storage::ProjectRegistry::new(home).project_paths(project_path)?;
    if (id.starts_with("mission-")
        && RecordRepository::missions(home, &project.project_id)
            .read(id)?
            .is_some())
        || (id.starts_with("role-")
            && crate::roles::WorkspaceRoleService::load_for_conversation(
                &RecordRepository::roles(home, &project.project_id),
                id,
            )?
            .is_some())
    {
        return Err(WorkspaceError::Validation(
            "Use the mission or role action for this target.".into(),
        ));
    }
    Ok(id)
}

#[derive(Clone)]
struct WorkspaceTriggerActivationSink {
    settings: SparkSettings,
    store: Arc<ConversationStore>,
}

impl WorkspaceTriggerActivationSink {
    fn deliver_conversation(
        &self,
        mut request: TriggerActivationRequest,
    ) -> WorkspaceResult<TriggerActivationSinkOutcome> {
        let id = conversation_target(
            &self.store,
            &request.project_path,
            request.action.conversation_id.as_deref(),
        )?;
        if let (spark_triggers::SOURCE_FLOW_EVENT, Some(run_id)) = (
            request.source_type.as_str(),
            request.source_payload["run_id"].as_str(),
        ) {
            if inbox::run_owner_conversation_id(&self.settings, run_id)?.as_deref() == Some(id) {
                return Ok(TriggerActivationSinkOutcome {
                    no_op: true,
                    message: Some(
                        "Delivery skipped for a run launched by this conversation.".into(),
                    ),
                    ..Default::default()
                });
            }
        }
        if request.source_type == spark_triggers::SOURCE_SCHEDULE {
            request.delivery_id = request.source_payload["scheduled_at"]
                .as_str()
                .map(str::to_owned);
        }
        let mut post = inbox::trigger_post(&request);
        if let Some(message) = request.action.message {
            post.payload["message"] = Value::String(message);
        }
        let inserted = inbox::append(&self.store, id, post, "trigger")?;
        if inserted {
            inbox::process_conversation(&self.settings, &self.store, id)?;
        }
        Ok(TriggerActivationSinkOutcome {
            message: Some("Trigger delivered to conversation.".into()),
            ..Default::default()
        })
    }
}

impl TriggerActivationSink for WorkspaceTriggerActivationSink {
    fn activate(
        &self,
        request: TriggerActivationRequest,
    ) -> spark_triggers::TriggerResult<TriggerActivationSinkOutcome> {
        if request.action.mode == "conversation" {
            return self
                .deliver_conversation(request)
                .map_err(|error| TriggerError::Validation(error.detail()));
        }
        if request.action.mode == "mission" {
            return crate::missions::WorkspaceMissionService::new(
                self.settings.clone(),
                self.store.clone(),
            )
            .deliver_trigger(&request)
            .map_err(|error| spark_triggers::TriggerError::Validation(error.detail()));
        }
        if request.action.mode == "role" {
            return crate::roles::WorkspaceRoleService::new(
                self.settings.clone(),
                self.store.clone(),
            )
            .deliver_trigger(&request)
            .map_err(|error| spark_triggers::TriggerError::Validation(error.detail()));
        }
        // The server's runner, so the run's gates wait for an answer as a
        // launch from the UI's do; without a server, the default runner.
        let service = match crate::inbox::runtime(&self.settings) {
            Some(runtime) => crate::inbox::conversations(&self.settings, &self.store, &runtime),
            None => WorkspaceConversationService::new(self.settings.clone(), self.store.clone()),
        };
        let run_id = service
            .launch_trigger_flow(request)
            .map_err(|error| spark_triggers::TriggerError::Validation(error.detail()))?;
        Ok(TriggerActivationSinkOutcome {
            run_id: Some(run_id),
            message: Some("Trigger fired successfully.".to_string()),
            no_op: false,
        })
    }
}
