//! Agent (codergen) nodes: backend setup, named session leases, and the live
//! event sink that persists an execution's activity and transcript.

use std::collections::BTreeMap;
use std::fs;
use std::sync::{Arc, Mutex};

use attractor_core::{FailureKind, Outcome};
use serde_json::{json, Value};
use spark_agent_adapter::codergen::CodergenEvent;
use spark_common::debug::{agent_trace_enabled, AGENT_TRACE_FILE_NAME};
use spark_common::events::TurnStreamEvent;
use spark_common::segments::{event_parent_call_id, normalize_tool_call_payload};
use spark_storage::append_jsonl;
use spark_storage::conversation::TranscriptSegment;

use super::{HandlerRuntime, RuntimeHandlerRunner};
use crate::codergen::{codergen_outcome, RuntimeCodergen};
use crate::executor::RuntimeNodeError;

/// How long streamed growth may wait for its record while the backend runs.
const LIVE_FLUSH_INTERVAL: std::time::Duration = std::time::Duration::from_millis(250);

/// What an execution's transcript projection carries between events.
#[derive(Default)]
struct Projection {
    /// Each projected segment's order, by segment ID, so a segment updated
    /// in place keeps the place it was first shown.
    orders: BTreeMap<String, i64>,
    /// The subagent call each recorded segment runs under, open or closed,
    /// so a late update to a closed segment stays nested.
    parents: BTreeMap<String, String>,
    /// Each still-open segment's latest record, which streamed deltas grow.
    open: BTreeMap<String, TranscriptSegment>,
    /// The segment streamed deltas grew since its last record, with the
    /// sequence of its last delta. Only one is held, so every record covers
    /// all events through its sequence and recovery resumes exactly after
    /// the last one.
    pending: Option<(TranscriptSegment, u64)>,
}

impl Projection {
    /// Notes a recorded segment's order and whether it is still open.
    fn record(&mut self, segment: &TranscriptSegment) {
        self.orders
            .entry(segment.id.clone())
            .or_insert(segment.order);
        if let Some(parent_call_id) = &segment.parent_call_id {
            self.parents
                .insert(segment.id.clone(), parent_call_id.clone());
        }
        if spark_common::segments::is_open_segment_status(&segment.status) {
            self.open.insert(segment.id.clone(), segment.clone());
        } else {
            self.open.remove(&segment.id);
        }
    }

    fn append(
        &mut self,
        activity: &spark_storage::ActivityRepository,
        committed_at: &str,
        source_event_sequence: u64,
        mut segment: TranscriptSegment,
    ) -> spark_storage::Result<()> {
        let revision = activity.next_transcript_revision()?;
        segment.order = *self
            .orders
            .entry(segment.id.clone())
            .or_insert(revision as i64 - 2);
        self.record(&segment);
        activity.append_transcript(&spark_storage::TranscriptRecord::SegmentUpsert {
            revision,
            committed_at: committed_at.to_string(),
            source_event_sequence,
            segment,
        })
    }

    /// Records what streamed deltas grew, such as a subagent's partial text
    /// or a running tool's output. Returns whether anything was recorded.
    fn flush(
        &mut self,
        activity: &spark_storage::ActivityRepository,
        committed_at: &str,
    ) -> spark_storage::Result<bool> {
        let Some((segment, last)) = self.pending.take() else {
            return Ok(false);
        };
        self.append(activity, committed_at, last, segment)?;
        Ok(true)
    }

    /// The segment a delta grows: its unrecorded growth or its last record.
    /// Another segment's growth is recorded first.
    fn growing(
        &mut self,
        activity: &spark_storage::ActivityRepository,
        id: &str,
        committed_at: &str,
    ) -> spark_storage::Result<Option<TranscriptSegment>> {
        match self.pending.take() {
            Some((segment, _)) if segment.id == id => return Ok(Some(segment)),
            Some((segment, last)) => self.append(activity, committed_at, last, segment)?,
            None => {}
        }
        Ok(self.open.get(id).cloned())
    }

    /// Grows a segment by one streamed delta without recording it, and
    /// reports whether the event was such a delta.
    // ponytail: growth is recorded at the next event, a switch to another
    // segment, the live interval or the stream's end, not per delta, as
    // rewriting the growing text per delta in the append-only transcript is
    // quadratic. Tightly interleaved streams still record about once per switch.
    fn grow(
        &mut self,
        activity: &spark_storage::ActivityRepository,
        unit: &Value,
        event: Option<&TurnStreamEvent>,
        stored: &spark_storage::ActivityEvent,
    ) -> spark_storage::Result<bool> {
        let Some(delta) = unit["content_delta"].as_str() else {
            return Ok(false);
        };
        let committed_at = stored.committed_at.as_str();
        let parent_call_id = event.and_then(event_parent_call_id);
        let segment = match unit["kind"].as_str() {
            // A running tool's output, naming its call only by item ID.
            Some("tool_call_updated") if unit["tool_call"].is_null() => {
                let Some(item_id) = unit["source"]["item_id"].as_str() else {
                    return Ok(true);
                };
                let id = format!("segment-tool-{item_id}");
                let Some(mut segment) = self.growing(activity, &id, committed_at)? else {
                    return Ok(true);
                };
                let tool_call = segment.tool_call.get_or_insert_with(|| json!({}));
                let mut output = tool_call["output"].as_str().unwrap_or_default().to_string();
                spark_common::segments::append_bounded_tool_output(&mut output, delta);
                tool_call["output"] = json!(output);
                if segment.parent_call_id.is_none() {
                    segment.parent_call_id = parent_call_id;
                }
                if let Some(parent_call_id) = &segment.parent_call_id {
                    tool_call["parent_call_id"] = json!(parent_call_id);
                }
                segment
            }
            // A subagent's text, kept even if it never completes.
            Some("content_delta") if parent_call_id.is_some() => {
                let Some((id, kind)) = event.and_then(subagent_content_segment) else {
                    return Ok(true);
                };
                let mut segment = match self.growing(activity, &id, committed_at)? {
                    Some(segment) => segment,
                    None => match content_segment(&id, kind, unit, parent_call_id, committed_at) {
                        Some(segment) => segment,
                        None => return Ok(true),
                    },
                };
                segment.content.push_str(delta);
                segment
            }
            _ => return Ok(false),
        };
        let mut segment = segment;
        segment.updated_at = committed_at.to_string();
        self.pending = Some((segment, stored.sequence));
        Ok(true)
    }
}

/// Whether a live transcript write failed; nothing is recorded after one.
fn failed(sink_error: &Mutex<Option<String>>) -> bool {
    sink_error
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .is_some()
}

/// Runs one transcript write on the held projection unless a live write
/// already failed, and records its failure before the projection is
/// released: a later record would move the recovery point past what was
/// lost. None when it was skipped.
fn write_live<T>(
    projection: &mut Projection,
    sink_error: &Mutex<Option<String>>,
    write: impl FnOnce(&mut Projection) -> spark_storage::Result<T>,
) -> Option<spark_storage::Result<T>> {
    if failed(sink_error) {
        return None;
    }
    let written = write(projection);
    if let Err(error) = &written {
        sink_error
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .get_or_insert(error.to_string());
    }
    Some(written)
}

/// [`write_live`] on the shared projection, waiting for any write in progress.
fn project_live<T>(
    projection: &Mutex<Projection>,
    sink_error: &Mutex<Option<String>>,
    write: impl FnOnce(&mut Projection) -> spark_storage::Result<T>,
) -> Option<spark_storage::Result<T>> {
    write_live(
        &mut projection
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()),
        sink_error,
        write,
    )
}

/// A unit as the turn stream event it serializes, when it is one.
fn unit_event(unit: &Value) -> Option<TurnStreamEvent> {
    serde_json::from_value(unit.clone()).ok()
}

/// A subagent's text segment ID and kind, shared by its deltas and its
/// completion.
fn subagent_content_segment(event: &TurnStreamEvent) -> Option<(String, &'static str)> {
    use spark_common::events::TurnStreamChannel;
    use spark_common::segments::{assistant_segment_id, plan_segment_id, reasoning_segment_id};
    event_parent_call_id(event)?;
    Some(match event.channel.clone()? {
        TurnStreamChannel::Reasoning => (reasoning_segment_id("response", event), "reasoning"),
        TurnStreamChannel::Plan => (plan_segment_id("response", event), "plan"),
        _ => (assistant_segment_id("response", event), "assistant_message"),
    })
}

fn content_segment(
    id: &str,
    kind: &str,
    unit: &Value,
    parent_call_id: Option<String>,
    committed_at: &str,
) -> Option<TranscriptSegment> {
    serde_json::from_value(json!({
        "id": id, "turn_id": "response", "kind": kind, "role": "assistant",
        "status": "streaming", "timestamp": committed_at, "updated_at": committed_at,
        "source": unit.get("source"), "parent_call_id": parent_call_id,
    }))
    .ok()
}

/// Append the transcript records one persisted execution event produces, if
/// any. Streaming deltas are held until the next event and cost no reads.
fn project_execution_event(
    activity: &spark_storage::ActivityRepository,
    stored: &spark_storage::ActivityEvent,
    projection: &mut Projection,
) -> spark_storage::Result<()> {
    let unit = stored
        .event
        .get("payload")
        .and_then(|payload| payload.get("turn_stream_event"));
    let event = unit.and_then(unit_event);
    if let Some(unit) = unit {
        if projection.grow(activity, unit, event.as_ref(), stored)? {
            return Ok(());
        }
    }
    projection.flush(activity, &stored.committed_at)?;
    if stored.event.get("type").and_then(Value::as_str) == Some("prompt_resolved") {
        let prompt = stored
            .event
            .get("prompt")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let turn = serde_json::from_value(json!({
            "id": "prompt", "role": "user", "kind": "message", "content": prompt,
            "status": "complete", "timestamp": stored.committed_at,
        }))
        .map_err(|source| spark_storage::StorageError::JsonWrite {
            path: activity.transcript_path(),
            source,
        })?;
        return activity.append_transcript(&spark_storage::TranscriptRecord::TurnUpsert {
            revision: activity.next_transcript_revision()?,
            committed_at: stored.committed_at.clone(),
            source_event_sequence: stored.sequence,
            turn,
        });
    }
    let Some(unit) = unit else {
        return Ok(());
    };
    let kind = unit.get("kind").and_then(Value::as_str).unwrap_or_default();
    // A running tool, such as a subagent reporting progress, is shown live;
    // an output delta without its call adds nothing.
    let tool_call_id = unit
        .get("tool_call")
        .and_then(spark_common::segments::tool_call_id);
    if matches!(kind, "tool_call_started" | "tool_call_updated") && tool_call_id.is_none() {
        return Ok(());
    }
    if !matches!(
        kind,
        "content_completed"
            | "tool_call_started"
            | "tool_call_updated"
            | "tool_call_completed"
            | "tool_call_failed"
            | "request_user_input_requested"
            | "context_compaction_completed"
            | "warning"
            | "user_message_delivered"
            | "user_message_not_delivered"
    ) {
        return Ok(());
    }
    let channel = unit
        .get("channel")
        .and_then(Value::as_str)
        .unwrap_or("assistant");
    let segment_kind = match kind {
        "tool_call_started" | "tool_call_updated" | "tool_call_completed" | "tool_call_failed" => {
            "tool_call"
        }
        "request_user_input_requested" => "request_user_input",
        "context_compaction_completed" => "context_compaction",
        "warning" => "agent_event",
        "user_message_delivered" | "user_message_not_delivered" => "user_message",
        _ => match channel {
            "reasoning" => "reasoning",
            "plan" => "plan",
            _ => "assistant_message",
        },
    };
    let id = if segment_kind == "user_message" {
        format!(
            "segment-user-message-{}",
            unit["source"]["item_id"].as_str().unwrap_or_default()
        )
    } else if let Some(call_id) = tool_call_id.filter(|_| segment_kind == "tool_call") {
        format!("segment-tool-{call_id}")
    } else if let Some((id, _)) = event.as_ref().and_then(subagent_content_segment) {
        id
    } else {
        unit.get("id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("event-{}", stored.sequence))
    };
    let segment = if kind == "user_message_not_delivered" {
        // A message the turn never read is marked failed where it was sent,
        // as chat shows it.
        let sent = activity
            .read_transcript_records()?
            .into_iter()
            .rev()
            .find_map(|record| match record {
                spark_storage::TranscriptRecord::SegmentUpsert { segment, .. }
                    if segment.kind == "user_message" && segment.id == id =>
                {
                    Some(segment)
                }
                _ => None,
            });
        let Some(mut segment) = sent else {
            return Ok(());
        };
        segment.status = "failed".to_string();
        segment.error = unit
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_owned);
        segment.updated_at = stored.committed_at.clone();
        segment
    } else {
        let status = match (kind, unit.get("status").and_then(Value::as_str)) {
            ("tool_call_failed", _) | (_, Some("failed")) => "failed",
            ("tool_call_started" | "tool_call_updated", Some("completed")) => "complete",
            ("tool_call_started" | "tool_call_updated", _) => "running",
            _ => "complete",
        };
        // A completion's text, as its message or, failing that, its delta.
        let content = ["message", "content", "content_delta"]
            .iter()
            .find_map(|key| unit[*key].as_str().filter(|text| !text.is_empty()))
            .unwrap_or_default();
        let mut segment = json!({
            "id": id, "turn_id": "response",
            "kind": segment_kind,
            "role": if segment_kind == "user_message" { "user" } else { "assistant" },
            "status": status,
            "timestamp": stored.committed_at, "updated_at": stored.committed_at,
            "content": content,
            "tool_call": unit.get("tool_call").map(normalize_tool_call_payload),
            "request_user_input": unit.get("request_user_input"),
            "source": unit.get("source"),
        });
        if status != "running" {
            segment["completed_at"] = json!(stored.committed_at);
        }
        if kind == "warning" {
            segment["category"] = json!("warning");
        }
        // An update without output keeps what the call has streamed.
        if let Some(streamed) = projection
            .open
            .get(&id)
            .and_then(|running| running.tool_call.as_ref())
            .map(|tool_call| &tool_call["output"])
            .filter(|output| output.is_string())
        {
            if segment["tool_call"]["output"].is_null() && segment["tool_call"].is_object() {
                segment["tool_call"]["output"] = streamed.clone();
            }
        }
        // A completion without text keeps what its deltas streamed.
        if segment["content"] == "" {
            if let Some(streamed) = projection
                .open
                .get(&id)
                .map(|open| open.content.as_str())
                .filter(|content| !content.is_empty())
            {
                segment["content"] = json!(streamed);
            }
        }
        // A subagent's text and calls nest under the call that spawned it,
        // as known from this event or the segment's earlier record.
        if let Some(parent_call_id) = event
            .as_ref()
            .and_then(event_parent_call_id)
            .or_else(|| projection.parents.get(&id).cloned())
        {
            if segment["tool_call"].is_object() {
                segment["tool_call"]["parent_call_id"] = json!(parent_call_id);
            }
            segment["parent_call_id"] = json!(parent_call_id);
        }
        serde_json::from_value(segment).map_err(|source| {
            spark_storage::StorageError::JsonWrite {
                path: activity.transcript_path(),
                source,
            }
        })?
    };
    projection.append(activity, &stored.committed_at, stored.sequence, segment)
}

fn externalize_codergen_tool_output(
    activity: &spark_storage::ActivityRepository,
    event: &mut CodergenEvent,
) -> spark_storage::Result<()> {
    let kind = event
        .payload
        .get("turn_stream_event")
        .and_then(|event| event.get("kind"))
        .or_else(|| event.payload.get("kind"))
        .and_then(Value::as_str);
    if !matches!(kind, Some("tool_call_completed" | "tool_call_failed")) {
        return Ok(());
    }
    let normalized_id = event
        .payload
        .get("turn_stream_event")
        .and_then(|event| event.get("tool_call"))
        .and_then(spark_common::segments::tool_call_id);
    if let Some(id) = normalized_id {
        let bounded = {
            let tool_call = event
                .payload
                .get_mut("turn_stream_event")
                .and_then(Value::as_object_mut)
                .and_then(|event| event.get_mut("tool_call"));
            let Some(tool_call) = tool_call else {
                return Ok(());
            };
            activity.externalize_tool_output(&id, tool_call)?;
            tool_call.clone()
        };
        if let Some(tool_event) = event
            .payload
            .get_mut("tool_event")
            .filter(|tool_event| {
                spark_common::segments::tool_call_id(tool_event).as_deref() == Some(id.as_str())
            })
            .and_then(Value::as_object_mut)
        {
            for key in [
                "output",
                "output_size",
                "output_truncated",
                "output_artifact",
            ] {
                if let Some(value) = bounded.get(key) {
                    tool_event.insert(key.to_string(), value.clone());
                }
            }
        }
        return Ok(());
    }
    let Some(tool_event) = event.payload.get_mut("tool_event") else {
        return Ok(());
    };
    let Some(id) = spark_common::segments::tool_call_id(tool_event) else {
        return Ok(());
    };
    activity.externalize_tool_output(&id, tool_event)
}

/// Sessions held by running nodes, by run id and session name, so two
/// nodes never drive one provider session at once.
static SESSIONS_IN_USE: Mutex<BTreeMap<(String, String), String>> = Mutex::new(BTreeMap::new());

struct SessionLease((String, String));

impl SessionLease {
    /// Holds `name` for `node_id`, or names the node already holding it.
    fn acquire(run_id: &str, name: &str, node_id: &str) -> std::result::Result<Self, String> {
        let key = (run_id.to_string(), name.to_string());
        let mut in_use = SESSIONS_IN_USE
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(holder) = in_use.get(&key) {
            return Err(holder.clone());
        }
        in_use.insert(key.clone(), node_id.to_string());
        Ok(Self(key))
    }
}

impl Drop for SessionLease {
    fn drop(&mut self) {
        SESSIONS_IN_USE
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(&self.0);
    }
}

fn write_agent_trace_event(trace_path: Option<&std::path::Path>, event: &CodergenEvent) {
    if !should_write_agent_trace(event) {
        return;
    }
    let Some(trace_path) = trace_path else {
        return;
    };
    if let Some(parent) = trace_path.parent() {
        if let Err(error) = fs::create_dir_all(parent) {
            eprintln!("failed to create agent trace directory: {error}");
            return;
        }
    }
    if let Err(error) = append_jsonl(trace_path, event) {
        eprintln!("failed to append agent trace event: {error}");
    }
}

fn should_write_agent_trace(event: &CodergenEvent) -> bool {
    matches!(
        event.event_type.as_str(),
        "rust_agent_session_event" | "rust_agent_raw_log_line"
    )
}

impl RuntimeHandlerRunner {
    pub(super) fn execute_codergen(
        &self,
        runtime: HandlerRuntime,
    ) -> std::result::Result<Outcome, RuntimeNodeError> {
        let execution_root = runtime.run_paths.as_ref().map(|paths| {
            paths
                .logs_dir()
                .join(&runtime.node_id)
                .join("executions")
                .join(format!("{}-{}", runtime.stage_index, runtime.attempt))
        });
        let activity = execution_root
            .as_ref()
            .map(spark_storage::ActivityRepository::new);
        let projection = Arc::new(Mutex::new(Projection::default()));
        if let Some(activity) = activity.as_ref() {
            // Events a crash left after the last transcript record are
            // projected here, once; the live sink never rereads history.
            let mut projection = projection
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            (|| {
                let records = activity.read_transcript_records()?;
                for record in &records {
                    if let spark_storage::TranscriptRecord::SegmentUpsert { segment, .. } = record {
                        projection.record(segment);
                    }
                }
                let committed = records
                    .last()
                    .map_or(0, |record| record.source_event_sequence());
                let mut events = activity.read_events()?;
                if events.is_empty() {
                    events.push(activity.append_event(
                        json!({"type": "prompt_resolved", "prompt": runtime.prompt}),
                        crate::events::utc_timestamp(),
                    )?);
                }
                events
                    .iter()
                    .filter(|stored| stored.sequence > committed)
                    .try_for_each(|stored| {
                        project_execution_event(activity, stored, &mut projection)
                    })
            })()
            .map_err(|error: spark_storage::StorageError| {
                RuntimeNodeError::runtime(error.to_string())
            })?;
        }
        let root_run_id = runtime
            .context
            .get("internal.root_run_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(runtime.run_id.as_str())
            .to_string();
        let workdir_key = runtime
            .node
            .runtime
            .as_ref()
            .and_then(|config| config.workdir_from.as_deref())
            .map(str::trim)
            .filter(|key| !key.is_empty());
        let agent_workdir = match workdir_key {
            Some(key) => match crate::manager_loop::resolve_context_workdir(
                &runtime.context,
                &runtime.run_workdir,
                key,
                "runtime.workdir_from",
            ) {
                Ok(path) => path,
                Err(reason) => {
                    return Ok(Outcome::error(FailureKind::Runtime, reason, Some(false)));
                }
            },
            None => runtime.run_workdir.clone(),
        };
        let session_name = runtime
            .node
            .runtime
            .as_ref()
            .and_then(|config| config.session.clone());
        let _session_lease = match session_name.as_deref() {
            Some(name) => match SessionLease::acquire(&runtime.run_id, name, &runtime.node_id) {
                Ok(lease) => Some(lease),
                Err(holder) => {
                    return Ok(Outcome::error(
                        FailureKind::Runtime,
                        format!("session '{name}' is already in use by running node '{holder}'"),
                        Some(false),
                    ));
                }
            },
            None => None,
        };
        // A child run's sessions belong to its parent's subflow node.
        let session_scope = runtime
            .context
            .get("internal.parent_node_id")
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .unwrap_or("run")
            .to_string();
        let session = session_name
            .clone()
            .map(|name| spark_agent_adapter::CodergenSession {
                handle: crate::context::session_entry(&runtime.context, "named", &name)
                    .and_then(|value| serde_json::from_value(value).ok()),
                history_path: runtime.run_paths.as_ref().map(|paths| {
                    paths
                        .root
                        .join("sessions")
                        .join(&session_scope)
                        .join(format!("{name}.json"))
                }),
                name,
            });
        let owner_clarifications = match runtime.run_paths.as_ref() {
            Some(paths) => {
                crate::clarification::owner_answers(paths).map_err(RuntimeNodeError::runtime)?
            }
            None => Vec::new(),
        };
        let Some(settings) = runtime.agent_settings.get(&runtime.node_id).cloned() else {
            return Ok(Outcome::error(
                FailureKind::Runtime,
                format!(
                    "node '{}' has no agent settings: its run resolved none at launch",
                    runtime.node_id
                ),
                Some(false),
            ));
        };
        let clarification_interrupted = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut codergen = if let Some(factory) = self.codergen_backend_factory.as_ref() {
            RuntimeCodergen::with_boxed_backend(
                runtime.handler_graph.clone(),
                runtime.logs_root.clone(),
                {
                    let mut backend = match (
                        self.codergen_intervention_broker.as_ref().zip(self.rust_llm_client.as_ref()),
                        runtime.context.get("internal.llm_profiles_snapshot"),
                    ) {
                        (Some((broker, base_client)), Some(value)) => {
                            let profiles = serde_json::from_value(value.clone())
                                .map_err(|_| RuntimeNodeError::runtime("Invalid captured LLM profiles."))?;
                            let env = spark_common::paths::utf8_env_vars();
                            let client = if let Some(value) = runtime.context.get("internal.execution_configuration_snapshot") {
                                let configuration: spark_storage::settings::ExecutionConfiguration = serde_json::from_value(value.clone()).map_err(|_| RuntimeNodeError::runtime("Invalid captured execution configuration."))?;
                                base_client.clone().with_execution_environment(&configuration.providers.execution_environment(&env)).map_err(|_| RuntimeNodeError::runtime("Unable to initialize captured provider connections."))?
                            } else { base_client.clone() };
                            let client = client.with_profile_definitions(profiles, &env)
                                .map_err(|_| RuntimeNodeError::runtime("Unable to initialize captured LLM profiles; check credential environment references."))?;
                            Box::new(spark_agent_adapter::RustLlmCodergenBackend::with_intervention_broker(client, broker.clone()))
                                as Box<dyn spark_agent_adapter::CodergenBackend>
                        }
                        _ => factory(),
                    };
                    let text_only = runtime
                        .node
                        .contracts
                        .as_ref()
                        .and_then(|contracts| contracts.runtime_mode.as_deref())
                        .is_some_and(|mode| {
                            mode.trim().to_ascii_lowercase().replace('-', "_") == "text_only"
                        });
                    if runtime.run_paths.is_some() || runtime.cancel.is_some() {
                        let check_runtime = runtime.clone();
                        backend.set_cancel_check(Arc::new(move || check_runtime.stop_requested()));
                    }
                    if runtime.run_paths.is_some() && !text_only {
                        let runner = self.clone();
                        let question_runtime = runtime.clone();
                        let interrupted = clarification_interrupted.clone();
                        backend.set_clarification_handler(Arc::new(move |params| {
                            runner.start_agent_clarification(
                                &question_runtime,
                                params,
                                interrupted.clone(),
                            )
                        }));
                    }
                    backend
                },
            )
        } else {
            RuntimeCodergen::simulation(runtime.handler_graph.clone(), runtime.logs_root.clone())
        }
        .with_agent_settings(settings)
        .with_runtime_context(Some(agent_workdir), {
            let run_id = runtime
                .context
                .get("internal.run_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or(runtime.run_id.as_str())
                .to_string();
            let run_workdir = runtime.run_workdir.to_string_lossy().to_string();
            let mut metadata = BTreeMap::from([
                (
                    spark_agent_adapter::RUN_ID_METADATA_KEY.to_string(),
                    json!(run_id),
                ),
                ("spark.runtime.root_run_id".to_string(), json!(root_run_id)),
                (
                    "spark.runtime.run_workdir".to_string(),
                    json!(run_workdir.clone()),
                ),
            ]);
            if !run_workdir.trim().is_empty() {
                metadata.insert(
                    spark_agent_adapter::PROJECT_PATH_METADATA_KEY.to_string(),
                    json!(run_workdir),
                );
            }
            if let Some(configuration) = runtime.context.get("internal.execution_configuration_snapshot") {
                metadata.insert("spark.execution.settings".into(), json!({"configuration": configuration}));
            }
            if let Some(root) = execution_root.as_ref() {
                metadata.insert("spark.runtime.execution_root".to_string(), json!(root));
            }
            if let Some(work) = runtime.context.get(crate::PROJECT_WORK_DIR_KEY) {
                metadata.insert(
                    spark_agent_adapter::PROJECT_WORK_DIR_METADATA_KEY.to_string(),
                    work.clone(),
                );
            }
            metadata
        })
        .with_session(session)
        .with_owner_clarifications(owner_clarifications);
        // Persist detailed codergen events in the owning execution while the
        // node runs, then materialize completed logical units into its transcript.
        let live_sink_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let trace_enabled = runtime
            .context
            .get("internal.execution_configuration_snapshot")
            .and_then(|value| value["agents"]["native"]["agent_trace"].as_bool())
            .unwrap_or_else(agent_trace_enabled);
        let trace_path = execution_root
            .as_ref()
            .filter(|_| trace_enabled)
            .map(|root| root.join(AGENT_TRACE_FILE_NAME));
        let has_event_destination =
            self.external_event_sink.is_some() || runtime.run_paths.is_some();
        let live_sink = has_event_destination.then(|| {
            let run_id = runtime.run_id.clone();
            let node_id = runtime.node_id.clone();
            let runner = self.clone();
            let sink_error = Arc::clone(&live_sink_error);
            let trace_path = trace_path.clone();
            let activity = activity.clone();
            let projection = Arc::clone(&projection);
            let sink_runtime = runtime.clone();
            Arc::new(move |mut event: spark_agent_adapter::CodergenEvent| {
                if let Some((active, estimated_tokens)) = event.thinking_state() {
                    let thinking = crate::events::NodeThinking {
                        node_id: node_id.clone(),
                        stage_index: sink_runtime.stage_index,
                        attempt: sink_runtime.attempt,
                        active,
                        estimated_tokens,
                    };
                    // A container worker has no observer; its host publishes this.
                    if let Some(sink) = &runner.external_event_sink {
                        let _ = sink(crate::events::codergen_adapter_event(
                            &run_id,
                            &node_id,
                            crate::events::NODE_THINKING_ADAPTER_EVENT,
                            json!(thinking),
                        ));
                    }
                    runner.publish_node_thinking(&run_id, thinking);
                    return;
                }
                write_agent_trace_event(trace_path.as_deref(), &event);
                // After a failed write, a later record would move the recovery
                // point past the event that was missed.
                if failed(&sink_error) {
                    return;
                }
                if let Some(activity) = activity.as_ref() {
                    if let Err(error) = externalize_codergen_tool_output(activity, &mut event) {
                        let mut slot = sink_error
                            .lock()
                            .unwrap_or_else(|poison| poison.into_inner());
                        if slot.is_none() {
                            *slot = Some(error.to_string());
                        }
                        return;
                    }
                }
                let value = serde_json::to_value(&event).unwrap_or_else(|_| json!({}));
                let append_result = if let Some(activity) = activity.as_ref() {
                    let Some(appended) = project_live(&projection, &sink_error, |projection| {
                        let stored =
                            activity.append_event(value, crate::events::utc_timestamp())?;
                        project_execution_event(activity, &stored, projection)
                    }) else {
                        return;
                    };
                    appended.map_err(|error| {
                        crate::error::RuntimeStorageError::InvalidRuntimeGraph {
                            reason: error.to_string(),
                        }
                    })
                } else {
                    let raw_event = crate::events::codergen_adapter_event(
                        &run_id,
                        &node_id,
                        &event.event_type,
                        serde_json::to_value(&event.payload).unwrap_or_else(|_| json!({})),
                    );
                    runner.emit(&sink_runtime, raw_event)
                };
                // Published only: the execution activity is its durable record.
                let publish_result = if let Some(sink) = runner
                    .external_event_sink
                    .as_ref()
                    .filter(|_| activity.is_some())
                {
                    sink(crate::events::codergen_adapter_event(
                        &run_id,
                        &node_id,
                        &event.event_type,
                        serde_json::to_value(&event.payload).unwrap_or_else(|_| json!({})),
                    ))
                } else {
                    Ok(())
                };
                match append_result.and(publish_result) {
                    Ok(()) => {
                        if activity.is_some() {
                            if let Some(observer) = &runner.run_event_observer {
                                observer(&run_id);
                            }
                        }
                    }
                    Err(error) => {
                        let mut slot = sink_error
                            .lock()
                            .unwrap_or_else(|poison| poison.into_inner());
                        if slot.is_none() {
                            *slot = Some(error.to_string());
                        }
                    }
                }
            }) as spark_agent_adapter::CodergenEventSink
        });
        // Streamed growth shows within the live interval while the backend
        // runs, even when no other event follows it.
        let flusher = activity.clone().map(|activity| {
            let projection = Arc::clone(&projection);
            let sink_error = Arc::clone(&live_sink_error);
            let observer = self.run_event_observer.clone();
            let external_event_sink = self.external_event_sink.clone();
            let run_id = runtime.run_id.clone();
            let node_id = runtime.node_id.clone();
            let (stop, stopped) = std::sync::mpsc::channel::<()>();
            let handle = std::thread::spawn(move || {
                while stopped.recv_timeout(LIVE_FLUSH_INTERVAL)
                    == Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                {
                    let flushed = project_live(&projection, &sink_error, |projection| {
                        projection.flush(&activity, &crate::events::utc_timestamp())
                    });
                    match flushed {
                        Some(Ok(true)) => {
                            if let Some(sink) = &external_event_sink {
                                if let Err(error) = sink(crate::events::codergen_adapter_event(
                                    &run_id,
                                    &node_id,
                                    "transcript_flushed",
                                    json!({}),
                                )) {
                                    sink_error
                                        .lock()
                                        .unwrap_or_else(|poison| poison.into_inner())
                                        .get_or_insert(error.to_string());
                                    continue;
                                }
                            }
                            if let Some(observer) = &observer {
                                observer(&run_id);
                            }
                        }
                        _ => {}
                    }
                }
            });
            (stop, handle)
        });
        let execution =
            codergen.execute_with_event_sink(&runtime.node_id, runtime.context.clone(), live_sink);
        if let Some((stop, handle)) = flusher {
            drop(stop);
            let _ = handle.join();
        }
        // What the stream grew last is kept, even when it ends incomplete.
        if let Some(activity) = activity.as_ref() {
            if let Some(Err(error)) = project_live(&projection, &live_sink_error, |projection| {
                projection.flush(activity, &crate::events::utc_timestamp())
            }) {
                return Err(RuntimeNodeError::runtime(error.to_string()));
            }
        }
        let execution = execution.map_err(|error| {
            if clarification_interrupted.load(std::sync::atomic::Ordering::Relaxed) {
                RuntimeNodeError::terminal(error.to_string())
            } else {
                RuntimeNodeError::runtime(error.to_string())
            }
        })?;
        if let Some(error) = live_sink_error
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .take()
        {
            return Err(RuntimeNodeError::runtime(error));
        }
        // Text-only completions never stream a content event, so the final
        // response text would otherwise be invisible to the execution
        // transcript. Journal a synthetic completion for those.
        // A subagent's text is not the node's.
        let streamed_assistant_content = execution.events.iter().any(|event| {
            event.payload.get("turn_stream_event").is_some_and(|unit| {
                matches!(
                    unit["kind"].as_str(),
                    Some("content_delta" | "content_completed")
                ) && unit_event(unit)
                    .as_ref()
                    .and_then(event_parent_call_id)
                    .is_none()
            })
        });
        if has_event_destination
            && !streamed_assistant_content
            && !execution.response_text.trim().is_empty()
        {
            if let Some(activity) = activity.as_ref() {
                let committed_at = crate::events::utc_timestamp();
                let event = activity
                    .append_event(
                        json!({"event_type": "final_response_text", "payload": {
                            "turn_stream_event": {"kind": "content_completed", "channel": "assistant",
                            "message": execution.response_text}
                        }}),
                        committed_at.clone(),
                    )
                    .map_err(|error| RuntimeNodeError::runtime(error.to_string()))?;
                let revision = activity
                    .next_transcript_revision()
                    .map_err(|error| RuntimeNodeError::runtime(error.to_string()))?;
                activity
                    .append_transcript(&spark_storage::TranscriptRecord::SegmentUpsert {
                        revision,
                        committed_at: committed_at.clone(),
                        source_event_sequence: event.sequence,
                        segment: serde_json::from_value(json!({
                            "id": "final-response", "turn_id": "response", "order": revision as i64,
                            "kind": "assistant_message", "role": "assistant", "status": "complete",
                            "timestamp": committed_at, "updated_at": committed_at,
                            "completed_at": committed_at, "content": execution.response_text,
                        }))
                        .map_err(|error| RuntimeNodeError::runtime(error.to_string()))?,
                    })
                    .map_err(|error| RuntimeNodeError::runtime(error.to_string()))?;
            }
        }
        let handle = execution.session.clone();
        let mut outcome = codergen_outcome(execution);
        if let Some((name, handle)) = session_name.zip(handle) {
            outcome.context_updates.insert(
                crate::context::RUNTIME_SESSIONS_KEY.to_string(),
                crate::context::sessions_with_entry(
                    &runtime.context,
                    "named",
                    &name,
                    serde_json::to_value(handle).unwrap_or_default(),
                ),
            );
        }
        Ok(outcome)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codergen_event_duplicates_share_externalized_tool_output() {
        let temp = tempfile::tempdir().expect("tempdir");
        let activity = spark_storage::ActivityRepository::new(temp.path());
        let full_output = "large output".repeat(2_000);
        let tool_call = json!({"id": "call-1", "output": full_output.clone()});
        let mut event = CodergenEvent::new(
            "codex_app_server_session_event",
            BTreeMap::from([
                ("tool_event".to_string(), tool_call.clone()),
                (
                    "turn_stream_event".to_string(),
                    json!({"kind": "tool_call_completed", "tool_call": tool_call}),
                ),
            ]),
        );

        externalize_codergen_tool_output(&activity, &mut event).expect("externalize");

        assert_eq!(
            event.payload["tool_event"],
            event.payload["turn_stream_event"]["tool_call"]
        );
        assert_eq!(event.payload["tool_event"]["output_truncated"], true);
        assert_eq!(
            std::fs::read_to_string(temp.path().join("tool-output/call-1.txt")).expect("artifact"),
            full_output
        );
    }

    /// A live event waiting on the projection while a flush fails behind
    /// it records nothing, so recovery still resumes at the lost growth.
    #[test]
    fn a_live_event_behind_a_failed_flush_is_not_projected() {
        let temp = tempfile::tempdir().expect("tempdir");
        let activity = spark_storage::ActivityRepository::new(temp.path());
        let projection = Mutex::new(Projection::default());
        let sink_error = Mutex::new(None);
        let live = |text: &str| {
            json!({"event_type": "agent_event", "payload": {"turn_stream_event": {
                "kind": "content_delta", "channel": "assistant", "content_delta": text,
                "source": {"item_id": "block-1", "parent_call_id": "toolu_agent"}}}})
        };
        let activity = &activity;
        let append = |value: Value| {
            move |projection: &mut Projection| {
                let stored = activity.append_event(value, "t".to_string())?;
                project_execution_event(activity, &stored, projection)
            }
        };
        // Streamed growth waits for its record.
        project_live(&projection, &sink_error, append(live("Checking ")))
            .expect("written")
            .expect("projected");
        assert!(projection.lock().unwrap().pending.is_some());
        // Its record cannot be written.
        std::fs::create_dir_all(activity.transcript_path()).unwrap();

        let mut held = projection.lock().unwrap();
        std::thread::scope(|scope| {
            let waiting =
                scope.spawn(|| project_live(&projection, &sink_error, append(live("the config."))));
            let flushed = write_live(&mut held, &sink_error, |projection| {
                projection.flush(activity, "t")
            });
            assert!(matches!(flushed, Some(Err(_))));
            drop(held);
            assert!(waiting.join().unwrap().is_none());
        });
        assert!(failed(&sink_error));
        assert_eq!(activity.read_events().unwrap().len(), 1);
    }
}
