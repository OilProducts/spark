use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use attractor_core::{
    ExitOutcome, ExitResult, FlowDefinition, FlowNode, FlowRoute, IndexMap, JournalEntry,
    LaunchContext, NodeConfig, NodeContracts, NodeKind, RunRecord,
};
use attractor_runtime::usage::{estimate_model_cost, project_run_usage, RunUsageAccumulator};
use attractor_runtime::{
    ExecuteRunRequest, ExecutionStart, PipelineExecutor, RunStore, RuntimeHandlerRunner,
};
use serde_json::{json, Value};

fn journal_entry(sequence: u64, raw_type: &str, payload: Value) -> JournalEntry {
    JournalEntry {
        id: format!("journal-{sequence}"),
        sequence,
        emitted_at: format!("2026-01-01T00:00:{sequence:02}Z"),
        kind: "other".to_string(),
        raw_type: raw_type.to_string(),
        severity: "info".to_string(),
        summary: String::new(),
        node_id: None,
        stage_index: None,
        source_scope: "root".to_string(),
        source_parent_node_id: None,
        source_flow_name: None,
        question_id: None,
        payload,
    }
}

fn completed_entry(sequence: u64, adapter_event_type: &str, payload: Value) -> JournalEntry {
    journal_entry(
        sequence,
        "CodergenAdapter",
        json!({
            "adapter_event_type": adapter_event_type,
            "payload": payload,
        }),
    )
}

#[test]
fn claude_code_usage_counts_under_reported_models_with_reported_cost() {
    let by_model = json!({
        "claude-sonnet-5-5": {"input_tokens": 1000, "cached_input_tokens": 600,
            "cache_creation_input_tokens": 100, "output_tokens": 50, "total_tokens": 1050,
            "cost_usd": 0.25},
        "claude-haiku-5-5": {"input_tokens": 20, "cached_input_tokens": 0,
            "output_tokens": 5, "total_tokens": 25, "cost_usd": 0.001},
    });
    let entries = vec![
        // In flight: the session event's usage counts under the reported models.
        journal_entry(
            1,
            "CodergenAdapter",
            json!({"adapter_event_type": "claude_code_session_event", "node_id": "plan",
                "payload": {"token_usage": {"input_tokens": 1020, "by_model": by_model}}}),
        ),
        completed_entry(
            2,
            "claude_code_request_completed",
            json!({"node_id": "implement", "model": "haiku",
                "token_usage": {"input_tokens": 1020, "output_tokens": 55, "by_model": by_model}}),
        ),
    ];

    let breakdown = project_run_usage(&entries, "fallback-model").expect("usage");
    assert_eq!(
        breakdown.by_model.keys().collect::<Vec<_>>(),
        ["claude-haiku-5-5", "claude-sonnet-5-5"]
    );
    let sonnet = breakdown.by_model["claude-sonnet-5-5"];
    assert_eq!(sonnet.input_tokens, 2000);
    assert_eq!(sonnet.cached_input_tokens, 1200);
    assert_eq!(breakdown.totals.output_tokens, 110);

    let cost = estimate_model_cost(&breakdown).expect("cost");
    assert_eq!(cost["status"], "estimated");
    assert_eq!(cost["unpriced_models"], json!([]));
    assert_eq!(cost["by_model"]["claude-sonnet-5-5"]["amount"], json!(0.5));
    assert_eq!(cost["by_model"]["claude-haiku-5-5"]["amount"], json!(0.002));
    assert_eq!(cost["amount"], json!(0.502));
}

#[test]
fn claude_code_cost_only_model_keeps_its_reported_cost() {
    let cost_only = json!({"input_tokens": 0, "cached_input_tokens": 0, "output_tokens": 0,
        "total_tokens": 0, "cost_usd": 0.25});
    let session = |sequence, by_model: Value| {
        journal_entry(
            sequence,
            "CodergenAdapter",
            json!({"adapter_event_type": "claude_code_session_event", "node_id": "plan",
                "payload": {"token_usage": {"by_model": by_model}}}),
        )
    };
    let completed = |sequence, by_model: Value| {
        journal_entry(
            sequence,
            "CodergenAdapter",
            json!({"adapter_event_type": "claude_code_request_completed", "node_id": "plan",
                "payload": {"model": "sonnet", "token_usage": {"by_model": by_model}}}),
        )
    };

    // Alone: the in-flight session event and then its completion.
    let alone = json!({"claude-sonnet-5-5": cost_only});
    let in_flight = project_run_usage(&[session(1, alone.clone())], "fallback").expect("usage");
    assert_eq!(in_flight.by_model["claude-sonnet-5-5"].cost_usd, Some(0.25));
    let entries = vec![session(1, alone.clone()), completed(2, alone)];
    let breakdown = project_run_usage(&entries, "fallback").expect("usage");
    assert_eq!(breakdown.totals.total_tokens, 0);
    let cost = estimate_model_cost(&breakdown).expect("cost");
    assert_eq!(cost["status"], "estimated");
    assert_eq!(cost["amount"], json!(0.25));

    // Alongside a token-bearing model, counted once after completion.
    let both = json!({
        "claude-sonnet-5-5": cost_only,
        "claude-haiku-5-5": {"input_tokens": 20, "output_tokens": 5, "total_tokens": 25,
            "cost_usd": 0.001},
    });
    let entries = vec![session(1, both.clone()), completed(2, both)];
    let breakdown = project_run_usage(&entries, "fallback").expect("usage");
    assert_eq!(
        breakdown.by_model.keys().collect::<Vec<_>>(),
        ["claude-haiku-5-5", "claude-sonnet-5-5"]
    );
    assert_eq!(breakdown.totals.total_tokens, 25);
    let cost = estimate_model_cost(&breakdown).expect("cost");
    assert_eq!(cost["unpriced_models"], json!([]));
    assert_eq!(cost["by_model"]["claude-sonnet-5-5"]["amount"], json!(0.25));
    assert_eq!(cost["amount"], json!(0.251));
}

#[test]
fn request_completed_events_aggregate_by_model_across_payload_dialects() {
    let entries = vec![
        // Normalized rust Usage shape.
        completed_entry(
            1,
            "rust_llm_adapter_request_completed",
            json!({
                "model": "gpt-5.3-codex",
                "token_usage": {"input_tokens": 1000, "output_tokens": 200, "total_tokens": 1200},
            }),
        ),
        // Codex camelCase-with-total wrapper, cached input included.
        completed_entry(
            2,
            "codex_app_server_request_completed",
            json!({
                "model": "gpt-5.3-codex",
                "token_usage": {"total": {"inputTokens": 3000, "cachedInputTokens": 2000, "outputTokens": 500}},
            }),
        ),
        // A second model without pricing.
        completed_entry(
            3,
            "rust_agent_adapter_request_completed",
            json!({
                "model": "local-llama",
                "token_usage": {"input_tokens": 400, "output_tokens": 100},
            }),
        ),
        // Non-usage adapter noise is ignored.
        completed_entry(
            4,
            "rust_agent_raw_log_line",
            json!({
                "model": "gpt-5.3-codex",
                "token_usage": {"input_tokens": 999_999},
            }),
        ),
    ];

    let breakdown = project_run_usage(&entries, "fallback-model").expect("usage");
    assert_eq!(breakdown.totals.input_tokens, 4400);
    assert_eq!(breakdown.totals.cached_input_tokens, 2000);
    assert_eq!(breakdown.totals.output_tokens, 800);
    assert_eq!(breakdown.totals.total_tokens, 5200);
    assert_eq!(breakdown.by_model.len(), 2);
    let codex = breakdown
        .by_model
        .get("gpt-5.3-codex")
        .expect("codex bucket");
    assert_eq!(codex.input_tokens, 4000);
    assert_eq!(codex.cached_input_tokens, 2000);
    assert_eq!(codex.output_tokens, 700);

    let cost = estimate_model_cost(&breakdown).expect("cost");
    assert_eq!(cost["currency"], "USD");
    assert_eq!(cost["status"], "partial_unpriced");
    assert_eq!(cost["unpriced_models"], json!(["local-llama"]));
    // gpt-5.3-codex: 2000 uncached * 1.75 + 2000 cached * 0.175 + 700 out * 14.00 per million.
    let expected = (2000.0 * 1.75 + 2000.0 * 0.175 + 700.0 * 14.0) / 1_000_000.0;
    let amount = cost["by_model"]["gpt-5.3-codex"]["amount"]
        .as_f64()
        .expect("amount");
    assert!(
        (amount - expected).abs() < 1e-9,
        "amount {amount} != {expected}"
    );
    assert_eq!(cost["by_model"]["local-llama"]["status"], "unpriced");

    // Wire shape matches what the frontend renders.
    let wire = breakdown.to_value();
    assert_eq!(wire["total_tokens"], 5200);
    assert_eq!(wire["by_model"]["gpt-5.3-codex"]["input_tokens"], 4000);
}

#[test]
fn in_flight_session_usage_is_latest_per_node_until_completion() {
    let event = |sequence, node: &str, event_type: &str, usage: Value| {
        journal_entry(
            sequence,
            "CodergenAdapter",
            json!({
                "node_id": node,
                "adapter_event_type": event_type,
                "payload": {"model": "gpt-5", "token_usage": usage},
            }),
        )
    };
    let entries = vec![
        event(
            1,
            "work",
            "codex_app_server_session_event",
            json!({"total": {"inputTokens": 10, "outputTokens": 2, "totalTokens": 12}}),
        ),
        event(
            2,
            "work",
            "codex_app_server_session_event",
            json!({"total": {"inputTokens": 20, "cachedInputTokens": 5, "outputTokens": 4, "totalTokens": 24}}),
        ),
        event(
            3,
            "other",
            "rust_agent_session_event",
            json!({"input_tokens": 3, "output_tokens": 1}),
        ),
    ];
    let live = project_run_usage(&entries, "fallback").expect("live usage");
    assert_eq!(live.totals.total_tokens, 28);
    assert_eq!(live.totals.cached_input_tokens, 5);

    let mut completed = entries;
    completed.push(event(4, "work", "codex_app_server_request_completed", json!({"total": {"inputTokens": 20, "cachedInputTokens": 5, "outputTokens": 4, "totalTokens": 24}})));
    let final_usage = project_run_usage(&completed, "fallback").expect("completed usage");
    assert_eq!(final_usage.totals.total_tokens, 28);
}

/// Only `CodergenAdapter` request events carry usage; the removed post-hoc
/// `LLMTokenUsage` and `LLMRequestCompleted` events count for nothing.
#[test]
fn non_adapter_usage_events_are_ignored() {
    let entries = vec![
        journal_entry(
            1,
            "LLMTokenUsage",
            json!({
                "node_id": "build",
                "token_usage": {"input_tokens": 100, "output_tokens": 50},
            }),
        ),
        journal_entry(
            2,
            "LLMRequestCompleted",
            json!({
                "node_id": "build",
                "payload": {
                    "model": "gpt-5",
                    "token_usage": {"input_tokens": 100, "output_tokens": 50},
                },
            }),
        ),
    ];
    assert!(project_run_usage(&entries, "compat-model").is_none());
    assert!(project_run_usage(&[], "compat-model").is_none());
}

/// Each ACP harness prompt, primary or repair, counts its own reported usage
/// once, from any harness, under the harness and the model chosen for it,
/// never the run's model or a catalog price. Session snapshots and context
/// meters never add to it; a prompt without usage leaves the totals partial.
#[test]
fn harness_prompt_usage_counts_once_per_prompt_and_labels_missing_usage_partial() {
    let prompt = |sequence, node: &str, provider: &str, model: Value, usage: Value| {
        completed_entry(
            sequence,
            "agent_harness_request_completed",
            json!({"node_id": node, "provider": provider, "model": model, "token_usage": usage}),
        )
    };
    let meter = |sequence, node: &str| {
        journal_entry(
            sequence,
            "CodergenAdapter",
            json!({"adapter_event_type": "acp_session_event", "node_id": node, "payload": {
                "event_type": "context_usage_updated", "details": {"used": 90000, "size": 200000},
                "token_usage": {"inputTokens": 90000, "totalTokens": 90000},
            }}),
        )
    };
    let entries = vec![
        meter(1, "build"),
        prompt(
            2,
            "build",
            "acp:fake",
            json!("gpt-5"),
            json!({
                "input_tokens": 100, "cached_input_tokens": 40, "cache_creation_input_tokens": 10,
                "output_tokens": 20, "reasoning_tokens": 5, "total_tokens": 125,
            }),
        ),
        prompt(
            3,
            "build",
            "acp:fake",
            json!("gpt-5"),
            json!({"input_tokens": 50, "cached_input_tokens": 0, "output_tokens": 10, "total_tokens": 60}),
        ),
        prompt(
            4,
            "review",
            "acp:other",
            Value::Null,
            json!({"input_tokens": 7, "output_tokens": 3, "total_tokens": 10}),
        ),
        meter(5, "review"),
        prompt(6, "review", "acp:other", Value::Null, Value::Null),
    ];

    let breakdown = project_run_usage(&entries, "gpt-5.4").expect("usage");
    assert_eq!(
        breakdown.by_model.keys().collect::<Vec<_>>(),
        ["acp:fake/gpt-5", "acp:other"]
    );
    let fake = breakdown.by_model["acp:fake/gpt-5"];
    assert_eq!(
        (
            fake.input_tokens,
            fake.cached_input_tokens,
            fake.output_tokens,
            fake.total_tokens
        ),
        (150, 40, 30, 185)
    );
    assert_eq!(breakdown.totals.total_tokens, 195);
    let value = breakdown.to_value();
    assert_eq!(
        (
            value["coverage"].clone(),
            value["requests_without_usage"].clone()
        ),
        (json!("partial"), json!(1))
    );
    let cost = estimate_model_cost(&breakdown).expect("cost");
    assert_eq!(cost["status"], "unpriced", "{cost}");

    let mut incremental = RunUsageAccumulator::new("gpt-5.4");
    for end in 1..=entries.len() {
        incremental.apply(&entries[end - 1..end]);
        assert_eq!(
            incremental.breakdown(),
            project_run_usage(&entries[..end], "gpt-5.4"),
            "cursor {end}"
        );
    }
    let complete = project_run_usage(&entries[..5], "gpt-5.4").expect("usage");
    assert!(complete.to_value().get("coverage").is_none());
    // No reported usage at all stays unknown rather than zero.
    assert!(project_run_usage(
        &[
            meter(1, "build"),
            prompt(2, "build", "acp:fake", Value::Null, Value::Null)
        ],
        "gpt-5"
    )
    .is_none());
}

#[test]
fn incremental_usage_matches_full_projection_at_every_cursor() {
    let event = |sequence, node: &str, event_type: &str, model: &str, total| {
        journal_entry(
            sequence,
            "CodergenAdapter",
            json!({
                "node_id": node,
                "adapter_event_type": event_type,
                "payload": {"model": model, "token_usage": {"input_tokens": total - 1, "output_tokens": 1}}
            }),
        )
    };
    let entries = vec![
        event(1, "build", "codex_app_server_session_event", "gpt-5", 10),
        event(2, "build", "codex_app_server_session_event", "gpt-5", 20),
        event(3, "verify", "rust_agent_session_event", "gpt-5.4", 7),
        event(
            4,
            "build",
            "codex_app_server_request_completed",
            "gpt-5",
            20,
        ),
        event(5, "build", "codex_app_server_request_completed", "gpt-5", 3),
        event(
            6,
            "verify",
            "rust_agent_adapter_request_completed",
            "gpt-5.4",
            7,
        ),
    ];
    let mut incremental = RunUsageAccumulator::new("fallback");
    for end in 1..=entries.len() {
        incremental.apply(&entries[end - 1..end]);
        assert_eq!(
            incremental.breakdown(),
            project_run_usage(&entries[..end], "fallback"),
            "cursor {end}"
        );
    }
}

#[test]
fn current_generation_models_are_priced() {
    // gpt-5.5: $5.00 input / $0.50 cached / $30.00 output per million,
    // per the official OpenAI pricing page (checked 2026-07-09).
    let entries = vec![completed_entry(
        1,
        "codex_app_server_request_completed",
        json!({
            "model": "gpt-5.5",
            "token_usage": {"total": {"inputTokens": 1_000_000, "cachedInputTokens": 400_000, "outputTokens": 100_000}},
        }),
    )];
    let breakdown = project_run_usage(&entries, "fallback").expect("usage");
    let cost = estimate_model_cost(&breakdown).expect("cost");
    assert_eq!(cost["status"], "estimated");
    // 600k uncached * 5.00 + 400k cached * 0.50 + 100k output * 30.00 per million.
    let expected = (600_000.0 * 5.00 + 400_000.0 * 0.50 + 100_000.0 * 30.00) / 1_000_000.0;
    let amount = cost["amount"].as_f64().expect("amount");
    assert!(
        (amount - expected).abs() < 1e-9,
        "amount {amount} != {expected}"
    );
}

struct UsageEmittingBackend;

impl spark_agent_adapter::CodergenBackend for UsageEmittingBackend {
    fn run(
        &mut self,
        request: spark_agent_adapter::CodergenBackendRequest,
    ) -> Result<spark_agent_adapter::CodergenBackendOutput, spark_agent_adapter::CodergenError>
    {
        Ok(spark_agent_adapter::CodergenBackendOutput {
            response: spark_agent_adapter::CodergenBackendResponse::Text(
                "{\"decision\":\"done\"}".to_string(),
            ),
            events: vec![spark_agent_adapter::CodergenStreamEvent::RequestCompleted {
                provider: request.provider,
                model: Some("gpt-5".to_string()),
                token_usage: Some(json!({"input_tokens": 800, "output_tokens": 200})),
            }],
            usage: None,
            resume_metadata: Default::default(),
        })
    }
}

struct LiveUsageBackend {
    store: RunStore,
    observations: Arc<Mutex<Vec<(Option<u64>, String)>>>,
    calls: Arc<AtomicUsize>,
}

impl spark_agent_adapter::CodergenBackend for LiveUsageBackend {
    fn run(
        &mut self,
        request: spark_agent_adapter::CodergenBackendRequest,
    ) -> Result<spark_agent_adapter::CodergenBackendOutput, spark_agent_adapter::CodergenError>
    {
        self.run_with_event_sink(request, None)
    }

    fn run_with_event_sink(
        &mut self,
        request: spark_agent_adapter::CodergenBackendRequest,
        event_sink: Option<spark_agent_adapter::CodergenEventSink>,
    ) -> Result<spark_agent_adapter::CodergenBackendOutput, spark_agent_adapter::CodergenError>
    {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let run_id = request.metadata["spark.runtime.run_id"]
            .as_str()
            .expect("run id");
        if call > 0 {
            self.store
                .update_run_record(run_id, |record| {
                    record.status = "concurrent-status".to_string()
                })
                .expect("concurrent record update");
        }
        let event = spark_agent_adapter::CodergenStreamEvent::TurnEvent(
            serde_json::from_value(json!({
                "kind": "token_usage_updated",
                "token_usage": {"total": {"inputTokens": 8, "outputTokens": 2, "totalTokens": 10}},
            }))
            .expect("turn event"),
        );
        if let Some(sink) = &event_sink {
            sink(event.clone());
        }
        if call == 0 {
            self.store
                .update_run_record(run_id, |record| {
                    record.status = "concurrent-status".to_string()
                })
                .expect("concurrent record update");
        }
        let record = self
            .store
            .read_run_bundle(run_id)
            .expect("read run")
            .and_then(|bundle| bundle.record)
            .expect("record");
        self.observations
            .lock()
            .expect("observations")
            .push((record.token_usage, record.status));
        Ok(spark_agent_adapter::CodergenBackendOutput {
            response: spark_agent_adapter::CodergenBackendResponse::Text(
                "{\"decision\":\"done\"}".to_string(),
            ),
            events: vec![event],
            usage: None,
            resume_metadata: Default::default(),
        })
    }
}

fn routes(decision: &str, to: &str) -> IndexMap<String, FlowRoute> {
    IndexMap::from([(
        decision.to_string(),
        FlowRoute {
            to: to.to_string(),
            description: format!("Continue to {to}."),
            ..FlowRoute::default()
        },
    )])
}

fn agent_node(prompt: &str, to: &str) -> FlowNode {
    FlowNode {
        kind: NodeKind::AgentTask,
        config: Some(NodeConfig::AgentTask {
            prompt: prompt.to_string(),
        }),
        contracts: Some(NodeContracts {
            response: Some("decision_envelope".to_string()),
            ..NodeContracts::default()
        }),
        routes: routes("done", to),
        ..FlowNode::default()
    }
}

fn agent_flow() -> FlowDefinition {
    FlowDefinition {
        schema_version: "2".to_string(),
        id: "usage-contract".to_string(),
        title: "Usage Contract".to_string(),
        nodes: [
            (
                "start".to_string(),
                FlowNode {
                    kind: NodeKind::Start,
                    config: Some(NodeConfig::Start {}),
                    routes: routes("next", "build"),
                    ..FlowNode::default()
                },
            ),
            ("build".to_string(), agent_node("build", "done")),
            (
                "done".to_string(),
                FlowNode {
                    kind: NodeKind::Exit,
                    config: Some(NodeConfig::Exit {
                        result: ExitResult {
                            name: "completed".to_string(),
                            outcome: ExitOutcome::Success,
                        },
                        result_summary: Some(false),
                        result_summary_prompt: None,
                    }),
                    ..FlowNode::default()
                },
            ),
        ]
        .into_iter()
        .collect(),
        ..FlowDefinition::default()
    }
}

fn record(run_id: &str, project_path: &Path) -> RunRecord {
    let mut record = RunRecord::new(run_id, project_path.to_string_lossy());
    record.flow_name = "usage-contract".to_string();
    record.provider = "codex".to_string();
    record.llm_provider = "codex".to_string();
    record.model = "compat-model".to_string();
    record.started_at = "2026-07-09T10:00:00Z".to_string();
    record
}

#[test]
fn executed_runs_persist_token_usage_and_estimated_cost_on_the_record() {
    let temp = tempfile::tempdir().expect("tempdir");
    let store = RunStore::for_home(temp.path().join("spark-home"));
    let project_path = temp.path().join("project");
    std::fs::create_dir_all(&project_path).expect("project dir");

    let runner = RuntimeHandlerRunner::new()
        .with_codergen_backend_factory(|| Box::new(UsageEmittingBackend));
    let mut executor = PipelineExecutor::new(runner);
    let result = executor
        .execute(ExecuteRunRequest {
            store: store.clone(),
            record: record("run-usage", &project_path),
            flow: agent_flow(),
            flow_definition_json: None,
            launch_context: LaunchContext::empty(),
            runtime_context: Default::default(),
            max_steps: None,
            start: ExecutionStart::Fresh,
        })
        .expect("execute");
    assert_eq!(result.status, "completed");

    let paths = store
        .run_root(&project_path.to_string_lossy(), "run-usage")
        .expect("run root");
    let persisted = store
        .read_run_record(&paths)
        .expect("read record")
        .expect("record");
    assert_eq!(persisted.token_usage, Some(1000));
    let breakdown = persisted.token_usage_breakdown.expect("breakdown");
    assert_eq!(breakdown["total_tokens"], 1000);
    assert_eq!(breakdown["by_model"]["gpt-5"]["input_tokens"], 800);
    let cost = persisted.estimated_model_cost.expect("cost");
    assert_eq!(cost["status"], "estimated");
    // gpt-5: 800 input * 1.25 + 200 output * 10.00 per million.
    let expected = (800.0 * 1.25 + 200.0 * 10.0) / 1_000_000.0;
    let amount = cost["amount"].as_f64().expect("amount");
    assert!(
        (amount - expected).abs() < 1e-9,
        "amount {amount} != {expected}"
    );
}

#[test]
fn live_usage_does_not_write_run_record_mid_stage() {
    let temp = tempfile::tempdir().expect("tempdir");
    let store = RunStore::for_runs_dir(temp.path().join("runs"));
    let project_path = temp.path().join("project");
    std::fs::create_dir_all(&project_path).expect("project dir");
    let observations = Arc::new(Mutex::new(Vec::new()));
    let calls = Arc::new(AtomicUsize::new(0));
    let backend_store = store.clone();
    let backend_observations = Arc::clone(&observations);
    let backend_calls = Arc::clone(&calls);
    let runner = RuntimeHandlerRunner::new().with_codergen_backend_factory(move || {
        Box::new(LiveUsageBackend {
            store: backend_store.clone(),
            observations: Arc::clone(&backend_observations),
            calls: Arc::clone(&backend_calls),
        })
    });
    let mut flow = agent_flow();
    flow.nodes
        .insert("verify".to_string(), agent_node("verify", "done"));
    flow.nodes
        .insert("build".to_string(), agent_node("build", "verify"));
    PipelineExecutor::new(runner)
        .execute(ExecuteRunRequest {
            store,
            record: record("run-live-usage", &project_path),
            flow,
            flow_definition_json: None,
            launch_context: LaunchContext::empty(),
            runtime_context: Default::default(),
            max_steps: None,
            start: ExecutionStart::Fresh,
        })
        .expect("execute");
    let observations = observations.lock().expect("observations");
    assert_eq!(observations.len(), 2);
    assert_eq!(observations[0], (None, "concurrent-status".to_string()));
    assert_eq!(observations[1], (Some(10), "concurrent-status".to_string()));
}

/// A mock harness backend that streams three cumulative usage updates and completes.
struct MultiRequestUsageBackend;

impl spark_agent_adapter::CodergenBackend for MultiRequestUsageBackend {
    fn run(
        &mut self,
        request: spark_agent_adapter::CodergenBackendRequest,
    ) -> Result<spark_agent_adapter::CodergenBackendOutput, spark_agent_adapter::CodergenError>
    {
        self.run_with_event_sink(request, None)
    }

    fn run_with_event_sink(
        &mut self,
        request: spark_agent_adapter::CodergenBackendRequest,
        event_sink: Option<spark_agent_adapter::CodergenEventSink>,
    ) -> Result<spark_agent_adapter::CodergenBackendOutput, spark_agent_adapter::CodergenError>
    {
        let mut events = Vec::new();
        // Text delta without token_usage must stay out of run-level events.jsonl.
        let text_delta = spark_agent_adapter::CodergenStreamEvent::TurnEvent(
            serde_json::from_value(json!({
                "kind": "content_delta",
                "channel": "assistant",
                "content_delta": "working",
            }))
            .expect("turn event"),
        );
        if let Some(sink) = &event_sink {
            sink(text_delta.clone());
        }
        events.push(text_delta);
        for (input, output) in [(100u64, 10u64), (300u64, 20u64), (500u64, 30u64)] {
            let event = spark_agent_adapter::CodergenStreamEvent::TurnEvent(
                serde_json::from_value(json!({
                    "kind": "token_usage_updated",
                    "token_usage": {"total": {"inputTokens": input, "outputTokens": output, "totalTokens": input + output}},
                }))
                .expect("turn event"),
            );
            if let Some(sink) = &event_sink {
                sink(event.clone());
            }
            events.push(event);
        }
        let completed = spark_agent_adapter::CodergenStreamEvent::RequestCompleted {
            provider: "codex".to_string(),
            model: request.model,
            token_usage: Some(
                json!({"total": {"inputTokens": 500, "outputTokens": 30, "totalTokens": 530}}),
            ),
        };
        events.push(completed);
        Ok(spark_agent_adapter::CodergenBackendOutput {
            response: spark_agent_adapter::CodergenBackendResponse::Text(
                "{\"decision\":\"done\"}".to_string(),
            ),
            events,
            usage: Some(spark_agent_adapter::Usage {
                input_tokens: 500,
                output_tokens: 30,
                total_tokens: 530,
                ..Default::default()
            }),
            resume_metadata: BTreeMap::new(),
        })
    }
}

/// Runs a flow whose build node emits three live usage updates, and returns
/// the persisted record and the run's journal entries (as `read_journal` returns them).
fn run_multi_request_usage_node(temp: &Path) -> (RunRecord, Vec<JournalEntry>) {
    let store = RunStore::for_runs_dir(temp.join("runs"));
    let project_path = temp.join("project");
    std::fs::create_dir_all(&project_path).expect("project dir");
    let runner = RuntimeHandlerRunner::new()
        .with_codergen_backend_factory(|| Box::new(MultiRequestUsageBackend));
    let mut flow = agent_flow();
    let build = flow.nodes.get_mut("build").expect("build node");
    build.execution = Some(attractor_core::ExecutionConfig {
        llm_provider: Some("codex".to_string()),
        llm_model: Some("gpt-5.5".to_string()),
        ..Default::default()
    });
    let result = PipelineExecutor::new(runner)
        .execute(ExecuteRunRequest {
            store: store.clone(),
            record: record("run-harness-usage", &project_path),
            flow,
            flow_definition_json: None,
            launch_context: LaunchContext::empty(),
            runtime_context: Default::default(),
            max_steps: None,
            start: ExecutionStart::Fresh,
        })
        .expect("execute");
    assert_eq!(result.status, "completed");
    let paths = store
        .run_root(&project_path.to_string_lossy(), "run-harness-usage")
        .expect("run root");
    let entries = store.read_journal(&paths).expect("read journal");
    let record = store
        .read_run_record(&paths)
        .expect("read record")
        .expect("record");
    (record, entries)
}

#[test]
fn a_harness_nodes_run_record_usage_sums_every_model_request() {
    let temp = tempfile::tempdir().expect("tempdir");
    let (record, entries) = run_multi_request_usage_node(temp.path());

    assert_eq!(record.token_usage, Some(530));
    let breakdown = record.token_usage_breakdown.expect("breakdown");
    assert_eq!(breakdown["input_tokens"], 500);
    assert_eq!(breakdown["output_tokens"], 30);
    assert_eq!(breakdown["by_model"]["gpt-5.5"]["input_tokens"], 500);

    // Run-level events.jsonl receives only usage-bearing session events and
    // request-completed events, stripped to { node_id, model, provider, token_usage }.
    let adapter_entries: Vec<&JournalEntry> = entries
        .iter()
        .filter(|entry| entry.raw_type == "CodergenAdapter")
        .collect();
    assert_eq!(adapter_entries.len(), 4);
    for entry in adapter_entries {
        let payload = entry.payload["payload"]
            .as_object()
            .expect("payload object");
        for key in payload.keys() {
            assert!(
                matches!(
                    key.as_str(),
                    "node_id" | "model" | "provider" | "token_usage"
                ),
                "unexpected key in journaled usage payload: {key}"
            );
        }
    }

    // `from_entries` handles newest-first `read_journal` order without double-counting.
    let replayed = RunUsageAccumulator::from_entries(&entries, "fallback")
        .breakdown()
        .expect("replayed usage");
    assert_eq!(replayed.totals.total_tokens, 530);
    assert_eq!(replayed.totals.input_tokens, 500);
}

#[test]
fn a_harness_nodes_live_usage_is_its_running_total_across_requests() {
    let temp = tempfile::tempdir().expect("tempdir");
    let (_, mut entries) = run_multi_request_usage_node(temp.path());
    entries.sort_by_key(|entry| entry.sequence);

    let mut usage = RunUsageAccumulator::new("fallback");
    let mut live = Vec::new();
    for entry in &entries {
        usage.apply(std::slice::from_ref(entry));
        if entry.raw_type == "CodergenAdapter"
            && entry.payload["adapter_event_type"] == json!("codex_app_server_session_event")
        {
            live.push(usage.breakdown().expect("live usage").totals.input_tokens);
        }
    }
    assert_eq!(live, vec![100, 300, 500]);
    assert_eq!(usage.breakdown().expect("usage").totals.input_tokens, 500);
}

#[test]
fn contract_repair_retry_counts_each_attempt_once_without_double_counting() {
    struct RepairingUsageBackend {
        attempt: usize,
    }

    impl spark_agent_adapter::CodergenBackend for RepairingUsageBackend {
        fn run(
            &mut self,
            request: spark_agent_adapter::CodergenBackendRequest,
        ) -> Result<spark_agent_adapter::CodergenBackendOutput, spark_agent_adapter::CodergenError>
        {
            self.run_with_event_sink(request, None)
        }

        fn run_with_event_sink(
            &mut self,
            _request: spark_agent_adapter::CodergenBackendRequest,
            event_sink: Option<spark_agent_adapter::CodergenEventSink>,
        ) -> Result<spark_agent_adapter::CodergenBackendOutput, spark_agent_adapter::CodergenError>
        {
            self.attempt += 1;
            let (input, output, response) = if self.attempt == 1 {
                (100u64, 20u64, "not valid json")
            } else {
                (40u64, 10u64, "{\"decision\":\"done\"}")
            };
            let session = spark_agent_adapter::CodergenStreamEvent::TurnEvent(
                serde_json::from_value(json!({
                    "kind": "token_usage_updated",
                    "token_usage": {"input_tokens": input, "output_tokens": output},
                }))
                .expect("turn event"),
            );
            if let Some(sink) = &event_sink {
                sink(session.clone());
            }
            let completed = spark_agent_adapter::CodergenStreamEvent::RequestCompleted {
                provider: "claude-code".to_string(),
                model: Some("gpt-5".to_string()),
                token_usage: Some(json!({"input_tokens": input, "output_tokens": output})),
            };
            Ok(spark_agent_adapter::CodergenBackendOutput {
                response: spark_agent_adapter::CodergenBackendResponse::Text(response.to_string()),
                events: vec![session, completed],
                usage: None,
                resume_metadata: Default::default(),
            })
        }
    }

    let temp = tempfile::tempdir().expect("tempdir");
    let store = RunStore::for_runs_dir(temp.path().join("runs"));
    let project_path = temp.path().join("project");
    std::fs::create_dir_all(&project_path).expect("project dir");
    let runner = RuntimeHandlerRunner::new()
        .with_codergen_backend_factory(|| Box::new(RepairingUsageBackend { attempt: 0 }));
    let result = PipelineExecutor::new(runner)
        .execute(ExecuteRunRequest {
            store: store.clone(),
            record: record("run-repair-usage", &project_path),
            flow: agent_flow(),
            flow_definition_json: None,
            launch_context: LaunchContext::empty(),
            runtime_context: Default::default(),
            max_steps: None,
            start: ExecutionStart::Fresh,
        })
        .expect("execute");
    assert_eq!(result.status, "completed");

    let paths = store
        .run_root(&project_path.to_string_lossy(), "run-repair-usage")
        .expect("run root");
    let persisted = store
        .read_run_record(&paths)
        .expect("read record")
        .expect("record");
    assert_eq!(persisted.token_usage, Some(170));
    let breakdown = persisted.token_usage_breakdown.expect("breakdown");
    assert_eq!(breakdown["input_tokens"], 140);
    assert_eq!(breakdown["output_tokens"], 30);
}

#[test]
fn token_usage_breakdown_merge_preserves_models_partial_requests_and_acp_cost_usd() {
    use attractor_runtime::usage::{TokenUsageBreakdown, TokenUsageBucket};

    let mut left = TokenUsageBreakdown::default();
    left.add_for_model(
        "gpt-5",
        &TokenUsageBucket {
            input_tokens: 1_000,
            cached_input_tokens: 200,
            output_tokens: 100,
            total_tokens: 1_100,
            cost_usd: None,
        },
    );
    left.requests_without_usage = 1;

    let mut right = TokenUsageBreakdown::default();
    right.add_for_model(
        "gpt-5",
        &TokenUsageBucket {
            input_tokens: 500,
            cached_input_tokens: 100,
            output_tokens: 50,
            total_tokens: 550,
            cost_usd: None,
        },
    );
    right.add_for_model(
        "acp:fake/custom-model",
        &TokenUsageBucket {
            input_tokens: 400,
            cached_input_tokens: 0,
            output_tokens: 100,
            total_tokens: 500,
            cost_usd: Some(0.35),
        },
    );
    right.requests_without_usage = 2;

    left.merge(&right);
    assert_eq!(left.totals.input_tokens, 1_900);
    assert_eq!(left.totals.cached_input_tokens, 300);
    assert_eq!(left.totals.output_tokens, 250);
    assert_eq!(left.totals.total_tokens, 2_150);
    assert_eq!(left.totals.cost_usd, Some(0.35));
    assert_eq!(left.requests_without_usage, 3);
    assert_eq!(left.by_model["gpt-5"].total_tokens, 1_650);
    assert_eq!(left.by_model["acp:fake/custom-model"].cost_usd, Some(0.35));

    let cost = estimate_model_cost(&left).expect("cost");
    assert_eq!(cost["status"], "estimated");
    assert_eq!(
        cost["by_model"]["acp:fake/custom-model"]["amount"],
        json!(0.35)
    );
}

#[test]
fn parent_run_usage_rollup_isolates_models_and_persists_subtree_usage_on_stopped_and_paused_trees()
{
    use attractor_core::RawRuntimeEvent;
    use attractor_runtime::CreateRunRequest;

    let temp = tempfile::tempdir().expect("tempdir");
    let store = RunStore::for_home(temp.path().join("spark-home"));
    let project_path = temp.path().join("project");
    std::fs::create_dir_all(&project_path).expect("project dir");

    let codergen = |run_id: &str, node_id: &str, event_type: &str, payload: Value| {
        let mut event = RawRuntimeEvent::new("CodergenAdapter", run_id);
        event.payload.insert("node_id".to_string(), json!(node_id));
        event
            .payload
            .insert("adapter_event_type".to_string(), json!(event_type));
        event.payload.insert("payload".to_string(), payload);
        event
    };

    let mut parent = record("run-parent", &project_path);
    parent.model = "gpt-5.5".to_string();
    parent.status = "running".to_string();
    let parent_paths = store
        .create_run(CreateRunRequest {
            record: parent,
            ..Default::default()
        })
        .expect("create parent");

    // Two sibling children with identical node_id ("work") and DIFFERENT record.model
    // values (no explicit model on the event payload, exercising per-child fallback_model).
    let mut child_a = record("run-child-a", &project_path);
    child_a.model = "gpt-5".to_string();
    child_a.status = "running".to_string();
    child_a.parent_run_id = Some("run-parent".to_string());
    child_a.parent_node_id = Some("sub".to_string());
    child_a.root_run_id = Some("run-parent".to_string());
    child_a.child_invocation_index = Some(1);
    let child_a_paths = store
        .create_run(CreateRunRequest {
            record: child_a,
            ..Default::default()
        })
        .expect("create child-a");

    let mut child_b = record("run-child-b", &project_path);
    child_b.model = "gpt-5.4".to_string();
    child_b.status = "running".to_string();
    child_b.parent_run_id = Some("run-parent".to_string());
    child_b.parent_node_id = Some("sub".to_string());
    child_b.root_run_id = Some("run-parent".to_string());
    child_b.child_invocation_index = Some(2);
    let child_b_paths = store
        .create_run(CreateRunRequest {
            record: child_b,
            ..Default::default()
        })
        .expect("create child-b");

    // Nested grandchild under child-a reporting ACP harness cost_usd.
    let mut grandchild = record("run-grandchild", &project_path);
    grandchild.model = "acp-default".to_string();
    grandchild.status = "running".to_string();
    grandchild.parent_run_id = Some("run-child-a".to_string());
    grandchild.parent_node_id = Some("nested".to_string());
    grandchild.root_run_id = Some("run-parent".to_string());
    grandchild.child_invocation_index = Some(1);
    let grandchild_paths = store
        .create_run(CreateRunRequest {
            record: grandchild,
            ..Default::default()
        })
        .expect("create grandchild");

    // Live mid-stage session events on identical node_id "work" across sibling children.
    store
        .append_event(
            &child_a_paths,
            codergen(
                "run-child-a",
                "work",
                "codex_app_server_session_event",
                json!({"token_usage": {"input_tokens": 100, "output_tokens": 20}}),
            ),
        )
        .expect("child-a live event");
    store
        .append_event(
            &child_b_paths,
            codergen(
                "run-child-b",
                "work",
                "codex_app_server_session_event",
                json!({"token_usage": {"input_tokens": 200, "output_tokens": 30}}),
            ),
        )
        .expect("child-b live event");
    store
        .append_event(
            &grandchild_paths,
            codergen(
                "run-grandchild",
                "work",
                "agent_harness_request_completed",
                json!({
                    "provider": "acp:fake",
                    "model": "fake-m1",
                    "token_usage": {"input_tokens": 40, "output_tokens": 10, "cost_usd": 0.42},
                }),
            ),
        )
        .expect("grandchild acp event");

    // Live overlay sums all active descendants without colliding on node_id "work",
    // attributes each child under its own fallback_model, preserves ACP cost_usd,
    // and never mutates parent's stored record_json.
    let live_parent = store
        .read_run_record_with_usage("run-parent")
        .expect("read parent with usage")
        .expect("parent");
    assert_eq!(live_parent.token_usage, Some(400));
    let live_breakdown = live_parent.token_usage_breakdown.expect("live breakdown");
    assert_eq!(live_breakdown["by_model"]["gpt-5"]["total_tokens"], 120);
    assert_eq!(live_breakdown["by_model"]["gpt-5.4"]["total_tokens"], 230);
    assert_eq!(
        live_breakdown["by_model"]["acp:fake/fake-m1"]["total_tokens"],
        50
    );
    let live_cost = live_parent.estimated_model_cost.expect("live cost");
    assert_eq!(live_cost["status"], "estimated");
    assert_eq!(
        live_cost["by_model"]["acp:fake/fake-m1"]["amount"],
        json!(0.42)
    );
    assert_eq!(
        store
            .read_run_record(&parent_paths)
            .expect("raw parent")
            .expect("parent")
            .token_usage,
        None,
        "live mid-stage overlay must not mutate record_json"
    );

    // Complete all children; grandchild and child-b are leaves, child-a is a mid-level parent.
    store
        .update_run_record("run-grandchild", |r| r.status = "completed".to_string())
        .expect("complete grandchild");
    store
        .append_event(
            &child_a_paths,
            codergen(
                "run-child-a",
                "work",
                "codex_app_server_request_completed",
                json!({"token_usage": {"input_tokens": 100, "output_tokens": 20}}),
            ),
        )
        .expect("child-a completed");
    store
        .update_run_record("run-child-a", |r| r.status = "completed".to_string())
        .expect("complete child-a");
    store
        .append_event(
            &child_b_paths,
            codergen(
                "run-child-b",
                "work",
                "codex_app_server_request_completed",
                json!({"token_usage": {"input_tokens": 200, "output_tokens": 30}}),
            ),
        )
        .expect("child-b completed");
    store
        .update_run_record("run-child-b", |r| r.status = "completed".to_string())
        .expect("complete child-b");

    // Parent runs a post-child stage and pauses (e.g., max_steps).
    store
        .append_event(
            &parent_paths,
            codergen(
                "run-parent",
                "post_child",
                "codex_app_server_request_completed",
                json!({"token_usage": {"input_tokens": 80, "output_tokens": 20}}),
            ),
        )
        .expect("parent post-child event");
    store
        .update_run_record("run-parent", |r| {
            r.status = "paused".to_string();
            r.token_usage = Some(100);
        })
        .expect("pause parent");

    // Verify storage invariants directly in SQLite:
    // - leaf runs (grandchild, child-b) have subtree_usage_json = NULL
    // - parents (child-a, parent) have persisted subtree_usage_json
    // - parent's record_json still stores ONLY parent's own usage (100), not rolled-up (500)
    let db = store.database().expect("db");
    db.read(|tx| {
        assert!(tx
            .get_run("run-grandchild")?
            .unwrap()
            .subtree_usage_json
            .is_none());
        assert!(tx
            .get_run("run-child-b")?
            .unwrap()
            .subtree_usage_json
            .is_none());
        let child_a_row = tx.get_run("run-child-a")?.unwrap();
        assert_eq!(
            child_a_row.subtree_usage_json.as_ref().unwrap()["token_usage"],
            json!(170)
        );
        let parent_row = tx.get_run("run-parent")?.unwrap();
        assert_eq!(parent_row.record_json["token_usage"], json!(100));
        assert_eq!(
            parent_row.subtree_usage_json.as_ref().unwrap()["token_usage"],
            json!(500)
        );
        assert_eq!(
            parent_row.subtree_usage_json.as_ref().unwrap()["estimated_model_cost"]["by_model"]
                ["acp:fake/fake-m1"]["amount"],
            json!(0.42)
        );
        Ok(())
    })
    .expect("inspect sqlite");

    // Prove stopped-tree reads serve persisted subtree_usage_json without scanning run_events:
    // replace subtree_usage_json with a sentinel and verify reads return the sentinel instead
    // of recomputing from run_events.
    let sentinel_usage = json!({
        "token_usage": 7777,
        "token_usage_breakdown": {
            "input_tokens": 7000,
            "cached_input_tokens": 0,
            "output_tokens": 777,
            "total_tokens": 7777,
            "by_model": {
                "gpt-5.5": {"input_tokens": 7000, "cached_input_tokens": 0, "output_tokens": 777, "total_tokens": 7777}
            }
        },
        "estimated_model_cost": {
            "currency": "USD",
            "amount": 0.42,
            "status": "estimated",
            "unpriced_models": [],
            "by_model": {"acp:fake/fake-m1": {"currency": "USD", "amount": 0.42, "status": "estimated"}}
        }
    });
    db.write_run::<_, spark_storage::StorageError>(|tx| {
        tx.set_subtree_usage("run-parent", Some(&sentinel_usage))?;
        Ok(())
    })
    .expect("set sentinel subtree usage");

    let paused_parent = store
        .read_run_meta_with_usage("run-parent")
        .expect("read paused parent")
        .expect("meta")
        .record
        .expect("record");
    assert_eq!(paused_parent.token_usage, Some(7777));
    assert_eq!(
        paused_parent.estimated_model_cost.expect("cost")["by_model"]["acp:fake/fake-m1"]["amount"],
        json!(0.42)
    );

    let listed = store
        .list_run_records_with_usage_for_project(None)
        .expect("list runs");
    let listed_parent = listed
        .iter()
        .find(|r| r.run_id == "run-parent")
        .expect("listed parent");
    assert_eq!(listed_parent.token_usage, Some(7777));
    let listed_child_a = listed
        .iter()
        .find(|r| r.run_id == "run-child-a")
        .expect("listed child-a");
    assert_eq!(listed_child_a.token_usage, Some(170));
}

#[test]
fn mark_record_canceled_clears_stale_failure_kind() {
    let mut record = RunRecord::new("run-cancel-race", "/tmp/project");
    record.failure_kind = Some(attractor_core::FailureKind::Runtime);
    attractor_runtime::mark_record_canceled(&mut record, "aborted_by_user");
    assert_eq!(record.status, "canceled");
    assert_eq!(record.failure_kind, None);
    assert_eq!(record.outcome, None);
    assert_eq!(record.outcome_reason_code, None);
}

#[test]
fn incremental_usage_cache_matches_cold_replay_and_skips_rescanning_stopped_children() {
    use attractor_core::RawRuntimeEvent;
    use attractor_runtime::CreateRunRequest;

    let temp = tempfile::tempdir().expect("tempdir");
    let store = RunStore::for_home(temp.path().join("spark-home"));
    let project_path = temp.path().join("project");
    std::fs::create_dir_all(&project_path).expect("project dir");

    let codergen = |run_id: &str, node_id: &str, event_type: &str, payload: Value| {
        let mut event = RawRuntimeEvent::new("CodergenAdapter", run_id);
        event.payload.insert("node_id".to_string(), json!(node_id));
        event
            .payload
            .insert("adapter_event_type".to_string(), json!(event_type));
        event.payload.insert("payload".to_string(), payload);
        event
    };

    // 1. Multi-node run through PipelineExecutor: cached incremental breakdown
    //    matches cold replay and survives direct SQLite event inserts.
    let mut flow = agent_flow();
    flow.nodes
        .insert("verify".to_string(), agent_node("verify", "done"));
    flow.nodes
        .insert("build".to_string(), agent_node("build", "verify"));
    let runner = RuntimeHandlerRunner::new()
        .with_codergen_backend_factory(|| Box::new(UsageEmittingBackend));
    let exec_result = PipelineExecutor::new(runner)
        .execute(ExecuteRunRequest {
            store: store.clone(),
            record: record("run-multi-node", &project_path),
            flow,
            flow_definition_json: None,
            launch_context: LaunchContext::empty(),
            runtime_context: Default::default(),
            max_steps: None,
            start: ExecutionStart::Fresh,
        })
        .expect("execute multi-node");
    assert_eq!(exec_result.status, "completed");
    let multi_entries = store
        .read_codergen_journal_entries("run-multi-node")
        .expect("multi entries");
    let cold_multi = RunUsageAccumulator::from_entries(&multi_entries, "compat-model").breakdown();
    let cached_multi = store
        .read_run_usage_breakdown("run-multi-node", "compat-model")
        .expect("cached multi");
    assert_eq!(cached_multi, cold_multi);
    assert_eq!(cached_multi.as_ref().unwrap().totals.total_tokens, 2000);

    // 2. Direct SQLite insert bypassing append_event on an active run catches
    //    up cleanly without losing or double-counting cached state.
    let mut active_direct = record("run-direct-sqlite", &project_path);
    active_direct.model = "gpt-5".to_string();
    active_direct.status = "running".to_string();
    let active_direct_paths = store
        .create_run(CreateRunRequest {
            record: active_direct,
            ..Default::default()
        })
        .expect("create direct run");
    store
        .append_event(
            &active_direct_paths,
            codergen(
                "run-direct-sqlite",
                "n1",
                "codex_app_server_request_completed",
                json!({"token_usage": {"input_tokens": 100, "output_tokens": 25}}),
            ),
        )
        .expect("append n1");
    assert_eq!(
        store
            .read_run_usage_breakdown("run-direct-sqlite", "gpt-5")
            .expect("warm cache")
            .unwrap()
            .totals
            .total_tokens,
        125
    );
    // Bypass RunStore::append_event and insert directly through StateDatabase.
    store
        .database()
        .expect("db")
        .write_run::<_, spark_storage::StorageError>(|tx| {
            tx.append_event(
                "run-direct-sqlite",
                "CodergenAdapter",
                "2026-07-09T10:01:00Z",
                &json!({
                    "node_id": "n2",
                    "adapter_event_type": "codex_app_server_request_completed",
                    "payload": {"token_usage": {"input_tokens": 200, "output_tokens": 50}}
                }),
            )?;
            Ok(())
        })
        .expect("direct insert");

    let direct_entries = store
        .read_codergen_journal_entries("run-direct-sqlite")
        .expect("direct entries");
    let cold_direct = RunUsageAccumulator::from_entries(&direct_entries, "gpt-5").breakdown();
    let cached_direct = store
        .read_run_usage_breakdown("run-direct-sqlite", "gpt-5")
        .expect("cached after direct insert");
    assert_eq!(cached_direct, cold_direct);
    assert_eq!(cached_direct.as_ref().unwrap().totals.total_tokens, 375);

    // 3. Nested fan-out subtree: once children stop with persisted usage,
    //    live ancestor rollups and later ancestor stops merge stored
    //    `subtree_usage_json` / `token_usage_breakdown` without rescanning
    //    stopped children's `run_events`.
    let mut parent = record("fanout-parent", &project_path);
    parent.model = "gpt-5.5".to_string();
    parent.status = "running".to_string();
    let parent_paths = store
        .create_run(CreateRunRequest {
            record: parent,
            ..Default::default()
        })
        .expect("create fanout parent");

    let mut mid = record("fanout-mid", &project_path);
    mid.model = "gpt-5".to_string();
    mid.status = "running".to_string();
    mid.parent_run_id = Some("fanout-parent".to_string());
    mid.parent_node_id = Some("fan".to_string());
    mid.root_run_id = Some("fanout-parent".to_string());
    mid.child_invocation_index = Some(1);
    let mid_paths = store
        .create_run(CreateRunRequest {
            record: mid,
            ..Default::default()
        })
        .expect("create fanout mid");

    let mut grand = record("fanout-grand", &project_path);
    grand.model = "acp-default".to_string();
    grand.status = "running".to_string();
    grand.parent_run_id = Some("fanout-mid".to_string());
    grand.parent_node_id = Some("leaf".to_string());
    grand.root_run_id = Some("fanout-parent".to_string());
    grand.child_invocation_index = Some(1);
    let grand_paths = store
        .create_run(CreateRunRequest {
            record: grand,
            ..Default::default()
        })
        .expect("create fanout grand");

    let mut sibling_done = record("fanout-sibling-done", &project_path);
    sibling_done.model = "gpt-5.4".to_string();
    sibling_done.status = "running".to_string();
    sibling_done.parent_run_id = Some("fanout-parent".to_string());
    sibling_done.parent_node_id = Some("fan".to_string());
    sibling_done.root_run_id = Some("fanout-parent".to_string());
    sibling_done.child_invocation_index = Some(2);
    let sibling_done_paths = store
        .create_run(CreateRunRequest {
            record: sibling_done,
            ..Default::default()
        })
        .expect("create sibling done");

    let mut sibling_active = record("fanout-sibling-active", &project_path);
    sibling_active.model = "gpt-5.4".to_string();
    sibling_active.status = "running".to_string();
    sibling_active.parent_run_id = Some("fanout-parent".to_string());
    sibling_active.parent_node_id = Some("fan".to_string());
    sibling_active.root_run_id = Some("fanout-parent".to_string());
    sibling_active.child_invocation_index = Some(3);
    let sibling_active_paths = store
        .create_run(CreateRunRequest {
            record: sibling_active,
            ..Default::default()
        })
        .expect("create sibling active");

    // Emit usage for grand (ACP with reported cost), mid, and sibling_done, then stop them
    // with persisted record breakdowns (matching PipelineExecutor::finalize_completed).
    store
        .append_event(
            &grand_paths,
            codergen(
                "fanout-grand",
                "work",
                "agent_harness_request_completed",
                json!({
                    "provider": "acp:fake",
                    "model": "m-cost",
                    "token_usage": {"input_tokens": 60, "output_tokens": 15, "cost_usd": 0.33},
                }),
            ),
        )
        .expect("grand usage");
    let grand_bd = store
        .read_run_usage_breakdown("fanout-grand", "acp-default")
        .unwrap()
        .unwrap();
    store
        .update_run_record("fanout-grand", |r| {
            r.status = "completed".to_string();
            r.token_usage = Some(grand_bd.totals.total_tokens);
            r.token_usage_breakdown = Some(grand_bd.to_value());
            r.estimated_model_cost = estimate_model_cost(&grand_bd);
        })
        .expect("stop grand");

    store
        .append_event(
            &mid_paths,
            codergen(
                "fanout-mid",
                "work",
                "codex_app_server_request_completed",
                json!({"token_usage": {"input_tokens": 100, "output_tokens": 25}}),
            ),
        )
        .expect("mid usage");
    let mid_bd = store
        .read_run_usage_breakdown("fanout-mid", "gpt-5")
        .unwrap()
        .unwrap();
    store
        .update_run_record("fanout-mid", |r| {
            r.status = "completed".to_string();
            r.token_usage = Some(mid_bd.totals.total_tokens);
            r.token_usage_breakdown = Some(mid_bd.to_value());
            r.estimated_model_cost = estimate_model_cost(&mid_bd);
        })
        .expect("stop mid");

    store
        .append_event(
            &sibling_done_paths,
            codergen(
                "fanout-sibling-done",
                "work",
                "codex_app_server_request_completed",
                json!({"token_usage": {"input_tokens": 200, "output_tokens": 50}}),
            ),
        )
        .expect("sibling done usage");
    let sibling_done_bd = store
        .read_run_usage_breakdown("fanout-sibling-done", "gpt-5.4")
        .unwrap()
        .unwrap();
    store
        .update_run_record("fanout-sibling-done", |r| {
            r.status = "completed".to_string();
            r.token_usage = Some(sibling_done_bd.totals.total_tokens);
            r.token_usage_breakdown = Some(sibling_done_bd.to_value());
            r.estimated_model_cost = estimate_model_cost(&sibling_done_bd);
        })
        .expect("stop sibling done");

    // Delete all run_events for the stopped children while parent and sibling_active
    // are still active: any rescan of stopped children would drop their 450 tokens!
    store
        .database()
        .expect("db")
        .write_run::<_, spark_storage::StorageError>(|tx| {
            for id in ["fanout-grand", "fanout-mid", "fanout-sibling-done"] {
                tx.delete_run_events(id)?;
            }
            Ok(())
        })
        .expect("wipe stopped child events");

    // Emit live usage on the still-active sibling and parent.
    store
        .append_event(
            &sibling_active_paths,
            codergen(
                "fanout-sibling-active",
                "work",
                "codex_app_server_session_event",
                json!({"token_usage": {"input_tokens": 80, "output_tokens": 20}}),
            ),
        )
        .expect("sibling active usage");
    store
        .append_event(
            &parent_paths,
            codergen(
                "fanout-parent",
                "coord",
                "codex_app_server_request_completed",
                json!({"token_usage": {"input_tokens": 40, "output_tokens": 10}}),
            ),
        )
        .expect("parent usage");

    // Live read on the active tree merges stopped subtree_usage_json (mid: 200),
    // stopped leaf token_usage_breakdown (sibling_done: 250), and active caches
    // (sibling_active: 100, parent: 50) => 600 total tokens and $0.33 ACP cost.
    let live_parent = store
        .read_run_record_with_usage("fanout-parent")
        .expect("live parent")
        .expect("parent record");
    assert_eq!(live_parent.token_usage, Some(600));
    let live_cost = live_parent.estimated_model_cost.expect("live cost");
    assert_eq!(
        live_cost["by_model"]["acp:fake/m-cost"]["amount"],
        json!(0.33)
    );

    // Completing the remaining active sibling and parent persists the same exact
    // 600-token rollup without ever rescanning the deleted stopped-child events.
    let active_bd = store
        .read_run_usage_breakdown("fanout-sibling-active", "gpt-5.4")
        .unwrap()
        .unwrap();
    store
        .update_run_record("fanout-sibling-active", |r| {
            r.status = "completed".to_string();
            r.token_usage = Some(active_bd.totals.total_tokens);
            r.token_usage_breakdown = Some(active_bd.to_value());
            r.estimated_model_cost = estimate_model_cost(&active_bd);
        })
        .expect("stop sibling active");
    let parent_bd = store
        .read_run_usage_breakdown("fanout-parent", "gpt-5.5")
        .unwrap()
        .unwrap();
    store
        .update_run_record("fanout-parent", |r| {
            r.status = "completed".to_string();
            r.token_usage = Some(parent_bd.totals.total_tokens);
            r.token_usage_breakdown = Some(parent_bd.to_value());
            r.estimated_model_cost = estimate_model_cost(&parent_bd);
        })
        .expect("stop parent");

    let final_parent = store
        .read_run_record_with_usage("fanout-parent")
        .expect("final parent")
        .expect("parent");
    assert_eq!(final_parent.token_usage, Some(600));
    assert_eq!(
        final_parent.estimated_model_cost.expect("final cost")["by_model"]["acp:fake/m-cost"]
            ["amount"],
        json!(0.33)
    );
}

#[test]
fn stopping_child_with_stale_or_absent_breakdown_via_update_run_record_matches_cold_replay() {
    use attractor_core::RawRuntimeEvent;
    use attractor_runtime::CreateRunRequest;

    let temp = tempfile::tempdir().expect("tempdir");
    let store = RunStore::for_home(temp.path().join("spark-home"));
    let project_path = temp.path().join("project");
    std::fs::create_dir_all(&project_path).expect("project dir");

    let codergen = |run_id: &str, node_id: &str, event_type: &str, payload: Value| {
        let mut event = RawRuntimeEvent::new("CodergenAdapter", run_id);
        event.payload.insert("node_id".to_string(), json!(node_id));
        event
            .payload
            .insert("adapter_event_type".to_string(), json!(event_type));
        event.payload.insert("payload".to_string(), payload);
        event
    };

    let mut parent = record("stale-parent", &project_path);
    parent.model = "gpt-5.5".to_string();
    parent.status = "running".to_string();
    store
        .create_run(CreateRunRequest {
            record: parent,
            ..Default::default()
        })
        .expect("create parent");

    let mut child_stale = record("stale-child", &project_path);
    child_stale.model = "gpt-5".to_string();
    child_stale.status = "running".to_string();
    child_stale.parent_run_id = Some("stale-parent".to_string());
    child_stale.parent_node_id = Some("sub".to_string());
    child_stale.root_run_id = Some("stale-parent".to_string());
    child_stale.child_invocation_index = Some(1);
    let child_stale_paths = store
        .create_run(CreateRunRequest {
            record: child_stale,
            ..Default::default()
        })
        .expect("create stale child");

    let mut child_absent = record("absent-child", &project_path);
    child_absent.model = "gpt-5.4".to_string();
    child_absent.status = "running".to_string();
    child_absent.parent_run_id = Some("stale-parent".to_string());
    child_absent.parent_node_id = Some("sub".to_string());
    child_absent.root_run_id = Some("stale-parent".to_string());
    child_absent.child_invocation_index = Some(2);
    let child_absent_paths = store
        .create_run(CreateRunRequest {
            record: child_absent,
            ..Default::default()
        })
        .expect("create absent child");

    // `stale-child` completes node 1 (100 tokens) and persists that breakdown
    // onto `record_json`, then streams an in-flight node 2 session event
    // (+70 tokens = 170 total) before crashing and being stopped via
    // `update_run_record` (like `fail_recovery` or `finish_launch_failure`).
    store
        .append_event(
            &child_stale_paths,
            codergen(
                "stale-child",
                "node-1",
                "codex_app_server_request_completed",
                json!({"token_usage": {"input_tokens": 80, "output_tokens": 20}}),
            ),
        )
        .expect("node 1 event");
    let node1_bd = store
        .read_run_usage_breakdown("stale-child", "gpt-5")
        .expect("node 1 breakdown")
        .expect("breakdown");
    store
        .update_run_record("stale-child", |r| {
            r.token_usage = Some(node1_bd.totals.total_tokens);
            r.token_usage_breakdown = Some(node1_bd.to_value());
            r.estimated_model_cost = estimate_model_cost(&node1_bd);
        })
        .expect("persist stale node-1 breakdown");
    store
        .append_event(
            &child_stale_paths,
            codergen(
                "stale-child",
                "node-2",
                "codex_app_server_session_event",
                json!({"token_usage": {"input_tokens": 55, "output_tokens": 15}}),
            ),
        )
        .expect("in-flight node 2 event");

    // `absent-child` emits usage events with no `token_usage_breakdown` written.
    store
        .append_event(
            &child_absent_paths,
            codergen(
                "absent-child",
                "work",
                "codex_app_server_session_event",
                json!({"token_usage": {"input_tokens": 70, "output_tokens": 20}}),
            ),
        )
        .expect("absent child event");

    // Stop both children and the parent directly via `update_run_record` without
    // any caller-side usage refresh.
    store
        .update_run_record("stale-child", |r| r.status = "failed".to_string())
        .expect("fail stale child");
    store
        .update_run_record("absent-child", |r| r.status = "failed".to_string())
        .expect("fail absent child");
    store
        .update_run_record("stale-parent", |r| r.status = "failed".to_string())
        .expect("fail parent");

    // Compute ground-truth cold replay across all runs in the subtree.
    let mut cold = attractor_runtime::usage::TokenUsageBreakdown::default();
    for (run_id, model) in [
        ("stale-parent", "gpt-5.5"),
        ("stale-child", "gpt-5"),
        ("absent-child", "gpt-5.4"),
    ] {
        let entries = store
            .read_codergen_journal_entries(run_id)
            .expect("cold entries");
        if let Some(bd) = RunUsageAccumulator::from_entries(&entries, model).breakdown() {
            cold.merge(&bd);
        }
    }
    assert_eq!(cold.totals.total_tokens, 260);

    // Both children must have their exact own usage refreshed into record_json.
    let persisted_stale = store
        .read_run_record(&child_stale_paths)
        .expect("read stale")
        .expect("stale record");
    assert_eq!(persisted_stale.token_usage, Some(170));
    let persisted_absent = store
        .read_run_record(&child_absent_paths)
        .expect("read absent")
        .expect("absent record");
    assert_eq!(persisted_absent.token_usage, Some(90));

    // Parent rollup matches cold replay identically.
    let rolled_parent = store
        .read_run_record_with_usage("stale-parent")
        .expect("read parent")
        .expect("parent record");
    assert_eq!(rolled_parent.token_usage, Some(cold.totals.total_tokens));
    assert_eq!(rolled_parent.token_usage_breakdown, Some(cold.to_value()));
    assert_eq!(
        rolled_parent.estimated_model_cost,
        estimate_model_cost(&cold)
    );
}
