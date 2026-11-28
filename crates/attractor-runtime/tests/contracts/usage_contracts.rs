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

#[test]
fn legacy_token_usage_events_only_count_when_no_completed_event_carried_usage() {
    let legacy_only = vec![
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
            "LLMTokenUsage",
            json!({
                "node_id": "verify",
                "token_usage": {"input_tokens": 30, "output_tokens": 10},
            }),
        ),
    ];
    let breakdown = project_run_usage(&legacy_only, "compat-model").expect("usage");
    assert_eq!(breakdown.totals.total_tokens, 190);
    assert_eq!(
        breakdown.by_model.keys().collect::<Vec<_>>(),
        vec!["compat-model"]
    );

    // With an authoritative completed event present, the duplicated legacy
    // usage events are ignored.
    let mixed = vec![
        journal_entry(
            1,
            "LLMTokenUsage",
            json!({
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
    let breakdown = project_run_usage(&mixed, "compat-model").expect("usage");
    assert_eq!(breakdown.totals.total_tokens, 150);
    assert_eq!(breakdown.by_model.keys().collect::<Vec<_>>(), vec!["gpt-5"]);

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
            events: vec![spark_agent_adapter::CodergenEvent::new(
                "rust_llm_adapter_request_completed",
                BTreeMap::from([
                    ("node_id".to_string(), json!(request.node_id)),
                    ("model".to_string(), json!("gpt-5")),
                    (
                        "token_usage".to_string(),
                        json!({"input_tokens": 800, "output_tokens": 200}),
                    ),
                ]),
            )],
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
        let event = spark_agent_adapter::CodergenEvent::new(
            "codex_app_server_session_event",
            BTreeMap::from([
                ("node_id".to_string(), json!(request.node_id)),
                ("model".to_string(), json!("gpt-5")),
                (
                    "token_usage".to_string(),
                    json!({"total": {"inputTokens": 8, "outputTokens": 2, "totalTokens": 10}}),
                ),
            ]),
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
                        result_summary: false,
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
    let store = RunStore::for_runs_root(attractor_runtime::RunsRoot::Home(
        temp.path().join("spark-home"),
    ));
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

/// An `openai` model that makes a tool round then answers: 100 then 200
/// input tokens, 10 output each.
struct ToolRoundModel;

impl unified_llm_adapter::ProviderAdapter for ToolRoundModel {
    fn name(&self) -> &str {
        "openai"
    }

    fn complete(
        &self,
        _request: unified_llm_adapter::Request,
    ) -> Result<unified_llm_adapter::Response, unified_llm_adapter::AdapterError> {
        unreachable!("native nodes stream")
    }

    fn stream(
        &self,
        request: unified_llm_adapter::Request,
    ) -> Result<unified_llm_adapter::StreamEvents, unified_llm_adapter::AdapterError> {
        use unified_llm_adapter::{FinishReason, StreamEvent, StreamEventType, ToolCall, Usage};
        let tool_round = !request
            .messages
            .iter()
            .any(|message| message.role == unified_llm_adapter::MessageRole::Tool);
        let (mut events, input_tokens) = if tool_round {
            let call = ToolCall::new("call-1", "shell", json!({"command": "true"}));
            (
                vec![StreamEvent {
                    tool_call: Some(call),
                    ..StreamEvent::new(StreamEventType::ToolCallEnd)
                }],
                100,
            )
        } else {
            (
                vec![StreamEvent::text_delta("{\"decision\":\"done\"}")],
                200,
            )
        };
        let reason = if tool_round {
            FinishReason::ToolCalls
        } else {
            FinishReason::Stop
        };
        events.push(StreamEvent::finish(
            reason,
            Some(Usage {
                input_tokens,
                output_tokens: 10,
                ..Usage::default()
            }),
        ));
        Ok(unified_llm_adapter::stream_events(
            events.into_iter().map(Ok),
        ))
    }
}

/// Runs a flow whose build node is a native agent session with a tool round,
/// and returns the persisted record and the build node's activity events.
fn run_native_tool_round_node(temp: &Path) -> (RunRecord, Vec<spark_storage::ActivityEvent>) {
    let store = RunStore::for_runs_dir(temp.join("runs"));
    let project_path = temp.join("project");
    std::fs::create_dir_all(&project_path).expect("project dir");
    let runner = RuntimeHandlerRunner::new().with_codergen_backend_factory(|| {
        let model: Arc<dyn unified_llm_adapter::ProviderAdapter> = Arc::new(ToolRoundModel);
        let client = unified_llm_adapter::Client::from_adapters(vec![model], None).expect("client");
        Box::new(spark_agent_adapter::RustLlmCodergenBackend::new(client))
    });
    let mut flow = agent_flow();
    let build = flow.nodes.get_mut("build").expect("build node");
    build.execution = Some(attractor_core::ExecutionConfig {
        llm_provider: Some("openai".to_string()),
        llm_model: Some("gpt-5.5".to_string()),
        ..Default::default()
    });
    build
        .extensions
        .insert("codergen.requires_tools".to_string(), json!(true));
    let result = PipelineExecutor::new(runner)
        .execute(ExecuteRunRequest {
            store: store.clone(),
            record: record("run-native-usage", &project_path),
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
        .run_root(&project_path.to_string_lossy(), "run-native-usage")
        .expect("run root");
    let build = store
        .list_node_executions(&paths)
        .expect("executions")
        .into_iter()
        .find(|execution| execution.node_id == "build")
        .expect("build execution");
    let events = store
        .read_node_execution_events(&paths, "build", build.stage_index, build.attempt)
        .expect("read events")
        .expect("events");
    let record = store
        .read_run_record(&paths)
        .expect("read record")
        .expect("record");
    (record, events)
}

#[test]
fn a_native_nodes_run_record_usage_sums_every_model_request() {
    let temp = tempfile::tempdir().expect("tempdir");
    let (record, _) = run_native_tool_round_node(temp.path());

    // The tool round, the unconstrained answer, and the decision-envelope
    // node's final answer under its schema: three requests.
    assert_eq!(record.token_usage, Some(530));
    let breakdown = record.token_usage_breakdown.expect("breakdown");
    assert_eq!(breakdown["input_tokens"], 500);
    assert_eq!(breakdown["output_tokens"], 30);
    assert_eq!(breakdown["by_model"]["gpt-5.5"]["input_tokens"], 500);
}

#[test]
fn a_native_nodes_live_usage_is_its_running_total_across_requests() {
    let temp = tempfile::tempdir().expect("tempdir");
    let (_, events) = run_native_tool_round_node(temp.path());

    // Live usage as the runtime projects the node's events while it runs:
    // after each usage event, the node's running total.
    let mut usage = RunUsageAccumulator::new("fallback");
    let mut live = Vec::new();
    for event in &events {
        usage.apply_activity_events(std::slice::from_ref(event));
        if event.event["payload"]["kind"] == json!("model_usage_update") {
            live.push(usage.breakdown().expect("live usage").totals.input_tokens);
        }
    }
    assert_eq!(live, vec![100, 300, 500]);
    assert_eq!(usage.breakdown().expect("usage").totals.input_tokens, 500);
}
