use std::sync::{Arc, OnceLock};

use jiff::{SignedDuration, Timestamp};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::{json, Value};
use spark_storage::TriggerRepositories;

use crate::error::{TriggerError, TriggerResult};
use crate::models::{
    TriggerActivationOutcome, TriggerActivationRequest, TriggerDefinition, WebhookDispatchOutcome,
    WebhookHandleRequest, WebhookHandleResponse, SOURCE_BOARD_REPLY, SOURCE_POLL, SOURCE_SCHEDULE,
    SOURCE_WEBHOOK,
};
use crate::{authenticate_webhook_request, serialize_trigger, state};

pub trait TriggerActivationSink: Send + Sync {
    fn activate(&self, request: TriggerActivationRequest) -> TriggerResult<String>;
}

#[derive(Debug, Clone, Default)]
pub struct AcceptAllTriggerActivationSink;

impl TriggerActivationSink for AcceptAllTriggerActivationSink {
    fn activate(&self, _request: TriggerActivationRequest) -> TriggerResult<String> {
        Ok("Trigger fired successfully.".into())
    }
}

/// Bounds a whole poll request (connect, send and body) so one stalled
/// endpoint cannot hold up the trigger loop.
const POLL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Maximum poll response body size (4 MiB, matching `environments::MAX_RESPONSE_BYTES`).
pub const MAX_POLL_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

fn shared_poll_client() -> reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .timeout(POLL_TIMEOUT)
                .build()
                .expect("build poll client")
        })
        .clone()
}

/// A claimed poll trigger ready for its async HTTP fetch and synchronous
/// completion pass.
#[derive(Debug, Clone)]
pub struct DuePollTrigger {
    definition: TriggerDefinition,
    bound: TriggerDefinition,
    now: Timestamp,
}

/// Result of the synchronous half of a trigger tick: schedule outcomes,
/// reconciliation issues, and any due poll triggers to fetch asynchronously.
#[derive(Debug, Clone, Default)]
pub struct DueTriggerTick {
    pub outcomes: Vec<TriggerActivationOutcome>,
    pub issues: Vec<spark_storage::TriggerIssue>,
    pub due_polls: Vec<DuePollTrigger>,
}

#[derive(Clone)]
pub struct TriggerSourceRuntime {
    repositories: TriggerRepositories,
    sink: Arc<dyn TriggerActivationSink>,
    poll_client: reqwest::Client,
    poll_timeout: Option<std::time::Duration>,
}

impl TriggerSourceRuntime {
    pub fn new(repositories: TriggerRepositories) -> Self {
        Self::with_sink(repositories, AcceptAllTriggerActivationSink)
    }

    pub fn with_sink(
        repositories: TriggerRepositories,
        sink: impl TriggerActivationSink + 'static,
    ) -> Self {
        Self {
            repositories,
            sink: Arc::new(sink),
            poll_client: shared_poll_client(),
            poll_timeout: None,
        }
    }

    pub fn with_sink_arc(
        repositories: TriggerRepositories,
        sink: Arc<dyn TriggerActivationSink>,
    ) -> Self {
        Self {
            repositories,
            sink,
            poll_client: shared_poll_client(),
            poll_timeout: None,
        }
    }

    /// Replaces the poll request timeout. Only tests use it, to keep a
    /// stalled poll short; production polls use `POLL_TIMEOUT`.
    #[doc(hidden)]
    pub fn with_poll_timeout(self, timeout: std::time::Duration) -> Self {
        Self {
            poll_timeout: Some(timeout),
            ..self
        }
    }

    /// `now` is any std-convertible time, so callers need no particular time crate.
    pub async fn process_due_sources(
        &self,
        now: impl Into<std::time::SystemTime>,
    ) -> TriggerResult<Vec<TriggerActivationOutcome>> {
        Ok(self.process_due_sources_reporting(now).await?.0)
    }

    /// Synchronous half of a trigger tick: reconciles definitions, runs due
    /// schedule triggers, and claims due poll triggers without performing any
    /// network I/O. Async callers can run this inside `spawn_blocking` and
    /// await only [`Self::fetch_due_poll`] on the async runtime.
    pub fn prepare_due_sources(
        &self,
        now: impl Into<std::time::SystemTime>,
    ) -> TriggerResult<DueTriggerTick> {
        let now = Timestamp::try_from(now.into())
            .map_err(|error| TriggerError::Validation(format!("Invalid trigger time: {error}")))?;
        let mut outcomes = Vec::new();
        let mut due_polls = Vec::new();
        // ponytail: reconciles every registered project's triggers each tick,
        // so hand edits and removals apply without a restart; cache by
        // directory mtime if projects or triggers grow large.
        let reconciliation = self.repositories.reconcile()?;
        for definition in reconciliation.definitions {
            match definition.source_type.as_str() {
                SOURCE_SCHEDULE => {
                    outcomes.extend(self.process_schedule_source(&definition, now)?);
                }
                SOURCE_POLL => {
                    if let Some(due) = self.claim_due_poll_source(&definition, now)? {
                        due_polls.push(due);
                    }
                }
                _ => {}
            }
        }
        Ok(DueTriggerTick {
            outcomes,
            issues: reconciliation.issues,
            due_polls,
        })
    }

    /// Async HTTP fetch for a claimed poll trigger.
    pub async fn fetch_due_poll(&self, due: &DuePollTrigger) -> Result<Value, String> {
        self.fetch_poll_payload(&due.bound).await
    }

    /// Synchronous completion for a fetched poll trigger.
    pub fn finish_due_poll(
        &self,
        due: DuePollTrigger,
        fetch_result: Result<Value, String>,
    ) -> TriggerResult<Vec<TriggerActivationOutcome>> {
        let payload = match fetch_result {
            Ok(payload) => payload,
            Err(message) => {
                return self
                    .record_source_failure(
                        &due.definition,
                        due.now,
                        format!("Polling failed: {message}"),
                        Value::Null,
                    )
                    .map(|outcome| vec![outcome]);
            }
        };
        let items_path = string_source_field(&due.definition, "items_path");
        let item_id_path = string_source_field(&due.definition, "item_id_path");
        let Some(Value::Array(items)) = extract_json_path(&payload, &items_path) else {
            return self
                .record_source_failure(
                    &due.definition,
                    due.now,
                    "Polling failed: Poll source items_path did not resolve to a JSON array.",
                    Value::Null,
                )
                .map(|outcome| vec![outcome]);
        };

        let mut outcomes = Vec::new();
        for item in items {
            let Some(item_id) = extract_json_path(item, &item_id_path) else {
                continue;
            };
            if item_id.is_null() {
                continue;
            }
            outcomes.extend(self.execute_activation(
                &due.definition,
                json!({ "poll_item": item.clone() }),
                due.now,
                None,
                None,
            )?);
        }
        Ok(outcomes)
    }

    /// [`Self::process_due_sources`], also returning what the tick's
    /// reconciliation could not read.
    pub async fn process_due_sources_reporting(
        &self,
        now: impl Into<std::time::SystemTime>,
    ) -> TriggerResult<(
        Vec<TriggerActivationOutcome>,
        Vec<spark_storage::TriggerIssue>,
    )> {
        // ponytail: polls run one at a time, each bounded by POLL_TIMEOUT;
        // run them concurrently if there are many.
        let tick = self.prepare_due_sources(now)?;
        let mut outcomes = tick.outcomes;
        for due in tick.due_polls {
            let payload = self.fetch_due_poll(&due).await;
            outcomes.extend(self.finish_due_poll(due, payload)?);
        }
        Ok((outcomes, tick.issues))
    }

    pub fn process_schedule_source(
        &self,
        definition: &TriggerDefinition,
        now: Timestamp,
    ) -> TriggerResult<Vec<TriggerActivationOutcome>> {
        if definition.source_type != SOURCE_SCHEDULE {
            return Ok(Vec::new());
        }
        let states = self.repositories.runtime_state(&definition.project_path)?;
        // Fast path on a pooled read: skip BEGIN IMMEDIATE when the trigger is
        // inactive, not due, and its stored next_run_at already matches.
        let Some(current) = states.get(&definition.id)? else {
            return Ok(Vec::new());
        };
        if !current.is_active_for(definition) {
            return Ok(Vec::new());
        }
        let expected_due = state::schedule_due_at(definition, &current, now);
        let expected_next = state::compute_next_run_at_at(definition, &current, now);
        if expected_due.is_none() && current.next_run_at == expected_next {
            return Ok(Vec::new());
        }
        let mut due_at = None;
        // Claimed in one transaction, on an existing active row only.
        states.update_existing(&definition.id, |trigger_state| {
            if trigger_state.is_active_for(definition) {
                due_at = state::schedule_due_at(definition, trigger_state, now);
                trigger_state.next_run_at =
                    state::compute_next_run_at_at(definition, trigger_state, now);
            }
        })?;
        let Some(due_at) = due_at else {
            return Ok(Vec::new());
        };
        self.execute_activation(
            definition,
            json!({ "scheduled_at": state::datetime_to_iso(due_at) }),
            now,
            None,
            None,
        )
        .map(|outcome| outcome.into_iter().collect())
    }

    fn claim_due_poll_source(
        &self,
        definition: &TriggerDefinition,
        now: Timestamp,
    ) -> TriggerResult<Option<DuePollTrigger>> {
        if definition.source_type != SOURCE_POLL {
            return Ok(None);
        }
        let interval_seconds = definition
            .source
            .get("interval_seconds")
            .and_then(Value::as_i64)
            .ok_or_else(|| TriggerError::Validation("Poll interval is missing.".to_string()))?;
        let next_run_at = now
            .checked_add(SignedDuration::from_secs(interval_seconds))
            .map_err(|_| TriggerError::Validation("Poll interval is too large.".to_string()))?;
        let states = self.repositories.runtime_state(&definition.project_path)?;
        // Fast path on a pooled read: skip BEGIN IMMEDIATE when inactive or not yet due.
        let Some(current) = states.get(&definition.id)? else {
            return Ok(None);
        };
        if !current.is_active_for(definition)
            || state::parse_iso_datetime(current.next_run_at.as_deref())
                .is_some_and(|next_run_at| now < next_run_at)
        {
            return Ok(None);
        }
        let mut due = None;
        states.update_existing(&definition.id, |trigger_state| {
            if trigger_state.is_active_for(definition)
                && !state::parse_iso_datetime(trigger_state.next_run_at.as_deref())
                    .is_some_and(|next_run_at| now < next_run_at)
            {
                trigger_state.next_run_at = Some(state::datetime_to_iso(next_run_at));
                // Fetched with the private headers.
                due = Some(trigger_state.bind(definition.clone()));
            }
        })?;
        Ok(due.map(|bound| DuePollTrigger {
            definition: definition.clone(),
            bound,
            now,
        }))
    }

    pub async fn process_poll_source(
        &self,
        definition: &TriggerDefinition,
        now: Timestamp,
    ) -> TriggerResult<Vec<TriggerActivationOutcome>> {
        let Some(due) = self.claim_due_poll_source(definition, now)? else {
            return Ok(Vec::new());
        };
        let payload = self.fetch_due_poll(&due).await;
        self.finish_due_poll(due, payload)
    }

    /// Only the committed reply fires a follow. The periodic tick never replays board history.
    pub fn process_board_reply(
        &self,
        project_path: &str,
        topic_id: i64,
        reply_id: i64,
        author_id: Option<&str>,
        author: &str,
    ) -> TriggerResult<Vec<TriggerActivationOutcome>> {
        let project = self.repositories.reconcile_project(project_path)?;
        if let Some(issue) = project
            .issues
            .into_iter()
            .find(|issue| issue.trigger_id.is_none())
        {
            return Err(TriggerError::Validation(issue.error));
        }
        let mut outcomes = Vec::new();
        let now = Timestamp::now();
        for definition in project.definitions {
            if definition.source_type == SOURCE_BOARD_REPLY
                && definition.source["topic_id"] == topic_id
            {
                outcomes.extend(self.execute_activation(
                    &definition,
                    json!({"topic_id": topic_id, "reply_id": reply_id, "author": author}),
                    now,
                    Some(format!("board_reply:{reply_id}")),
                    author_id,
                )?);
            }
        }
        Ok(outcomes)
    }

    pub fn process_webhook(
        &self,
        request: WebhookHandleRequest,
    ) -> TriggerResult<WebhookDispatchOutcome> {
        let definition = authenticate_webhook_request(&self.repositories, &request)?;
        if definition.source_type != SOURCE_WEBHOOK {
            return Err(TriggerError::Validation(
                "Webhook key does not resolve to a webhook trigger.".to_string(),
            ));
        }
        let response = WebhookHandleResponse {
            ok: true,
            trigger_id: definition.id.clone(),
        };
        let activation = self
            .execute_activation(
                &definition,
                Value::Object(request.payload),
                Timestamp::now(),
                request.request_id.filter(|id| !id.trim().is_empty()),
                None,
            )?
            .ok_or_else(|| TriggerError::Validation("Webhook trigger is disabled.".to_string()))?;
        Ok(WebhookDispatchOutcome {
            response,
            activation,
        })
    }

    /// The definition as it reads now, with its private bindings, when it is
    /// still present and armed for the same content as `definition`; every
    /// dispatch rechecks this instead of trusting the list it came from.
    fn dispatchable(
        &self,
        definition: &TriggerDefinition,
    ) -> TriggerResult<Option<TriggerDefinition>> {
        let Ok(Some(current)) = self
            .repositories
            .definitions(&definition.project_path)?
            .get(&definition.id)
        else {
            return Ok(None);
        };
        let Some(state) = self
            .repositories
            .runtime_state(&definition.project_path)?
            .get(&definition.id)?
        else {
            return Ok(None);
        };
        // A local post never fires an activation for a remote topic with the same id.
        if current.source_type == SOURCE_BOARD_REPLY && state.board_binding.is_some() {
            return Ok(None);
        }
        let same = spark_storage::definition_fingerprint(&current)
            == spark_storage::definition_fingerprint(definition);
        Ok((same && state.is_active_for(&current)).then(|| state.bind(current)))
    }

    /// Fires a dispatchable trigger and records the outcome on its existing
    /// row; `None` when it is no longer dispatchable.
    fn execute_activation(
        &self,
        definition: &TriggerDefinition,
        source_payload: Value,
        timestamp: Timestamp,
        delivery_id: Option<String>,
        author_id: Option<&str>,
    ) -> TriggerResult<Option<TriggerActivationOutcome>> {
        let Some(definition) = self.dispatchable(definition)? else {
            return Ok(None);
        };
        // Compare against the current private binding, which can change independently of the file.
        if author_id.is_some() && author_id == definition.action.conversation_id.as_deref() {
            return Ok(None);
        }
        let definition = &definition;
        let sink_result = self.sink.activate(TriggerActivationRequest {
            trigger_id: definition.id.clone(),
            project_path: definition.project_path.clone(),
            trigger_name: definition.name.clone(),
            source_type: definition.source_type.clone(),
            action: definition.action.clone(),
            source_payload: source_payload.clone(),
            delivery_id,
        });
        let states = self.repositories.runtime_state(&definition.project_path)?;
        match sink_result {
            Ok(message) => {
                // Recorded on the latest state, in one transaction: a
                // switch-off or secret rotation during the activation
                // survives, and a removed activation is not recreated.
                let trigger_state = states.update_existing(&definition.id, |trigger_state| {
                    state::record_activation_success(
                        definition,
                        trigger_state,
                        timestamp,
                        message.clone(),
                    );
                })?;
                Ok(Some(TriggerActivationOutcome {
                    trigger_id: definition.id.clone(),
                    source_type: definition.source_type.clone(),
                    status: "success".to_string(),
                    message,
                    source_payload,
                    trigger: serialize_trigger(
                        definition.clone(),
                        trigger_state.unwrap_or_default(),
                        None,
                    ),
                }))
            }
            Err(error) => self
                .record_source_failure(definition, timestamp, error.to_string(), source_payload)
                .map(Some),
        }
    }

    fn record_source_failure(
        &self,
        definition: &TriggerDefinition,
        timestamp: Timestamp,
        message: impl Into<String>,
        source_payload: Value,
    ) -> TriggerResult<TriggerActivationOutcome> {
        let message = message.into();
        let trigger_state = self
            .repositories
            .runtime_state(&definition.project_path)?
            .update_existing(&definition.id, |trigger_state| {
                state::record_activation_failure(definition, trigger_state, timestamp, &message);
            })?
            .unwrap_or_default();
        Ok(TriggerActivationOutcome {
            trigger_id: definition.id.clone(),
            source_type: definition.source_type.clone(),
            status: "failed".to_string(),
            message,
            source_payload,
            trigger: serialize_trigger(definition.clone(), trigger_state, None),
        })
    }

    async fn fetch_poll_payload(&self, definition: &TriggerDefinition) -> Result<Value, String> {
        let url = string_source_field(definition, "url");
        let mut request = self.poll_client.get(url);
        if let Some(timeout) = self.poll_timeout {
            request = request.timeout(timeout);
        }
        let headers = poll_headers(definition)?;
        if !headers.is_empty() {
            request = request.headers(headers);
        }
        let response = request.send().await.map_err(|error| error.to_string())?;
        let mut response = response
            .error_for_status()
            .map_err(|error| error.to_string())?;
        let too_large =
            || format!("Poll response exceeded maximum size of {MAX_POLL_RESPONSE_BYTES} bytes.");
        if response
            .content_length()
            .is_some_and(|length| length > MAX_POLL_RESPONSE_BYTES as u64)
        {
            return Err(too_large());
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|error| error.to_string())? {
            if body.len().saturating_add(chunk.len()) > MAX_POLL_RESPONSE_BYTES {
                return Err(too_large());
            }
            body.extend_from_slice(&chunk);
        }
        serde_json::from_slice::<Value>(&body).map_err(|error| error.to_string())
    }
}

fn poll_headers(definition: &TriggerDefinition) -> Result<HeaderMap, String> {
    let mut headers = HeaderMap::new();
    let Some(source_headers) = definition.source.get("headers").and_then(Value::as_object) else {
        return Ok(headers);
    };
    for (key, value) in source_headers {
        let name = HeaderName::from_bytes(key.as_bytes()).map_err(|error| error.to_string())?;
        let value = HeaderValue::from_str(value.as_str().unwrap_or_default())
            .map_err(|error| error.to_string())?;
        headers.insert(name, value);
    }
    Ok(headers)
}

fn extract_json_path<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    let mut current = value;
    for part in path
        .split('.')
        .map(str::trim)
        .filter(|part| !part.is_empty())
    {
        let object = current.as_object()?;
        current = object.get(part)?;
    }
    Some(current)
}

fn string_source_field(definition: &TriggerDefinition, key: &str) -> String {
    definition
        .source
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}
