mod board;
pub use board::BoardPoll;

use serde_json::Value;
use spark_common::settings::SparkSettings;
use spark_storage::{ConversationStore, TriggerRepositories};
use spark_triggers::{
    SerializedTrigger, TriggerActivationOutcome, TriggerActivationRequest, TriggerActivationSink,
    TriggerCreateRequest, TriggerDeleteResponse, TriggerError, TriggerService,
    TriggerSourceRuntime, TriggerUpdateRequest, WebhookDispatchOutcome, WebhookHandleRequest,
};
use std::sync::Arc;
use time::OffsetDateTime;

use crate::errors::{WorkspaceError, WorkspaceResult};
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

    /// Validates the target in the trigger's project before activation.
    pub fn activate_trigger(
        &self,
        project_path: &str,
        trigger_id: &str,
    ) -> WorkspaceResult<SerializedTrigger> {
        TriggerService::new(self.settings.clone())
            .activate_trigger_with(project_path, trigger_id, |definition| {
                conversation_target(
                    &self.store,
                    &definition.project_path,
                    definition.action.conversation_id.as_deref(),
                )
                .map_err(|error| TriggerError::Validation(error.detail()))?;
                if definition.source_type != spark_triggers::SOURCE_BOARD_REPLY {
                    return Ok(None);
                }
                let topic = definition.source["topic_id"].as_i64().unwrap();
                let project = &definition.project_path;
                let db = self.store.database();
                if let Some(host) = db.board_binding(project)? {
                    let page =
                        crate::board::remote_thread(&self.settings, &host, topic, 1, None, None)
                            .map_err(|error| TriggerError::Validation(error.detail()))?;
                    return Ok(Some((host, page["topic"]["last_id"].as_i64().unwrap())));
                }
                if !db.read(|read| read.board_topic_exists(project, topic))? {
                    return Err(TriggerError::Validation(
                        "Choose an existing board topic in this trigger's project.".into(),
                    ));
                }
                Ok(None)
            })
            .map_err(Into::into)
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

    pub fn dispatch_board_reply(
        &self,
        project_path: &str,
        topic_id: i64,
        reply_id: i64,
        author_id: Option<&str>,
        author: &str,
    ) -> WorkspaceResult<Vec<TriggerActivationOutcome>> {
        self.source_runtime()
            .process_board_reply(project_path, topic_id, reply_id, author_id, author)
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

/// Check at activation and again at delivery.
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
    ) -> WorkspaceResult<String> {
        let id = conversation_target(
            &self.store,
            &request.project_path,
            request.action.conversation_id.as_deref(),
        )?;
        if request.source_type == spark_triggers::SOURCE_SCHEDULE {
            request.delivery_id = request.source_payload["scheduled_at"]
                .as_str()
                .map(str::to_owned);
        }
        let inserted = if request.source_type == spark_triggers::SOURCE_BOARD_REPLY {
            self.append_local_reply(id, &request)?
        } else {
            let mut post = inbox::trigger_post(&request);
            if let Some(message) = request.action.message {
                post.payload["message"] = Value::String(message);
            }
            inbox::append(&self.store, id, post, "trigger")?
        };
        if inserted {
            inbox::process_conversation(&self.settings, &self.store, id)?;
        }
        Ok("Trigger delivered to conversation.".into())
    }
}

impl TriggerActivationSink for WorkspaceTriggerActivationSink {
    fn activate(&self, request: TriggerActivationRequest) -> spark_triggers::TriggerResult<String> {
        self.deliver_conversation(request)
            .map_err(|error| TriggerError::Validation(error.detail()))
    }
}
