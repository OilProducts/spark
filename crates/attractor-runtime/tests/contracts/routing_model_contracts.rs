//! Step-2 routing contract: declared decisions, exact dispatch, visit
//! limits, execution errors, tool adapters, switches, declared exits and
//! structured forks, through root and branch runners.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use attractor_core::{ContextMap, FailureKind, FlowDefinition, LaunchContext, Outcome, RunRecord};
use attractor_runtime::{
    ExecuteRunRequest, ExecutionStart, HandlerRuntime, PipelineExecutionResult, PipelineExecutor,
    RunRootPaths, RunStore, RuntimeHandlerRunner, HANDLER_CODERGEN, HANDLER_TOOL,
};
use serde_json::{json, Value};

#[path = "cancellation_matrix_contracts.rs"]
mod cancellation_matrix_contracts;

fn route(to: &str) -> Value {
    json!({"to": to, "description": format!("Continue at {to}.")})
}

fn agent(routes: Value) -> Value {
    json!({"kind": "agent_task", "contracts": {"response": "decision_envelope"}, "routes": routes})
}

fn exit(name: &str, outcome: &str) -> Value {
    json!({"kind": "exit", "config": {"kind": "exit", "result": {"name": name, "outcome": outcome}, "result_summary": false}})
}

fn parse_flow(nodes: Value) -> FlowDefinition {
    let flow: FlowDefinition =
        serde_json::from_value(json!({"schema_version": "2", "id": "contract", "nodes": nodes}))
            .expect("flow JSON");
    flow.validate().expect("valid flow");
    flow
}

/// Node id -> answers consumed in order (the last one repeats).
type Script = BTreeMap<String, VecDeque<Outcome>>;

fn script(entries: &[(&str, Vec<Outcome>)]) -> Arc<Mutex<Script>> {
    Arc::new(Mutex::new(
        entries
            .iter()
            .map(|(node, answers)| (node.to_string(), answers.iter().cloned().collect()))
            .collect(),
    ))
}

fn answer(script: &Mutex<Script>, calls: &Mutex<Vec<String>>, runtime: &HandlerRuntime) -> Outcome {
    calls.lock().unwrap().push(runtime.node_id.clone());
    let mut script = script.lock().unwrap();
    let answers = script
        .get_mut(&runtime.node_id)
        .unwrap_or_else(|| panic!("no scripted answer for {}", runtime.node_id));
    if answers.len() > 1 {
        answers.pop_front().unwrap()
    } else {
        answers.front().cloned().expect("answer")
    }
}

/// A runner whose agent and tool nodes answer from `script`.
fn scripted_runner(
    script: Arc<Mutex<Script>>,
    script_tools: bool,
) -> (RuntimeHandlerRunner, Arc<Mutex<Vec<String>>>) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut runner = RuntimeHandlerRunner::new();
    let mut handler_types = vec![HANDLER_CODERGEN];
    if script_tools {
        handler_types.push(HANDLER_TOOL);
    }
    for handler_type in handler_types {
        let (script, calls) = (script.clone(), calls.clone());
        runner.register_thread_safe_handler_fn(handler_type, move |runtime| {
            Ok(answer(&script, &calls, &runtime))
        });
    }
    (runner, calls)
}

fn run_record(run_id: impl Into<String>, working_directory: impl Into<String>) -> RunRecord {
    let mut record = RunRecord::new(run_id, working_directory);
    record.provider = "codex".to_string();
    record.llm_provider = "codex".to_string();
    record.model = "test-model".to_string();
    record
}

struct Run {
    result: PipelineExecutionResult,
    store: RunStore,
    _temp: tempfile::TempDir,
    workdir: PathBuf,
}

fn execute(
    flow: FlowDefinition,
    runner: RuntimeHandlerRunner,
    start: Option<ExecutionStart>,
) -> Run {
    let temp = tempfile::tempdir().expect("tempdir");
    execute_in(temp, flow, runner, start)
}

fn execute_in(
    temp: tempfile::TempDir,
    flow: FlowDefinition,
    runner: RuntimeHandlerRunner,
    start: Option<ExecutionStart>,
) -> Run {
    let store = RunStore::for_runs_dir(temp.path().join("runs"));
    let workdir = temp.path().join("work");
    std::fs::create_dir_all(&workdir).unwrap();
    let mut record = run_record("run-contract", workdir.to_string_lossy());
    record.model = "test-model".to_string();
    let result = PipelineExecutor::new(runner)
        .execute(ExecuteRunRequest {
            store: store.clone(),
            record,
            flow,
            flow_definition_json: None,
            launch_context: LaunchContext::empty(),
            runtime_context: ContextMap::new(),
            max_steps: None,
            start: start.unwrap_or_default(),
        })
        .expect("execute");
    Run {
        result,
        store,
        _temp: temp,
        workdir,
    }
}

impl Run {
    fn record(&self) -> RunRecord {
        let paths = self.store.find_run_root("run-contract").unwrap().unwrap();
        self.store.read_run_record(&paths).unwrap().unwrap()
    }

    fn status_json(&self, node: &str, stage: u64, attempt: u64) -> Value {
        let paths = self.store.find_run_root("run-contract").unwrap().unwrap();
        let root = self
            .store
            .node_execution_root(&paths, node, stage, attempt)
            .unwrap();
        serde_json::from_str(&std::fs::read_to_string(root.join("status.json")).unwrap()).unwrap()
    }

    fn events(&self, event_type: &str) -> Vec<Value> {
        let paths = self.store.find_run_root("run-contract").unwrap().unwrap();
        self.store
            .read_raw_events(&paths)
            .unwrap()
            .into_iter()
            .filter(|event| event.event_type == event_type)
            .map(|event| Value::Object(event.payload.into_iter().collect()))
            .collect()
    }
}

fn count(calls: &Mutex<Vec<String>>, node: &str) -> usize {
    calls
        .lock()
        .unwrap()
        .iter()
        .filter(|call| *call == node)
        .count()
}

fn completed(decision: &str) -> Outcome {
    Outcome::completed(decision)
}

fn review_loop(implement_visits: u64) -> FlowDefinition {
    parse_flow(json!({
        "start": {"kind": "start", "routes": {"next": route("implement")}},
        "implement": {
            "kind": "agent_task", "contracts": {"response": "decision_envelope"},
            "runtime": {"max_visits": implement_visits},
            "routes": {"ready_for_review": route("review"), "unfinished": route("implement"), "blocked": route("failed")}
        },
        "review": agent(json!({"ready": route("done"), "fix": route("implement"), "blocked": route("failed")})),
        "done": exit("completed", "success"),
        "failed": exit("blocked", "failure"),
    }))
}

#[test]
fn decisions_dispatch_by_exact_lookup_and_unfinished_work_cannot_skip_review() {
    let answers = script(&[
        (
            "implement",
            vec![completed("unfinished"), completed("ready_for_review")],
        ),
        ("review", vec![completed("fix"), completed("ready")]),
    ]);
    // implement: unfinished, ready_for_review, then (after fix) ready_for_review.
    answers
        .lock()
        .unwrap()
        .get_mut("implement")
        .unwrap()
        .push_back(completed("ready_for_review"));
    let (runner, calls) = scripted_runner(answers, false);
    let run = execute(review_loop(5), runner, None);
    assert_eq!(run.result.status, "completed");
    assert_eq!(
        calls.lock().unwrap().clone(),
        ["implement", "implement", "review", "implement", "review"]
    );
    let record = run.record();
    assert_eq!(record.outcome.as_deref(), Some("success"));
    assert_eq!(record.outcome_reason_code.as_deref(), Some("completed"));
    // The durable trace keeps each decision and its transition (stage 0 is
    // the start node).
    assert_eq!(run.status_json("review", 3, 0)["decision"], json!("fix"));
    let transitions = run.events("StageTransition");
    assert!(transitions.iter().any(|event| event["node_id"] == "review"
        && event["decision"] == "fix"
        && event["target"] == "implement"
        && event["visit"] == 3));
}

#[test]
fn an_undeclared_decision_fails_the_run_with_the_declared_set() {
    for decision in ["Ready", "approve", ""] {
        let answers = script(&[
            ("implement", vec![completed("ready_for_review")]),
            ("review", vec![completed(decision)]),
        ]);
        let (runner, calls) = scripted_runner(answers, false);
        let run = execute(review_loop(5), runner, None);
        assert_eq!(run.result.status, "failed", "{decision}");
        // The persisted record, which every reader uses, never claims success.
        assert_eq!(run.record().status, "failed", "{decision}");
        assert_eq!(run.record().outcome, None, "{decision}");
        let reason = &run.record().last_error;
        assert!(reason.starts_with("no_matching_route"), "{reason}");
        assert!(
            reason.contains(&format!("returned decision {decision:?}")),
            "{reason}"
        );
        assert!(reason.contains(r#""blocked" -> "failed""#), "{reason}");
        assert!(reason.contains(r#""fix" -> "implement""#), "{reason}");
        assert!(reason.contains(r#""ready" -> "done""#), "{reason}");
        assert_eq!(count(&calls, "implement"), 1);
        // The completed invocation is recorded as it was returned.
        let status = run.status_json("review", 2, 0);
        assert_eq!(status["status"], json!("completed"));
        assert_eq!(status["decision"], json!(decision));
    }
}

/// Again-to-exhaustion: a decision whose target used all its visits fails
/// the run; no other route (not even `ready`) is ever taken instead.
#[test]
fn a_decision_selecting_an_exhausted_target_fails_without_another_route() {
    let answers = script(&[
        ("implement", vec![completed("ready_for_review")]),
        ("review", vec![completed("fix")]),
    ]);
    let (runner, calls) = scripted_runner(answers, false);
    let run = execute(review_loop(2), runner, None);
    assert_eq!(run.result.status, "failed");
    let reason = run.record().last_error;
    assert_eq!(
        reason,
        r#"visit_limit_reached: node "review" decision "fix" selects "implement", which used 2 of its 2 visits"#
    );
    assert_eq!(count(&calls, "implement"), 2);
    assert_eq!(count(&calls, "review"), 2);
    assert!(!run.result.route_trace.contains(&"done".to_string()));
    assert_eq!(run.status_json("review", 4, 0)["decision"], json!("fix"));
}

#[test]
fn execution_errors_retry_within_one_visit_then_fail_without_a_decision() {
    // A retryable runtime error is retried once by default, then succeeds.
    let answers = script(&[
        (
            "implement",
            vec![
                Outcome::error(FailureKind::Runtime, "provider timeout", Some(true)),
                completed("ready_for_review"),
            ],
        ),
        ("review", vec![completed("ready")]),
    ]);
    let (runner, calls) = scripted_runner(answers, false);
    let run = execute(review_loop(1), runner, None);
    assert_eq!(run.result.status, "completed");
    // Both attempts belong to one visit, so max_visits 1 still holds.
    assert_eq!(count(&calls, "implement"), 2);
    assert_eq!(
        run.status_json("implement", 1, 0)["failure_kind"],
        json!("runtime")
    );
    assert_eq!(
        run.status_json("implement", 1, 1)["decision"],
        json!("ready_for_review")
    );

    // Exhausted retries and nonretryable errors fail the run; the blocked
    // route is never taken for them.
    for error in [
        Outcome::error(FailureKind::Runtime, "provider down", Some(true)),
        Outcome::error(
            FailureKind::Contract,
            "invalid decision envelope",
            Some(false),
        ),
    ] {
        let answers = script(&[("implement", vec![error.clone()])]);
        let (runner, calls) = scripted_runner(answers, false);
        let run = execute(review_loop(3), runner, None);
        assert_eq!(run.result.status, "failed");
        assert_eq!(run.record().last_error, error.failure_reason);
        let expected = if error.failure_kind == Some(FailureKind::Runtime) {
            2
        } else {
            1
        };
        assert_eq!(count(&calls, "implement"), expected);
        assert!(!run.result.route_trace.contains(&"failed".to_string()));
    }
}

#[test]
fn reaching_a_failure_exit_completes_the_run_with_its_declared_result() {
    let answers = script(&[(
        "implement",
        vec![Outcome {
            notes: "the credentials are unavailable".to_string(),
            ..completed("blocked")
        }],
    )]);
    let (runner, _calls) = scripted_runner(answers, false);
    let run = execute(review_loop(5), runner, None);
    assert_eq!(run.result.status, "completed");
    assert_eq!(run.result.current_node, "failed");
    let record = run.record();
    assert_eq!(record.status, "completed");
    assert_eq!(record.outcome.as_deref(), Some("failure"));
    assert_eq!(record.outcome_reason_code.as_deref(), Some("blocked"));
    assert_eq!(
        record.outcome_reason_message.as_deref(),
        Some("implement chose blocked: the credentials are unavailable")
    );
}

#[test]
fn a_failure_exit_reason_names_the_choice_in_the_flows_own_labels() {
    let flow = parse_flow(json!({
        "start": {"kind": "start", "routes": {"next": route("approve")}},
        "approve": {
            "kind": "human_gate", "label": "Approve Release", "config": {"kind": "human_gate", "prompt": "Ship?"},
            "routes": {"ship": route("done"), "hold": {"to": "held", "label": "Hold release", "description": "Wait."}}
        },
        "done": exit("completed", "success"),
        "held": exit("held", "failure"),
    }));
    let outcome =
        attractor_runtime::exit_terminal_outcome(&flow, "held", Some(("approve", "hold", "")))
            .expect("an exit result");
    assert_eq!(
        outcome.outcome_reason_message.as_deref(),
        Some("Approve Release chose Hold release")
    );
}

fn tool_flow(config: Value, routes: Value) -> FlowDefinition {
    let mut config = config;
    config["kind"] = json!("tool");
    parse_flow(json!({
        "start": {"kind": "start", "routes": {"next": route("check")}},
        "check": {"kind": "tool", "config": config, "routes": routes,
            "contracts": {"writes_context": ["context.result.count"]}},
        "after": agent(json!({"done": route("done")})),
        "repair": agent(json!({"done": route("done")})),
        "done": exit("completed", "success"),
    }))
}

fn run_tool(config: Value) -> (Run, Arc<Mutex<Vec<String>>>) {
    let flow = tool_flow(
        config,
        json!({"passed": route("after"), "rejected": route("repair")}),
    );
    let answers = script(&[
        ("after", vec![completed("done")]),
        ("repair", vec![completed("done")]),
    ]);
    let (runner, calls) = scripted_runner(answers, false);
    (execute(flow, runner, None), calls)
}

#[test]
fn exit_code_tools_select_mapped_decisions_and_fail_on_unmapped_codes() {
    let codes =
        |command: &str| json!({"command": command, "exit_codes": {"0": "passed", "1": "rejected"}});
    let (run, calls) = run_tool(codes("exit 1"));
    assert_eq!(run.result.status, "completed");
    assert_eq!(calls.lock().unwrap().clone(), ["repair"]);
    assert_eq!(run.result.context["tool.exit_code"], json!(1));

    let (run, calls) = run_tool(codes("echo setup broke >&2; exit 2"));
    assert_eq!(run.result.status, "failed");
    assert_eq!(
        run.record().last_error,
        "tool exited with unmapped code 2; stderr: setup broke"
    );
    assert!(calls.lock().unwrap().is_empty());
    assert_eq!(run.status_json("check", 1, 0)["status"], json!("error"));
}

#[test]
fn json_tools_require_exit_zero_and_one_declared_decision() {
    let json_mode = |command: &str| {
        json!({"command": command, "decision_field": "decision",
        "output_map": {"context.result.count": "count"}})
    };
    let (run, calls) = run_tool(json_mode(
        r#"printf '{"decision":"rejected","count":3,"notes":"3 checks failed"}'"#,
    ));
    assert_eq!(run.result.status, "completed");
    assert_eq!(calls.lock().unwrap().clone(), ["repair"]);
    assert_eq!(run.result.context["context.result.count"], json!(3));
    // The notes are the JSON's own notes, not the object that carried the decision.
    assert_eq!(
        run.status_json("check", 1, 0)["notes"],
        json!("3 checks failed")
    );

    for (command, reason) in [
        (
            r#"printf '{"decision":"passed","count":1}'; exit 1"#,
            "tool exited with code 1 instead of 0",
        ),
        ("echo not json", "tool stdout is not one JSON object"),
        (
            r#"printf '{"count":1}'"#,
            "tool JSON output has no decision field",
        ),
        (
            r#"printf '{"decision":"maybe","count":1}'"#,
            "undeclared decision \"maybe\"",
        ),
        // The decision is only accepted with its output_map values.
        (
            r#"printf '{"decision":"passed"}'"#,
            "tool.output_map path 'count' not found",
        ),
    ] {
        let (run, calls) = run_tool(json_mode(command));
        assert_eq!(run.result.status, "failed", "{command}");
        assert!(
            run.record().last_error.contains(reason),
            "{command}: {}",
            run.record().last_error
        );
        assert!(calls.lock().unwrap().is_empty(), "{command}");
        assert!(
            run.result.context.get("context.result.count").is_none(),
            "{command}"
        );
    }
}

#[test]
fn tool_timeouts_and_launch_failures_are_execution_errors() {
    let flow = {
        let mut flow = tool_flow(
            json!({"command": "sleep 5", "exit_codes": {"0": "passed", "1": "rejected"}}),
            json!({"passed": route("after"), "rejected": route("repair")}),
        );
        flow.nodes.get_mut("check").unwrap().runtime = Some(attractor_core::NodeRuntimeConfig {
            timeout: Some("200ms".to_string()),
            ..Default::default()
        });
        flow
    };
    let (runner, calls) = scripted_runner(script(&[]), false);
    let run = execute(flow, runner, None);
    assert_eq!(run.result.status, "failed");
    assert!(
        run.record().last_error.contains("timed out"),
        "{}",
        run.record().last_error
    );
    assert!(calls.lock().unwrap().is_empty());
}

fn switch_flow(count_json: &str) -> FlowDefinition {
    parse_flow(json!({
        "start": {"kind": "start", "routes": {"next": route("prepare")}},
        "prepare": {"kind": "tool",
            "config": {"kind": "tool", "command": format!("printf '{{\"conflict_count\":{count_json}}}'"),
                "exit_codes": {"0": "next"}, "output_map": {"context.integration.conflict_count": "conflict_count"}},
            "contracts": {"writes_context": ["context.integration.conflict_count"]},
            "routes": {"next": route("check_conflicts")}},
        "check_conflicts": {"kind": "switch",
            "contracts": {"reads_context": ["context.integration.conflict_count"]},
            "config": {"kind": "switch", "on": "context.integration.conflict_count",
                "cases": {"0": "clean"}, "otherwise": "conflicts"},
            "routes": {"clean": route("finish"), "conflicts": route("resolve")}},
        "finish": agent(json!({"done": route("done")})),
        "resolve": agent(json!({"done": route("done")})),
        "done": exit("completed", "success"),
    }))
}

#[test]
fn switches_compare_exact_scalars_and_fail_on_unsupported_values() {
    for (count, expected) in [
        ("0", "finish"),
        ("0.0", "finish"),
        ("2", "resolve"),
        (r#""0""#, "resolve"),
    ] {
        let answers = script(&[
            ("finish", vec![completed("done")]),
            ("resolve", vec![completed("done")]),
        ]);
        let (runner, calls) = scripted_runner(answers, false);
        let run = execute(switch_flow(count), runner, None);
        assert_eq!(run.result.status, "completed", "{count}");
        assert_eq!(calls.lock().unwrap().clone(), [expected], "{count}");
        assert_eq!(
            run.status_json("check_conflicts", 2, 0)["decision"],
            json!(if expected == "finish" {
                "clean"
            } else {
                "conflicts"
            })
        );
    }
    for count in ["null", "[0]", "{}"] {
        let (runner, calls) = scripted_runner(script(&[]), false);
        let run = execute(switch_flow(count), runner, None);
        assert_eq!(run.result.status, "failed", "{count}");
        assert!(
            run.record()
                .last_error
                .contains("switch key context.integration.conflict_count"),
            "{}",
            run.record().last_error
        );
        assert!(calls.lock().unwrap().is_empty());
    }
}

/// A fork with branches `a` and `b` joining at `join`; `synth` follows the
/// join. Every branch agent may block to the shared failure exit.
fn fork_flow(tolerate: bool) -> FlowDefinition {
    let lens = json!({"kind": "agent_task", "contracts": {"response": "decision_envelope",
            "writes_context": ["context.review.lens_findings"]},
        "routes": {"done": route("join"), "unfinished": route("a"), "blocked": route("failed")}});
    let mut b = lens.clone();
    b["routes"]["unfinished"] = route("b");
    parse_flow(json!({
        "start": {"kind": "start", "routes": {"next": route("fork")}},
        "fork": {"kind": "parallel", "config": {"kind": "parallel", "branches": ["a", "b"], "join": "join",
            "max_parallel": 2, "tolerate_branch_execution_errors": tolerate}},
        "a": lens,
        "b": b,
        "join": {"kind": "fan_in", "routes": {"next": route("synth")}},
        "synth": {"kind": "agent_task", "contracts": {"response": "decision_envelope", "reads_context": ["parallel.results"]},
            "routes": {"done": route("done"), "blocked": route("failed")}},
        "done": exit("completed", "success"),
        "failed": exit("blocked", "failure"),
    }))
}

fn finding(value: &str) -> Outcome {
    Outcome {
        context_updates: ContextMap::from([(
            "context.review.lens_findings".to_string(),
            json!(value),
        )]),
        notes: format!("findings {value}"),
        ..completed("done")
    }
}

fn fork_results(run: &Run) -> Vec<Value> {
    run.status_json("fork", 1, 0)["context_updates"]["parallel.results"]
        .as_array()
        .cloned()
        .expect("parallel.results")
}

#[test]
fn completed_branches_join_once_with_isolated_contexts() {
    let answers = script(&[
        ("a", vec![finding("from a")]),
        ("b", vec![finding("from b")]),
        ("synth", vec![completed("done")]),
    ]);
    let (runner, calls) = scripted_runner(answers, false);
    let run = execute(fork_flow(false), runner, None);
    assert_eq!(run.result.status, "completed");
    assert_eq!(count(&calls, "a"), 1);
    assert_eq!(count(&calls, "b"), 1);
    assert_eq!(count(&calls, "synth"), 1);
    // The join ran once in the parent and never inside a branch.
    assert_eq!(
        run.result.route_trace,
        ["start", "fork", "join", "synth", "done"]
    );
    let results = fork_results(&run);
    assert_eq!(results.len(), 2);
    for (index, (id, value)) in [("a", "from a"), ("b", "from b")].into_iter().enumerate() {
        assert_eq!(results[index]["id"], json!(id));
        assert_eq!(results[index]["index"], json!(index));
        assert_eq!(results[index]["status"], json!("completed"));
        assert_eq!(
            results[index]["context"]["context.review.lens_findings"],
            json!(value)
        );
        assert_eq!(results[index]["notes"], json!(format!("findings {value}")));
        assert_eq!(results[index]["decisions"][0]["target"], json!("join"));
    }
    // Branch context keys are never promoted into the parent.
    assert!(run
        .result
        .context
        .get("context.review.lens_findings")
        .is_none());
}

#[test]
fn strict_forks_fail_on_a_branch_execution_error_and_tolerant_forks_keep_it() {
    let broken = Outcome::error(FailureKind::Runtime, "provider crashed", Some(false));
    let answers = || {
        script(&[
            ("a", vec![finding("from a")]),
            ("b", vec![broken.clone()]),
            ("synth", vec![completed("done")]),
        ])
    };

    let (runner, calls) = scripted_runner(answers(), false);
    let run = execute(fork_flow(false), runner, None);
    assert_eq!(run.result.status, "failed");
    assert_eq!(
        run.record().last_error,
        "branch b (index 1) failed at b: provider crashed"
    );
    assert_eq!(count(&calls, "synth"), 0);
    assert!(!run.result.route_trace.contains(&"join".to_string()));

    let (runner, calls) = scripted_runner(answers(), false);
    let run = execute(fork_flow(true), runner, None);
    assert_eq!(run.result.status, "completed");
    assert_eq!(count(&calls, "synth"), 1);
    let results = fork_results(&run);
    assert_eq!(results[0]["status"], json!("completed"));
    assert_eq!(results[1]["status"], json!("error"));
    assert_eq!(results[1]["error"]["kind"], json!("runtime"));
    assert_eq!(results[1]["error"]["tolerable"], json!(true));
    assert_eq!(results[1]["error"]["reason"], json!("provider crashed"));
    assert_eq!(results[1]["error"]["node"], json!("b"));

    // Even with every branch failing, a tolerant fork runs the join once
    // with zero completed entries.
    let answers = script(&[
        (
            "a",
            vec![Outcome::error(
                FailureKind::Contract,
                "bad envelope",
                Some(false),
            )],
        ),
        ("b", vec![broken.clone()]),
        ("synth", vec![completed("blocked")]),
    ]);
    let (runner, calls) = scripted_runner(answers, false);
    let run = execute(fork_flow(true), runner, None);
    assert_eq!(run.result.status, "completed");
    assert_eq!(count(&calls, "synth"), 1);
    assert_eq!(run.record().outcome.as_deref(), Some("failure"));
    assert!(fork_results(&run)
        .iter()
        .all(|record| record["status"] == "error"));
}

#[test]
fn routing_errors_in_a_branch_are_fatal_even_when_tolerated() {
    for decision in ["approve", "unfinished"] {
        // `unfinished` loops `a` onto itself past its branch visit limit.
        let answers = script(&[
            ("a", vec![completed(decision)]),
            ("b", vec![finding("from b")]),
            ("synth", vec![completed("done")]),
        ]);
        let (runner, calls) = scripted_runner(answers, false);
        let mut flow = fork_flow(true);
        flow.nodes.get_mut("a").unwrap().runtime = Some(attractor_core::NodeRuntimeConfig {
            max_visits: Some(2),
            ..Default::default()
        });
        let run = execute(flow, runner, None);
        assert_eq!(run.result.status, "failed", "{decision}");
        let reason = run.record().last_error;
        let expected = if decision == "approve" {
            "no_matching_route"
        } else {
            "visit_limit_reached"
        };
        assert!(reason.contains(expected), "{reason}");
        assert_eq!(count(&calls, "synth"), 0);
        assert_eq!(fork_results(&run)[0]["error"]["kind"], json!("routing"));
        assert_eq!(fork_results(&run)[0]["error"]["tolerable"], json!(false));
    }
}

#[test]
fn a_blocked_branch_ends_the_owner_at_its_failure_exit() {
    for (tolerate, b_answer, expected_status) in [
        // Alone, or beside a tolerable error, blocked is the owner's result.
        (false, finding("from b"), "completed"),
        (
            true,
            Outcome::error(FailureKind::Runtime, "crash", Some(false)),
            "completed",
        ),
        // A fatal sibling error wins over the domain result.
        (true, completed("nonsense"), "failed"),
        // Both branches blocked: the lowest index is primary.
        (
            false,
            Outcome {
                notes: "b blocked".into(),
                ..completed("blocked")
            },
            "completed",
        ),
    ] {
        let answers = script(&[
            (
                "a",
                vec![Outcome {
                    notes: "a cannot review".into(),
                    ..completed("blocked")
                }],
            ),
            ("b", vec![b_answer.clone()]),
            ("synth", vec![completed("done")]),
        ]);
        // `a` and `b` answer only once both have started, so neither is
        // canceled before it runs, whichever settles first.
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut runner = RuntimeHandlerRunner::new();
        let (seen, started) = (calls.clone(), std::sync::atomic::AtomicUsize::new(0));
        runner.register_thread_safe_handler_fn(HANDLER_CODERGEN, move |runtime| {
            if runtime.node_id != "synth" {
                started.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                while started.load(std::sync::atomic::Ordering::SeqCst) < 2 {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
            }
            Ok(answer(&answers, &seen, &runtime))
        });
        let run = execute(fork_flow(tolerate), runner, None);
        assert_eq!(run.result.status, expected_status, "{b_answer:?}");
        assert_eq!(count(&calls, "synth"), 0);
        assert!(!run.result.route_trace.contains(&"join".to_string()));
        let results = fork_results(&run);
        assert_eq!(results[0]["status"], json!("terminal_result"));
        assert_eq!(results[0]["terminal"]["exit_id"], json!("failed"));
        assert_eq!(results[0]["terminal"]["node"], json!("a"));
        assert_eq!(results[0]["terminal"]["decision"], json!("blocked"));
        assert_eq!(results[0]["terminal"]["notes"], json!("a cannot review"));
        if expected_status == "completed" {
            let record = run.record();
            assert_eq!(record.outcome.as_deref(), Some("failure"));
            assert_eq!(record.outcome_reason_code.as_deref(), Some("blocked"));
            assert_eq!(
                record.outcome_reason_message.as_deref(),
                Some("branch a (index 0): a chose blocked: a cannot review")
            );
            assert_eq!(run.result.current_node, "failed");
            assert_eq!(run.result.route_trace, ["start", "fork", "failed"]);
        } else {
            assert!(run.record().last_error.contains("no_matching_route"));
        }
    }
}

#[test]
fn a_blocked_branch_cancels_and_settles_running_siblings() {
    // `b` keeps working until the fork cancels it; it is recorded as
    // canceled by its owner, not as an execution error.
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut runner = RuntimeHandlerRunner::new();
    let seen = calls.clone();
    runner.register_thread_safe_handler_fn(HANDLER_CODERGEN, move |runtime: HandlerRuntime| {
        seen.lock().unwrap().push(runtime.node_id.clone());
        match runtime.node_id.as_str() {
            "a" => {
                std::thread::sleep(std::time::Duration::from_millis(50));
                Ok(completed("blocked"))
            }
            _ => Ok(completed("unfinished")),
        }
    });
    let mut flow = fork_flow(false);
    flow.nodes.get_mut("b").unwrap().runtime = Some(attractor_core::NodeRuntimeConfig {
        max_visits: Some(100_000),
        ..Default::default()
    });
    let run = execute(flow, runner, None);
    assert_eq!(run.result.status, "completed");
    assert_eq!(run.record().outcome_reason_code.as_deref(), Some("blocked"));
    let results = fork_results(&run);
    assert_eq!(results[1]["status"], json!("canceled"));
    assert_eq!(results[1]["started"], json!(true));
    // The journal says the stopped branch was stopped, not that it failed.
    let branch = run
        .events("ParallelBranchCompleted")
        .into_iter()
        .find(|event| event["index"] == json!(1))
        .unwrap();
    assert_eq!(branch["status"], json!("canceled"));
    assert_eq!(branch["success"], json!(false));
    assert_eq!(
        run.events("ParallelCompleted")[0]["canceled_count"],
        json!(1)
    );
}

/// A branch's routing error saved before a crash, with the fork's own status
/// never written: resuming stays fatal, even in a tolerant fork, relaunches
/// nothing and never reaches the join.
#[test]
fn a_saved_routing_error_branch_is_fatal_on_resume() {
    let temp = tempfile::tempdir().unwrap();
    let store = RunStore::for_runs_dir(temp.path().join("runs"));
    let workdir = temp.path().join("work");
    std::fs::create_dir_all(&workdir).unwrap();
    let flow = fork_flow(true);
    let paths = attractor_runtime::prepare_fresh_run(
        &store,
        &run_record("run-contract", workdir.to_string_lossy()),
        &flow,
        None,
        None,
        &LaunchContext::empty(),
        &ContextMap::new(),
    )
    .unwrap();
    let branches = paths.logs_dir().join("fork/executions/1-0/branches");
    std::fs::create_dir_all(&branches).unwrap();
    std::fs::write(
        branches.join("0.json"),
        serde_json::to_vec(&json!({
            "id": "a", "index": 0, "status": "error", "started": true, "context": {},
            "error": {"node": "a", "kind": "routing", "tolerable": false,
                "reason": "no_matching_route: node \"a\" returned decision \"approve\"", "attempts": 1}
        }))
        .unwrap(),
    )
    .unwrap();
    let (runner, calls) = scripted_runner(
        script(&[
            ("b", vec![finding("from b")]),
            ("synth", vec![completed("done")]),
        ]),
        false,
    );
    let run = execute_in(temp, flow, runner, Some(ExecutionStart::Prepared { paths }));
    assert_eq!(run.result.status, "failed");
    assert!(
        run.record().last_error.contains("no_matching_route"),
        "{}",
        run.record().last_error
    );
    assert!(
        calls.lock().unwrap().is_empty(),
        "{:?}",
        calls.lock().unwrap()
    );
    assert_eq!(fork_results(&run)[0]["error"]["kind"], json!("routing"));
}

#[test]
fn a_resumed_fork_never_relaunches_settled_branches() {
    let temp = tempfile::tempdir().unwrap();
    let store = RunStore::for_runs_dir(temp.path().join("runs"));
    let workdir = temp.path().join("work");
    std::fs::create_dir_all(&workdir).unwrap();
    let flow = fork_flow(false);
    let paths = attractor_runtime::prepare_fresh_run(
        &store,
        &run_record("run-contract", workdir.to_string_lossy()),
        &flow,
        None,
        None,
        &LaunchContext::empty(),
        &ContextMap::new(),
    )
    .unwrap();
    // A terminal result persisted before the crash: the fork (stage 1,
    // attempt 0) finalizes it and launches nothing.
    let branches = paths.logs_dir().join("fork/executions/1-0/branches");
    std::fs::create_dir_all(&branches).unwrap();
    std::fs::write(
        branches.join("0.json"),
        serde_json::to_vec(&json!({
            "id": "a", "index": 0, "status": "terminal_result", "started": true, "context": {},
            "terminal": {"exit_id": "failed", "result": {"name": "blocked", "outcome": "failure"},
                "branch": "a", "branch_index": 0, "node": "a", "decision": "blocked", "notes": "saved"}
        }))
        .unwrap(),
    )
    .unwrap();
    let (runner, calls) = scripted_runner(script(&[]), false);
    let run = execute_in(temp, flow, runner, Some(ExecutionStart::Prepared { paths }));
    assert_eq!(run.result.status, "completed");
    assert!(
        calls.lock().unwrap().is_empty(),
        "{:?}",
        calls.lock().unwrap()
    );
    assert_eq!(run.record().outcome_reason_code.as_deref(), Some("blocked"));
    let results = fork_results(&run);
    assert_eq!(results[1]["status"], json!("canceled"));
    assert_eq!(results[1]["started"], json!(false));
    let _ = &run.workdir;
}

fn bundled_flow(name: &str) -> FlowDefinition {
    let bundled = Path::new(env!("CARGO_MANIFEST_DIR")).join("../spark-assets/assets");
    attractor_dsl::load_flow(&attractor_dsl::FlowRoots::new(bundled, None), name)
        .unwrap_or_else(|error| panic!("{name}: {error}"))
        .flow
}

#[test]
fn bundled_audit_sweep_runs_each_lens_once_and_joins_once() {
    let lenses = [
        "lens_correctness",
        "lens_minimality",
        "lens_safety",
        "lens_test_gaps",
    ];
    let mut entries = lenses
        .iter()
        .map(|lens| (*lens, vec![completed("done")]))
        .collect::<Vec<_>>();
    entries.extend([
        ("verify_findings", vec![completed("done")]),
        ("report", vec![completed("done")]),
    ]);
    let (runner, calls) = scripted_runner(script(&entries), false);
    let run = execute(
        bundled_flow("software-development/audit-codebase"),
        runner,
        None,
    );
    assert_eq!(run.result.status, "completed");
    assert_eq!(run.record().outcome.as_deref(), Some("success"));
    for lens in lenses {
        assert_eq!(count(&calls, lens), 1, "{lens}");
    }
    assert_eq!(count(&calls, "verify_findings"), 1);
    assert_eq!(
        run.result
            .route_trace
            .iter()
            .filter(|node| *node == "fan_in")
            .count(),
        1
    );

    // A lens that is blocked still settles at fan_in so sibling lenses finish
    // and verify_findings/report run with the blocker recorded as missing coverage.
    entries[1] = ("lens_minimality", vec![completed("blocked")]);
    let (runner, calls) = scripted_runner(script(&entries), false);
    let run = execute(
        bundled_flow("software-development/audit-codebase"),
        runner,
        None,
    );
    assert_eq!(run.result.status, "completed");
    assert_eq!(run.record().outcome.as_deref(), Some("success"));
    for lens in lenses {
        assert_eq!(count(&calls, lens), 1, "{lens}");
    }
    assert_eq!(count(&calls, "verify_findings"), 1);
    assert_eq!(count(&calls, "report"), 1);
}

#[test]
fn bundled_design_review_allows_three_rounds_then_fails_the_fourth() {
    let lenses = [
        "codebase_check",
        "critic",
        "naive_reader",
        "readiness",
        "zoom_out",
    ];
    let mut entries = lenses
        .iter()
        .map(|node| (*node, vec![completed("done")]))
        .collect::<Vec<_>>();
    entries.extend([
        ("prepare_drafts", vec![completed("done")]),
        ("explore", vec![completed("done")]),
        ("choose", vec![completed("done")]),
        ("draft", vec![completed("done")]),
        ("synthesize", vec![completed("done")]),
        ("resolve", vec![completed("rereview")]),
    ]);
    let entries_script = script(&entries);
    let (mut runner, calls) = scripted_runner(entries_script.clone(), true);
    let (map_script, map_calls) = (entries_script, calls.clone());
    runner.register_thread_safe_handler_fn(attractor_runtime::HANDLER_MAP, move |runtime| {
        Ok(answer(&map_script, &map_calls, &runtime))
    });
    let run = execute(
        bundled_flow("software-development/design-change"),
        runner,
        None,
    );
    assert_eq!(run.result.status, "failed");
    assert_eq!(count(&calls, "resolve"), 3);
    for lens in lenses {
        assert_eq!(count(&calls, lens), 3, "{lens}");
    }
    assert!(run.record().last_error.starts_with(
        r#"visit_limit_reached: node "resolve" decision "rereview" selects "review", which used 3 of its 3 visits"#
    ), "{}", run.record().last_error);
}

fn implement_change(entries: &[(&str, Vec<Outcome>)]) -> (Run, Arc<Mutex<Vec<String>>>) {
    let mut all = vec![
        ("normalize_task", vec![completed("done")]),
        ("prepare_workspace", vec![completed("done")]),
        ("validate", vec![completed("passed")]),
        ("diagnose_validation", vec![completed("done")]),
        ("cleanup_workspace", vec![completed("done")]),
        // The done exit's result summary is one synthetic agent call.
        (
            "result_summary",
            vec![Outcome {
                notes: "summary".to_string(),
                ..completed("")
            }],
        ),
    ];
    for (node, answers) in entries {
        all.retain(|(existing, _)| existing != node);
        all.push((node, answers.clone()));
    }
    let (runner, calls) = scripted_runner(script(&all), true);
    (
        execute(
            bundled_flow("software-development/implement-change"),
            runner,
            None,
        ),
        calls,
    )
}

#[test]
fn bundled_implement_change_reviews_every_pass_before_validating_and_committing() {
    let (run, calls) = implement_change(&[
        (
            "implement",
            vec![
                completed("unfinished"),
                completed("ready_for_review"),
                completed("ready_for_review"),
            ],
        ),
        ("evaluate", vec![completed("fix"), completed("ready")]),
    ]);
    assert_eq!(run.result.status, "completed");
    assert_eq!(run.record().outcome.as_deref(), Some("success"));
    assert_eq!(
        calls.lock().unwrap().clone(),
        [
            "normalize_task",
            "prepare_workspace",
            "implement",
            "implement",
            "evaluate",
            "implement",
            "evaluate",
            "validate",
            "cleanup_workspace",
            "result_summary",
        ]
    );

    // A fix at the exhausted implement budget fails; nothing validates.
    let (run, calls) = implement_change(&[
        ("implement", vec![completed("ready_for_review")]),
        ("evaluate", vec![completed("fix")]),
    ]);
    assert_eq!(run.result.status, "failed");
    assert!(
        run.record().last_error.starts_with("visit_limit_reached"),
        "{}",
        run.record().last_error
    );
    assert_eq!(count(&calls, "implement"), 10);
    assert_eq!(count(&calls, "validate"), 0);
    assert_eq!(count(&calls, "cleanup_workspace"), 0);

    // A failed validation wrapper (e.g. dirty worktree) never runs cleanup or reaches a success exit.
    let (run, calls) = implement_change(&[
        ("implement", vec![completed("ready_for_review")]),
        ("evaluate", vec![completed("ready")]),
        (
            "validate",
            vec![Outcome::error(
                FailureKind::Runtime,
                "worktree has uncommitted changes",
                Some(false),
            )],
        ),
    ]);
    assert_eq!(run.result.status, "failed");
    assert_eq!(run.record().last_error, "worktree has uncommitted changes");
    assert_eq!(count(&calls, "cleanup_workspace"), 0);
}

#[test]
fn bundled_parallel_review_cancel_ends_with_declared_failure() {
    let answers = script(&[
        ("plan", vec![completed("done")]),
        ("implement", vec![completed("done")]),
    ]);
    let (mut runner, calls) = scripted_runner(answers, false);
    let interviewer =
        attractor_runtime::QueueInterviewer::new([attractor_runtime::HumanAnswer::selected(
            "cancel",
        )]);
    let gate_runner = RuntimeHandlerRunner::with_interviewer(interviewer);
    // Keep the scripted agents, answer the gate from the queue.
    let _ = &mut runner;
    let mut runner = gate_runner;
    let (script_ref, calls_ref) = (
        script(&[
            ("plan", vec![completed("done")]),
            ("implement", vec![completed("done")]),
        ]),
        calls.clone(),
    );
    runner.register_thread_safe_handler_fn(HANDLER_CODERGEN, move |runtime| {
        Ok(answer(&script_ref, &calls_ref, &runtime))
    });
    let run = execute(bundled_flow("examples/parallel-review"), runner, None);
    assert_eq!(run.result.status, "completed");
    let record = run.record();
    assert_eq!(record.outcome.as_deref(), Some("failure"));
    assert_eq!(record.outcome_reason_code.as_deref(), Some("blocked"));
    assert_eq!(run.result.context["human.gate.selected"], json!("cancel"));
    assert_eq!(count(&calls, "branch_docs"), 0);
}

#[test]
fn human_gates_take_only_declared_choices() {
    let flow = parse_flow(json!({
        "start": {"kind": "start", "routes": {"next": route("gate")}},
        "gate": {"kind": "human_gate", "routes": {
            "approve": {"to": "done", "label": "Approve", "description": "Approved."},
            "stop": {"to": "failed", "label": "Stop Run", "description": "Stopped."}
        }},
        "done": exit("completed", "success"),
        "failed": exit("blocked", "failure"),
    }));
    for (answer, status, result) in [
        ("approve", "completed", Some("completed")),
        ("stop", "completed", Some("blocked")),
        // Labels, accelerators and undeclared answers are never decisions.
        ("Stop Run", "failed", None),
        ("S", "failed", None),
        ("maybe", "failed", None),
    ] {
        let runner =
            RuntimeHandlerRunner::with_interviewer(attractor_runtime::QueueInterviewer::new([
                attractor_runtime::HumanAnswer::selected(answer),
            ]));
        let run = execute(flow.clone(), runner, None);
        assert_eq!(run.result.status, status, "{answer}");
        assert_eq!(
            run.record().outcome_reason_code.as_deref(),
            result,
            "{answer}"
        );
    }
}

fn write_flow(root: &Path, name: &str, files: &[(&str, &str)]) {
    let dir = root.join("flows").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    for (file, text) in files {
        std::fs::write(dir.join(file), text).unwrap();
    }
}

const FLOW_MD: &str = "---\ntype: Flow\nid: tiny\nschema_version: '2'\n---\n";
const START_MD: &str =
    "---\ntype: start\nroutes:\n  next:\n    to: done\n    description: Enter.\n---\n";
const DONE_MD: &str =
    "---\ntype: exit\nconfig:\n  result:\n    name: completed\n    outcome: success\n---\n";

#[test]
fn markdown_flows_reject_duplicate_decisions_and_old_versions_by_path() {
    let temp = tempfile::tempdir().unwrap();
    let duplicate = "---\ntype: start\nroutes:\n  next:\n    to: done\n    description: Enter.\n  next:\n    to: done\n    description: Again.\n---\n";
    write_flow(
        temp.path(),
        "dup",
        &[
            ("flow.md", FLOW_MD),
            ("start.md", duplicate),
            ("done.md", DONE_MD),
        ],
    );
    let error = attractor_dsl::read_flow_dir(&temp.path().join("flows/dup")).unwrap_err();
    assert!(error.detail().contains("start.md"), "{}", error.detail());
    assert!(
        error.detail().contains("duplicate entry with key \"next\""),
        "{}",
        error.detail()
    );

    for header in [
        "---\ntype: Flow\nid: tiny\nschema_version: '1'\n---\n",
        "---\ntype: Flow\nid: tiny\n---\n",
    ] {
        write_flow(
            temp.path(),
            "old",
            &[
                ("flow.md", header),
                ("start.md", START_MD),
                ("done.md", DONE_MD),
            ],
        );
        let dir = temp.path().join("flows/old");
        let error = attractor_dsl::read_flow_dir(&dir).unwrap_err();
        assert!(
            error.detail().contains(&dir.display().to_string()),
            "{}",
            error.detail()
        );
        assert!(
            error.detail().contains("schema_version must be '2'"),
            "{}",
            error.detail()
        );
    }

    // Legacy route lists are not schema 2.
    let legacy = "---\ntype: start\nroutes:\n- to: done\n---\n";
    write_flow(
        temp.path(),
        "legacy",
        &[
            ("flow.md", FLOW_MD),
            ("start.md", legacy),
            ("done.md", DONE_MD),
        ],
    );
    assert!(attractor_dsl::read_flow_dir(&temp.path().join("flows/legacy")).is_err());

    // A valid flow round-trips through the writer unchanged.
    write_flow(
        temp.path(),
        "tiny",
        &[
            ("flow.md", FLOW_MD),
            ("start.md", START_MD),
            ("done.md", DONE_MD),
        ],
    );
    let flow = attractor_dsl::read_flow_dir(&temp.path().join("flows/tiny")).unwrap();
    let rendered = attractor_dsl::render_flow_files(&flow).unwrap();
    assert_eq!(attractor_dsl::assemble_flow_files(&rendered).unwrap(), flow);
}

#[test]
fn gates_offer_answers_in_authored_order_and_json_saves_keep_it() {
    struct Asked(Arc<Mutex<Vec<String>>>);
    impl attractor_runtime::Interviewer for Asked {
        fn ask(
            &mut self,
            question: attractor_runtime::HumanQuestion,
        ) -> attractor_runtime::HumanAnswer {
            *self.0.lock().unwrap() = question.options.into_iter().map(|o| o.value).collect();
            attractor_runtime::HumanAnswer::selected("hold")
        }
    }
    let temp = tempfile::tempdir().unwrap();
    let start = "---\ntype: start\nroutes:\n  next:\n    to: gate\n    description: Enter.\n---\n";
    let gate = "---\ntype: human_gate\nroutes:\n  ship_it:\n    to: done\n    description: Ship.\n  hold:\n    to: held\n    description: Hold.\n---\n\nShip?\n";
    let held = "---\ntype: exit\nconfig:\n  result:\n    name: held\n    outcome: failure\n---\n";
    write_flow(
        temp.path(),
        "ship",
        &[
            ("flow.md", FLOW_MD),
            ("start.md", start),
            ("gate.md", gate),
            ("done.md", DONE_MD),
            ("held.md", held),
        ],
    );
    let dir = temp.path().join("flows/ship");
    let flow = attractor_dsl::read_flow_dir(&dir).unwrap();

    // A run executes its flow snapshot.
    let snapshot: FlowDefinition = serde_json::from_str(&flow.to_canonical_json_string()).unwrap();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let run = execute(
        snapshot,
        RuntimeHandlerRunner::with_interviewer(Asked(asked.clone())),
        None,
    );
    assert_eq!(run.result.context["human.gate.selected"], json!("hold"));
    assert_eq!(*asked.lock().unwrap(), ["ship_it", "hold"]);

    // A JSON save listing the routes in another order neither rewrites the
    // untouched file nor reorders an edited one.
    let mut saved = flow.clone();
    let gate_node = saved.nodes.get_mut("gate").unwrap();
    gate_node.routes.sort_keys();
    let written = attractor_dsl::write_flow_dir(&dir, &saved).unwrap();
    assert!(!written.contains(&"gate.md".to_string()), "{written:?}");
    assert_eq!(std::fs::read_to_string(dir.join("gate.md")).unwrap(), gate);
    let gate_node = saved.nodes.get_mut("gate").unwrap();
    gate_node.config = Some(attractor_core::NodeConfig::HumanGate {
        prompt: "Ship now?".to_string(),
    });
    attractor_dsl::write_flow_dir(&dir, &saved).unwrap();
    let reloaded = attractor_dsl::read_flow_dir(&dir).unwrap();
    assert_eq!(
        reloaded.nodes["gate"].routes.keys().collect::<Vec<_>>(),
        ["ship_it", "hold"]
    );
}

#[test]
fn an_invalid_project_override_is_rejected_without_falling_back_to_bundled() {
    let temp = tempfile::tempdir().unwrap();
    let bundled = temp.path().join("bundled");
    write_flow(
        &bundled,
        "tiny",
        &[
            ("flow.md", FLOW_MD),
            ("start.md", START_MD),
            ("done.md", DONE_MD),
        ],
    );
    let project = temp.path().join("project");
    let definitions = spark_common::project::definitions_dir(&project);
    let old_start = "---\ntype: start\nroutes:\n- to: done\n---\n";
    write_flow(
        &definitions,
        "tiny",
        &[
            (
                "flow.md",
                "---\ntype: Flow\nid: tiny\nschema_version: '1'\n---\n",
            ),
            ("start.md", old_start),
            ("done.md", DONE_MD),
        ],
    );
    let roots = attractor_dsl::FlowRoots::new(&bundled, Some(&project));
    let error = attractor_dsl::load_flow(&roots, "tiny").unwrap_err();
    assert!(
        error
            .detail()
            .contains(&definitions.join("flows/tiny").display().to_string()),
        "{}",
        error.detail()
    );
    assert!(
        attractor_dsl::load_flow(&attractor_dsl::FlowRoots::new(&bundled, None), "tiny").is_ok()
    );
}

#[test]
fn subflow_results_must_match_the_effective_child_exactly() {
    let temp = tempfile::tempdir().unwrap();
    let bundled = temp.path().join("bundled");
    let failed =
        "---\ntype: exit\nconfig:\n  result:\n    name: blocked\n    outcome: failure\n---\n";
    let child_start =
        "---\ntype: start\nroutes:\n  next:\n    to: work\n    description: Enter.\n---\n";
    let work = "---\ntype: agent_task\ncontracts:\n  response: decision_envelope\nroutes:\n  done:\n    to: done\n    description: Done.\n  blocked:\n    to: failed\n    description: Blocked.\n---\n\nWork.\n";
    write_flow(
        &bundled,
        "team/child",
        &[
            ("flow.md", FLOW_MD),
            ("start.md", child_start),
            ("work.md", work),
            ("done.md", DONE_MD),
            ("failed.md", failed),
        ],
    );
    let parent = |results: &str, flow_ref: &str| {
        format!(
            "---\ntype: subflow\nconfig:\n  flow_ref: {flow_ref}\n  results:\n{results}routes:\n  child_completed:\n    to: done\n    description: Completed.\n  child_blocked:\n    to: failed\n    description: Blocked.\n---\n"
        )
    };
    let parent_start =
        "---\ntype: start\nroutes:\n  next:\n    to: manager\n    description: Enter.\n---\n";
    let roots = attractor_dsl::FlowRoots::new(&bundled, None);
    for (results, flow_ref, expected) in [
        (
            "    completed: child_completed\n    blocked: child_blocked\n",
            "child",
            None,
        ),
        (
            "    completed: child_completed\n    gone: child_blocked\n",
            "child",
            Some("does not map child result 'blocked'"),
        ),
        (
            "    completed: child_completed\n    blocked: child_blocked\n",
            "missing",
            Some("Flow not found"),
        ),
        (
            "    completed: child_completed\n    blocked: child_blocked\n",
            "parent",
            Some("recursive reference"),
        ),
    ] {
        write_flow(
            &bundled,
            "team/parent",
            &[
                ("flow.md", FLOW_MD),
                ("start.md", parent_start),
                ("manager.md", &parent(results, flow_ref)),
                ("done.md", DONE_MD),
                ("failed.md", failed),
            ],
        );
        match (attractor_dsl::load_flow(&roots, "team/parent"), expected) {
            (Ok(_), None) => {}
            (Err(error), Some(text)) => {
                assert!(error.detail().contains(text), "{}", error.detail())
            }
            (result, expected) => panic!("{expected:?}: {:?}", result.map(|_| ())),
        }
    }
}

#[test]
fn external_cancellation_of_a_fork_aborts_the_run_without_a_join() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut runner = RuntimeHandlerRunner::new();
    let seen = calls.clone();
    runner.register_thread_safe_handler_fn(HANDLER_CODERGEN, move |runtime: HandlerRuntime| {
        seen.lock().unwrap().push(runtime.node_id.clone());
        if runtime.node_id == "a" {
            let paths = runtime.run_paths.clone().expect("run paths");
            let mut record = attractor_runtime::read_run_record(&paths).unwrap().unwrap();
            attractor_runtime::mark_record_cancel_requested(&mut record);
            attractor_runtime::write_run_record(&paths, &record).unwrap();
            return Ok(completed("done"));
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
        Ok(completed("unfinished"))
    });
    let mut flow = fork_flow(false);
    flow.nodes.get_mut("b").unwrap().runtime = Some(attractor_core::NodeRuntimeConfig {
        max_visits: Some(100_000),
        ..Default::default()
    });
    let temp = tempfile::tempdir().unwrap();
    let store = RunStore::for_runs_dir(temp.path().join("runs"));
    let control_store = store.clone();
    let result = PipelineExecutor::with_control(runner, move || {
        let paths = control_store.find_run_root("run-contract").ok().flatten()?;
        let record = control_store.read_run_record(&paths).ok().flatten()?;
        (record.status == "cancel_requested")
            .then_some(attractor_runtime::ExecutionControlAction::Cancel)
    })
    .execute(ExecuteRunRequest {
        store: store.clone(),
        record: run_record("run-contract", temp.path().to_string_lossy()),
        flow,
        flow_definition_json: None,
        launch_context: LaunchContext::empty(),
        runtime_context: ContextMap::new(),
        max_steps: None,
        start: Default::default(),
    })
    .unwrap();
    assert_eq!(result.status, "canceled");
    assert_eq!(count(&calls, "synth"), 0);
    assert!(!result.route_trace.contains(&"join".to_string()));
}

#[test]
fn branches_retry_execution_errors_like_the_root() {
    let answers = script(&[
        (
            "a",
            vec![
                Outcome::error(FailureKind::Runtime, "transport reset", Some(true)),
                finding("from a"),
            ],
        ),
        (
            "b",
            vec![Outcome::error(
                FailureKind::Runtime,
                "provider down",
                Some(true),
            )],
        ),
        ("synth", vec![completed("done")]),
    ]);
    let (runner, calls) = scripted_runner(answers, false);
    let run = execute(fork_flow(true), runner, None);
    assert_eq!(run.result.status, "completed");
    // One retry each, as at the root; `b` stays an error after it.
    assert_eq!(count(&calls, "a"), 2);
    assert_eq!(count(&calls, "b"), 2);
    let results = fork_results(&run);
    assert_eq!(results[0]["status"], json!("completed"));
    assert_eq!(results[1]["status"], json!("error"));
    assert_eq!(results[1]["error"]["attempts"], json!(2));
}

/// `b` returns only after `a` blocked and the fork raised cancellation, so
/// its error lands while the cancellation flag is set. `a` blocks only once
/// `b` has started, so the fork cannot cancel `b` before it runs.
fn after_cancellation(error: Outcome) -> RuntimeHandlerRunner {
    let b_started = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut runner = RuntimeHandlerRunner::new();
    runner.register_thread_safe_handler_fn(HANDLER_CODERGEN, move |runtime: HandlerRuntime| {
        if runtime.node_id == "a" {
            while !b_started.load(std::sync::atomic::Ordering::SeqCst) {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            return Ok(Outcome {
                notes: "a cannot review".into(),
                ..completed("blocked")
            });
        }
        b_started.store(true, std::sync::atomic::Ordering::SeqCst);
        let cancel = runtime.cancel.clone().expect("branch cancellation flag");
        while !cancel.load(std::sync::atomic::Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        Ok(error.clone())
    });
    runner
}

#[test]
fn an_independent_fatal_sibling_error_after_blocked_fails_the_owner() {
    for tolerate in [false, true] {
        for (error, kind) in [
            (
                Outcome::error(FailureKind::Routing, "child result unmapped", Some(false)),
                "routing",
            ),
            (
                Outcome::error(FailureKind::Contract, "bad envelope", Some(false)),
                "contract",
            ),
            // A runtime failure the cancellation did not cause is the
            // branch's own error, not a cancellation.
            (
                Outcome::error(FailureKind::Runtime, "provider crashed", Some(false)),
                "runtime",
            ),
        ] {
            let run = execute(fork_flow(tolerate), after_cancellation(error.clone()), None);
            let results = fork_results(&run);
            assert_eq!(results[0]["status"], json!("terminal_result"));
            // The sibling's own error keeps its kind and reason.
            assert_eq!(results[1]["status"], json!("error"), "{tolerate} {kind}");
            assert_eq!(results[1]["error"]["kind"], json!(kind));
            assert_eq!(results[1]["error"]["reason"], json!(error.failure_reason));
            let fatal = kind == "routing" || !tolerate;
            if fatal {
                assert_eq!(run.result.status, "failed", "{tolerate} {kind}");
                assert_eq!(
                    run.record().last_error,
                    format!("branch b (index 1) failed at b: {}", error.failure_reason)
                );
            } else {
                // A tolerated error does not override the failure exit.
                assert_eq!(run.result.status, "completed", "{tolerate} {kind}");
                assert_eq!(run.record().outcome_reason_code.as_deref(), Some("blocked"));
            }
        }
    }
}

const INTERRUPT_CHILD_ENV: &str = "SPARK_BRANCH_INTERRUPT_CHILD_DIR";
const INTERRUPT_PAUSE_ENV: &str = "SPARK_BRANCH_INTERRUPT_PAUSE";

fn flow_pauses(flow: &FlowDefinition) -> bool {
    flow.nodes["t1"]
        .runtime
        .as_ref()
        .is_some_and(|runtime| runtime.recovery_policy == attractor_core::RecoveryPolicy::Pause)
}

/// `t1` (a side-effecting tool) then `a2` in branch one; `b` in branch two.
fn interrupted_fork_flow(log: &Path, tool_tail: &str, pause: bool) -> FlowDefinition {
    let mut flow = parse_flow(json!({
        "start": {"kind": "start", "routes": {"next": route("fork")}},
        "fork": {"kind": "parallel", "config": {"kind": "parallel", "branches": ["t1", "b"], "join": "join"}},
        "t1": {"kind": "tool", "config": {"kind": "tool",
            "command": format!("echo ran >> '{}'{tool_tail}", log.display()), "exit_codes": {"0": "done"}},
            "routes": {"done": route("a2")}},
        "a2": agent(json!({"done": route("join")})),
        "b": agent(json!({"done": route("join")})),
        "join": {"kind": "fan_in", "routes": {"next": route("synth")}},
        "synth": agent(json!({"done": route("done")})),
        "done": exit("completed", "success"),
    }));
    if pause {
        flow.nodes.get_mut("t1").unwrap().runtime = Some(attractor_core::NodeRuntimeConfig {
            recovery_policy: attractor_core::RecoveryPolicy::Pause,
            ..Default::default()
        });
    }
    flow
}

/// Runs `flow` in `dir` until the process dies inside it.
fn run_until_interrupted(dir: &Path, flow: &FlowDefinition, test: &str) {
    if let Ok(child_dir) = std::env::var(INTERRUPT_CHILD_ENV) {
        let child_dir = PathBuf::from(child_dir);
        let mut runner = RuntimeHandlerRunner::new();
        runner.register_thread_safe_handler_fn(HANDLER_CODERGEN, |runtime: HandlerRuntime| {
            if runtime.node_id == "a2" {
                // The process dies after t1 was accepted, before a2 finishes.
                std::process::exit(7);
            }
            if runtime.node_id == "b" {
                std::thread::sleep(std::time::Duration::from_secs(30));
            }
            Ok(completed("done"))
        });
        let store = RunStore::for_runs_dir(child_dir.join("runs"));
        let _ = PipelineExecutor::new(runner).execute(ExecuteRunRequest {
            store,
            record: run_record("run-contract", child_dir.to_string_lossy()),
            flow: flow.clone(),
            flow_definition_json: None,
            launch_context: LaunchContext::empty(),
            runtime_context: ContextMap::new(),
            max_steps: None,
            start: Default::default(),
        });
        panic!("the child run should have been interrupted");
    }
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &format!("routing_model_contracts::{test}"),
            "--nocapture",
        ])
        .env(INTERRUPT_CHILD_ENV, dir)
        .env(INTERRUPT_PAUSE_ENV, flow_pauses(flow).to_string())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(!status.success(), "the child must die mid-run");
}

fn resume(
    dir: &Path,
    flow: FlowDefinition,
    runner: RuntimeHandlerRunner,
) -> PipelineExecutionResult {
    let store = RunStore::for_runs_dir(dir.join("runs"));
    let bundle = store.read_run_bundle("run-contract").unwrap().unwrap();
    let checkpoint = bundle.checkpoint.unwrap();
    assert_eq!(checkpoint.current_node, "fork");
    PipelineExecutor::new(runner)
        .execute(ExecuteRunRequest {
            store,
            record: bundle.record.unwrap(),
            flow,
            flow_definition_json: None,
            launch_context: LaunchContext::empty(),
            runtime_context: ContextMap::new(),
            max_steps: None,
            start: ExecutionStart::Resume {
                paths: bundle.paths,
                checkpoint,
            },
        })
        .unwrap()
}

#[test]
fn a_resumed_branch_never_reruns_an_accepted_side_effect() {
    let temp = tempfile::tempdir().unwrap();
    let dir = std::env::var(INTERRUPT_CHILD_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(|_| temp.path().to_path_buf());
    let log = dir.join("side-effect.log");
    let flow = interrupted_fork_flow(&log, "", false);
    run_until_interrupted(
        &dir,
        &flow,
        "a_resumed_branch_never_reruns_an_accepted_side_effect",
    );
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "ran\n");

    let answers = script(&[
        ("a2", vec![completed("done")]),
        ("b", vec![completed("done")]),
        ("synth", vec![completed("done")]),
    ]);
    let (runner, calls) = scripted_runner(answers, false);
    let result = resume(&dir, flow, runner);
    assert_eq!(result.status, "completed");
    // t1 ran once in total; the branch continued at a2 with t1's transition.
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "ran\n");
    assert_eq!(count(&calls, "a2"), 1);
    let store = RunStore::for_runs_dir(dir.join("runs"));
    let paths = store.find_run_root("run-contract").unwrap().unwrap();
    let root = store.node_execution_root(&paths, "fork", 1, 0).unwrap();
    let status: Value =
        serde_json::from_str(&std::fs::read_to_string(root.join("status.json")).unwrap()).unwrap();
    let branch = &status["context_updates"]["parallel.results"][0];
    assert_eq!(branch["status"], json!("completed"));
    assert_eq!(branch["route_trace"], json!(["t1", "a2", "join"]));
    // The visit counts were restored, not reset.
    assert_eq!(branch["visits"]["t1"], json!(1));
    assert_eq!(branch["visits"]["a2"], json!(1));
    // t1's finished invocation is not named again; a2's interrupted one keeps its number.
    assert_eq!(branch_node_identities(&store, "Started", "t1"), [(1, 0)]);
    assert_eq!(branch_node_identities(&store, "Completed", "t1"), [(1, 0)]);
    assert_eq!(
        branch_node_identities(&store, "Started", "a2"),
        [(1, 1), (1, 1)]
    );
    assert_eq!(branch_node_identities(&store, "Completed", "a2"), [(1, 1)]);
}

/// The stage and attempt `node`'s `ParallelBranchNode{event}` events name, in journal order.
fn branch_node_identities(store: &RunStore, event: &str, node: &str) -> Vec<(u64, u64)> {
    let paths = store.find_run_root("run-contract").unwrap().unwrap();
    store
        .read_raw_events(&paths)
        .unwrap()
        .into_iter()
        .filter(|raw| {
            raw.event_type == format!("ParallelBranchNode{event}")
                && raw.payload["branch_node_id"] == json!(node)
        })
        .map(|raw| {
            (
                raw.payload["stage_index"].as_u64().unwrap(),
                raw.payload["attempt"].as_u64().unwrap(),
            )
        })
        .collect()
}

/// A fresh run of `fork_flow`, prepared with `a`'s saved progress so it resumes there.
fn prepare_saved_progress(temp: &tempfile::TempDir, progress: Value) -> RunRootPaths {
    let store = RunStore::for_runs_dir(temp.path().join("runs"));
    let workdir = temp.path().join("work");
    std::fs::create_dir_all(&workdir).unwrap();
    let paths = attractor_runtime::prepare_fresh_run(
        &store,
        &run_record("run-contract", workdir.to_string_lossy()),
        &fork_flow(false),
        None,
        None,
        &LaunchContext::empty(),
        &ContextMap::new(),
    )
    .unwrap();
    let branches = paths.logs_dir().join("fork/executions/1-0/branches");
    std::fs::create_dir_all(&branches).unwrap();
    std::fs::write(
        branches.join("0.progress.json"),
        serde_json::to_vec(&progress).unwrap(),
    )
    .unwrap();
    paths
}

/// `a`, accepted with `unfinished` before its transition ran; the transition loops back to `a`.
fn accepted_progress(invocations: u64) -> Value {
    json!({
        "context": {}, "current": "a", "visits": {"a": 1}, "retries": {}, "trace": ["a"],
        "decisions": [], "steps": 0, "invocations": invocations, "last": null, "started": "a",
        "accepted": serde_json::to_value(completed("unfinished")).unwrap(),
    })
}

#[test]
fn replaying_an_accepted_result_names_the_invocation_that_produced_it() {
    let temp = tempfile::tempdir().unwrap();
    let paths = prepare_saved_progress(&temp, accepted_progress(3));
    let attempts = Arc::new(Mutex::new(Vec::new()));
    let recorded = attempts.clone();
    let answers = script(&[
        ("a", vec![finding("from a")]),
        ("b", vec![finding("from b")]),
        ("synth", vec![completed("done")]),
    ]);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut runner = RuntimeHandlerRunner::new();
    let handled = calls.clone();
    runner.register_thread_safe_handler_fn(HANDLER_CODERGEN, move |runtime: HandlerRuntime| {
        if runtime.node_id == "a" {
            recorded.lock().unwrap().push(runtime.attempt);
        }
        Ok(answer(&answers, &handled, &runtime))
    });
    let run = execute_in(
        temp,
        fork_flow(false),
        runner,
        Some(ExecutionStart::Prepared { paths }),
    );
    assert_eq!(
        run.result.status,
        "completed",
        "{}",
        run.record().last_error
    );
    // The replay names invocation 2, which already finished; the next one ran as 3.
    assert_eq!(
        branch_node_identities(&run.store, "Started", "a"),
        [(1, 2), (1, 3)]
    );
    assert_eq!(
        branch_node_identities(&run.store, "Completed", "a"),
        [(1, 2), (1, 3)]
    );
    assert_eq!(attempts.lock().unwrap().clone(), [3]);
}

#[test]
fn accepted_progress_counting_no_invocation_is_the_branchs_runtime_error() {
    let temp = tempfile::tempdir().unwrap();
    let paths = prepare_saved_progress(&temp, accepted_progress(0));
    let (runner, calls) = scripted_runner(
        script(&[
            ("a", vec![finding("from a")]),
            ("b", vec![finding("from b")]),
        ]),
        false,
    );
    let run = execute_in(
        temp,
        fork_flow(false),
        runner,
        Some(ExecutionStart::Prepared { paths }),
    );
    assert_eq!(run.result.status, "failed");
    assert_eq!(count(&calls, "a"), 0);
    let error = &fork_results(&run)[0]["error"];
    assert_eq!(error["kind"], json!("runtime"));
    assert_eq!(error["node"], json!("a"));
    assert!(error["reason"]
        .as_str()
        .unwrap()
        .contains("no finished invocation"));
    assert_eq!(branch_node_identities(&run.store, "Started", "a"), []);
    assert_eq!(branch_node_identities(&run.store, "Completed", "a"), []);
}

/// Each branch node event names the execution request that ran: its stage and
/// attempt, across a branch's retries and a retried fork's attempts.
#[test]
fn branch_node_events_name_the_invocation_they_report() {
    let temp = tempfile::tempdir().unwrap();
    let store = RunStore::for_runs_dir(temp.path().join("runs"));
    let workdir = temp.path().join("work");
    std::fs::create_dir_all(&workdir).unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = requests.clone();
    let answers = script(&[
        (
            "a",
            vec![
                Outcome::error(FailureKind::Runtime, "provider down", Some(true)),
                finding("from a"),
            ],
        ),
        ("b", vec![finding("from b")]),
        ("synth", vec![completed("done")]),
    ]);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut runner = RuntimeHandlerRunner::new();
    let handled = calls.clone();
    runner.register_thread_safe_handler_fn(HANDLER_CODERGEN, move |runtime: HandlerRuntime| {
        recorded.lock().unwrap().push((
            runtime.node_id.clone(),
            runtime.stage_index,
            runtime.attempt,
        ));
        Ok(answer(&answers, &handled, &runtime))
    });
    // The fork's own attempt, as an explicit retry leaves it.
    let bases = ContextMap::from([(
        attractor_runtime::retry::EXECUTION_BASES_KEY.to_string(),
        json!({"fork": 2}),
    )]);
    let mut record = run_record("run-contract", workdir.to_string_lossy());
    record.model = "test-model".to_string();
    let result = PipelineExecutor::new(runner)
        .execute(ExecuteRunRequest {
            store: store.clone(),
            record,
            flow: fork_flow(false),
            flow_definition_json: None,
            launch_context: LaunchContext::empty(),
            runtime_context: bases,
            max_steps: None,
            start: Default::default(),
        })
        .unwrap();
    assert_eq!(result.status, "completed");
    let started = |node: &str| branch_node_identities(&store, "Started", node);
    assert_eq!(started("a"), [(1, 2_000_000), (1, 2_000_001)]);
    assert_eq!(
        branch_node_identities(&store, "Completed", "a"),
        started("a")
    );
    assert_eq!(started("b"), [(1, 2_000_000)]);
    assert_eq!(
        branch_node_identities(&store, "Completed", "b"),
        started("b")
    );
    let requests = requests.lock().unwrap().clone();
    for node in ["a", "b"] {
        let executed = requests
            .iter()
            .filter(|request| request.0 == node)
            .map(|request| (request.1, request.2))
            .collect::<Vec<_>>();
        assert_eq!(executed, started(node), "{node}");
    }
}

#[test]
fn an_interrupted_pause_node_in_a_branch_requires_a_recovery_decision() {
    let temp = tempfile::tempdir().unwrap();
    let dir = std::env::var(INTERRUPT_CHILD_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(|_| temp.path().to_path_buf());
    let log = dir.join("side-effect.log");
    // The tool kills its own runner while it runs. A child process runs the
    // variant its parent names.
    let variants = match std::env::var(INTERRUPT_PAUSE_ENV) {
        Ok(pause) => vec![pause == "true"],
        Err(_) => vec![true, false],
    };
    for pause in variants {
        let flow = interrupted_fork_flow(&log, "; kill -9 $PPID; sleep 5", pause);
        if std::env::var(INTERRUPT_CHILD_ENV).is_err() {
            let _ = std::fs::remove_dir_all(dir.join("runs"));
        }
        run_until_interrupted(
            &dir,
            &flow,
            "an_interrupted_pause_node_in_a_branch_requires_a_recovery_decision",
        );
        let store = RunStore::for_runs_dir(dir.join("runs"));
        let paths = store.find_run_root("run-contract").unwrap().unwrap();
        let pending =
            attractor_runtime::fork_branch_requiring_recovery_decision(&paths, &flow, "fork", 1, 0);
        assert_eq!(pending.as_deref(), pause.then_some("t1"), "pause={pause}");
    }
}

/// Branches `t1` and `t2` are tools running `commands`; both join.
fn tool_fork_flow(first: &str, second: &str) -> FlowDefinition {
    let tool = |command: &str| {
        json!({"kind": "tool", "config": {"kind": "tool", "command": command, "exit_codes": {"0": "done"}},
            "routes": {"done": route("join")}})
    };
    parse_flow(json!({
        "start": {"kind": "start", "routes": {"next": route("fork")}},
        "fork": {"kind": "parallel", "config": {"kind": "parallel", "branches": ["t1", "t2"], "join": "join"}},
        "t1": tool(first),
        "t2": tool(second),
        "join": {"kind": "fan_in", "routes": {"next": route("synth")}},
        "synth": agent(json!({"done": route("done")})),
        "done": exit("completed", "success"),
    }))
}

#[test]
fn branch_tools_drain_output_beyond_pipe_capacity_without_a_timeout() {
    let chatty =
        "head -c 1048576 /dev/zero | tr '\\000' a; head -c 1048576 /dev/zero | tr '\\000' b >&2";
    let (runner, calls) = scripted_runner(script(&[("synth", vec![completed("done")])]), false);
    let run = execute(tool_fork_flow(chatty, chatty), runner, None);
    assert_eq!(
        run.result.status,
        "completed",
        "{}",
        run.record().last_error
    );
    assert_eq!(count(&calls, "synth"), 1);
    assert!(fork_results(&run)
        .iter()
        .all(|record| record["status"] == "completed"));
}

#[test]
fn external_cancellation_stops_branch_tools_that_never_return_on_their_own() {
    let temp = tempfile::tempdir().unwrap();
    let store = RunStore::for_runs_dir(temp.path().join("runs"));
    let canceler = store.clone();
    // Cancel once both branches are inside their tools.
    std::thread::spawn(move || {
        let paths = loop {
            if let Some(paths) = canceler.find_run_root("run-contract").ok().flatten() {
                let branches = paths.logs_dir().join("fork/executions/1-0/branches");
                if (0..2).all(|index| branches.join(format!("{index}.progress.json")).exists()) {
                    break paths;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        std::thread::sleep(std::time::Duration::from_millis(200));
        let mut record = attractor_runtime::read_run_record(&paths).unwrap().unwrap();
        attractor_runtime::mark_record_cancel_requested(&mut record);
        attractor_runtime::write_run_record(&paths, &record).unwrap();
    });
    let control_store = store.clone();
    let (runner, calls) = scripted_runner(script(&[("synth", vec![completed("done")])]), false);
    let started = std::time::Instant::now();
    let result = PipelineExecutor::with_control(runner, move || {
        let paths = control_store.find_run_root("run-contract").ok().flatten()?;
        let record = control_store.read_run_record(&paths).ok().flatten()?;
        (record.status == "cancel_requested")
            .then_some(attractor_runtime::ExecutionControlAction::Cancel)
    })
    .execute(ExecuteRunRequest {
        store: store.clone(),
        record: run_record("run-contract", temp.path().to_string_lossy()),
        flow: tool_fork_flow("sleep 60", "sleep 60"),
        flow_definition_json: None,
        launch_context: LaunchContext::empty(),
        runtime_context: ContextMap::new(),
        max_steps: None,
        start: Default::default(),
    })
    .unwrap();
    assert_eq!(result.status, "canceled");
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
    assert_eq!(count(&calls, "synth"), 0);
    let paths = store.find_run_root("run-contract").unwrap().unwrap();
    let branches = paths.logs_dir().join("fork/executions/1-0/branches");
    for index in 0..2 {
        let record: Value = serde_json::from_str(
            &std::fs::read_to_string(branches.join(format!("{index}.json"))).unwrap(),
        )
        .unwrap();
        assert_eq!(record["status"], json!("canceled"), "{record}");
        assert_eq!(
            record["interruption"],
            json!("tool command stopped by cancellation")
        );
    }
}

#[test]
fn a_tool_interrupted_by_its_fork_is_canceled_not_failed() {
    // t1 blocks immediately; t2's running tool is stopped by the fork's
    // cancellation and recorded as canceled with that evidence.
    let mut flow = tool_fork_flow("true", "sleep 60");
    flow.nodes.get_mut("t1").unwrap().routes =
        serde_json::from_value(json!({"done": route("failed")})).unwrap();
    flow.nodes.insert(
        "failed".to_string(),
        serde_json::from_value(exit("blocked", "failure")).unwrap(),
    );
    let (runner, _calls) = scripted_runner(script(&[]), false);
    let run = execute(flow, runner, None);
    assert_eq!(run.result.status, "completed");
    assert_eq!(run.record().outcome_reason_code.as_deref(), Some("blocked"));
    let results = fork_results(&run);
    assert_eq!(results[0]["status"], json!("terminal_result"));
    assert_eq!(results[1]["status"], json!("canceled"));
    assert_eq!(
        results[1]["interruption"],
        json!("tool command stopped by cancellation")
    );
}

#[test]
fn an_unvalidated_success_exit_branch_cannot_end_the_owner_successfully() {
    // Built without validation, which rejects it, to exercise the runtime boundary.
    let flow: FlowDefinition = serde_json::from_value(json!({
        "schema_version": "2", "id": "contract",
        "nodes": {
            "start": {"kind": "start", "routes": {"next": route("fork")}},
            "fork": {"kind": "parallel", "config": {"kind": "parallel", "branches": ["done"], "join": "join"}},
            "join": {"kind": "fan_in", "routes": {"next": route("done")}},
            "done": exit("completed", "success"),
        }
    }))
    .unwrap();
    assert!(flow.validate().is_err());
    let (runner, _calls) = scripted_runner(script(&[]), false);
    let run = execute(flow, runner, None);
    assert_eq!(run.result.status, "failed");
    assert!(
        run.record()
            .last_error
            .contains("success exit done before its join"),
        "{}",
        run.record().last_error
    );
    assert!(!run.result.route_trace.contains(&"join".to_string()));
}

fn child_result(status: &str, result: Option<&str>) -> attractor_runtime::ChildRunResult {
    serde_json::from_value(json!({
        "run_id": "child-1",
        "status": status,
        "outcome": result.map(|_| "success"),
        "outcome_reason_code": result,
        "failure_reason": if status == "failed" { "child crashed" } else { "" },
    }))
    .unwrap()
}

/// A subflow watching a linked child that is still running for `running`
/// polls, then ends with `last`.
fn run_bounded_manager(
    manager: Value,
    running: usize,
    last: attractor_runtime::ChildRunResult,
) -> (Run, usize) {
    let flow = parse_flow(json!({
        "start": {"kind": "start", "routes": {"next": route("manager")}},
        "manager": {"kind": "subflow", "manager": manager,
            "config": {"kind": "subflow", "flow_ref": "child",
                "results": {"completed": "child_completed", "blocked": "child_blocked"}},
            "routes": {"child_completed": route("done"), "child_blocked": route("failed")}},
        "done": exit("completed", "success"),
        "failed": exit("blocked", "failure"),
    }));
    let polls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = polls.clone();
    let runner = RuntimeHandlerRunner::new().with_child_status_resolver(move |child_id| {
        assert_eq!(child_id, "child-1");
        let poll = seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Some(if poll < running {
            child_result("running", None)
        } else {
            last.clone()
        })
    });
    let temp = tempfile::tempdir().unwrap();
    let store = RunStore::for_runs_dir(temp.path().join("runs"));
    let result = PipelineExecutor::new(runner)
        .execute(ExecuteRunRequest {
            store: store.clone(),
            record: run_record("run-contract", temp.path().to_string_lossy()),
            flow,
            flow_definition_json: None,
            launch_context: LaunchContext::empty(),
            runtime_context: ContextMap::from([(
                "stack.child.run_id".to_string(),
                json!("child-1"),
            )]),
            max_steps: None,
            start: Default::default(),
        })
        .unwrap();
    let polls = polls.load(std::sync::atomic::Ordering::SeqCst);
    (
        Run {
            result,
            store,
            _temp: temp,
            workdir: PathBuf::new(),
        },
        polls,
    )
}

#[test]
fn a_subflow_keeps_waiting_on_the_same_child_after_its_observation_bounds() {
    for manager in [
        json!({"child_autostart": false, "max_cycles": 1, "poll_interval": "0s", "actions": ["observe", "wait"]}),
        json!({"child_autostart": false, "poll_interval": "0s", "actions": ["observe", "wait"],
            "stop_condition": "stack.child.status=running"}),
    ] {
        // The child finishes well after the bound ended observation.
        let (run, polls) = run_bounded_manager(
            manager.clone(),
            4,
            child_result("completed", Some("completed")),
        );
        assert_eq!(run.result.status, "completed", "{manager}");
        assert_eq!(run.result.current_node, "done", "{manager}");
        assert!(polls >= 5, "{manager}: {polls}");

        let (run, _) = run_bounded_manager(
            manager.clone(),
            4,
            child_result("completed", Some("blocked")),
        );
        assert_eq!(
            run.record().outcome_reason_code.as_deref(),
            Some("blocked"),
            "{manager}"
        );

        // A child failure after the bound fails the parent with its identity.
        let (run, _) = run_bounded_manager(manager.clone(), 4, child_result("failed", None));
        assert_eq!(run.result.status, "failed", "{manager}");
        assert_eq!(
            run.record().last_error,
            "child child-1 failed: child crashed"
        );
    }
}

/// Answers every agent node through the real codergen path, so the
/// adapter writes each invocation's prompt, response and status.
struct RoundBackend {
    answers: Arc<Mutex<Script>>,
}

impl spark_agent_adapter::CodergenBackend for RoundBackend {
    fn run(
        &mut self,
        request: spark_agent_adapter::CodergenBackendRequest,
    ) -> Result<spark_agent_adapter::CodergenBackendOutput, spark_agent_adapter::CodergenError>
    {
        let mut answers = self.answers.lock().unwrap();
        let queue = answers.get_mut(&request.node_id).expect("scripted node");
        let answer = queue.pop_front().expect("answer");
        Ok(spark_agent_adapter::CodergenBackendOutput::text(
            json!({"decision": answer.decision, "notes": answer.notes}).to_string(),
        ))
    }
}

#[test]
fn every_fork_round_keeps_its_own_branch_execution_evidence() {
    let mut flow = fork_flow(false);
    flow.nodes.get_mut("synth").unwrap().routes = serde_json::from_value(json!({
        "again": route("fork"), "done": route("done"), "blocked": route("failed")
    }))
    .unwrap();
    flow.validate().unwrap();
    let note = |decision: &str, notes: &str| Outcome {
        notes: notes.to_string(),
        ..completed(decision)
    };
    let answers = script(&[
        (
            "a",
            vec![note("done", "a round one"), note("done", "a round two")],
        ),
        (
            "b",
            vec![note("done", "b round one"), note("done", "b round two")],
        ),
        (
            "synth",
            vec![note("again", "again"), note("done", "finished")],
        ),
    ]);
    let runner = RuntimeHandlerRunner::new().with_codergen_backend_factory(move || {
        Box::new(RoundBackend {
            answers: answers.clone(),
        })
    });
    let run = execute(flow, runner, None);
    assert_eq!(
        run.result.status,
        "completed",
        "{}",
        run.record().last_error
    );
    let paths = run.store.find_run_root("run-contract").unwrap().unwrap();
    for node in ["a", "b"] {
        let executions = paths.logs_dir().join(node).join("executions");
        let mut responses = std::fs::read_dir(&executions)
            .unwrap()
            .map(|entry| {
                std::fs::read_to_string(entry.unwrap().path().join("response.md")).unwrap()
            })
            .collect::<Vec<_>>();
        responses.sort();
        assert_eq!(responses.len(), 2, "{node}: {responses:?}");
        assert!(
            responses[0].contains(&format!("{node} round one")),
            "{responses:?}"
        );
        assert!(
            responses[1].contains(&format!("{node} round two")),
            "{responses:?}"
        );
    }
}

/// How long a stopped tool's descendant would run on. A stop that waited for
/// it, or left it holding the tool's output, misses `SETTLE_WITHIN`.
const DESCENDANT_SLEEP_SECS: u64 = 120;
const SETTLE_WITHIN: std::time::Duration = std::time::Duration::from_secs(90);

/// A tool whose descendant records its pid and writes `<name>.effect` after
/// its sleep; the tool itself outlives the descendant by printing afterwards.
fn nested_effect_command(root: &Path, name: &str) -> String {
    let (pid, effect) = (
        root.join(format!("{name}.pid")),
        root.join(format!("{name}.effect")),
    );
    format!(
        "sh -c 'echo $$ > \"{}\"; sleep {DESCENDANT_SLEEP_SECS}; echo effect > \"{}\"'; echo done",
        pid.display(),
        effect.display()
    )
}

/// The recorded descendant is gone, so it can never write its effect.
fn assert_descendant_stopped(root: &Path, name: &str) {
    let effect = root.join(format!("{name}.effect"));
    // A shell still starting when the stop landed never ran the descendant.
    let Ok(pid) = std::fs::read_to_string(root.join(format!("{name}.pid"))) else {
        assert!(!effect.exists(), "descendant {name} wrote its effect");
        return;
    };
    let alive = || {
        std::process::Command::new("kill")
            .args(["-0", pid.trim()])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success()
    };
    let deadline = std::time::Instant::now() + SETTLE_WITHIN;
    while alive() {
        assert!(
            std::time::Instant::now() < deadline,
            "descendant {name} still running"
        );
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(!effect.exists(), "descendant {name} wrote its effect");
}

#[test]
fn canceling_a_branch_tool_stops_its_descendants_promptly() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    let store = RunStore::for_runs_dir(temp.path().join("runs"));
    let canceler = store.clone();
    let cancel_root = root.clone();
    std::thread::spawn(move || {
        // Both branch tools have started their descendants.
        let paths = loop {
            if let Some(paths) = canceler.find_run_root("run-contract").ok().flatten() {
                if ["a", "b"]
                    .iter()
                    .all(|name| cancel_root.join(format!("{name}.pid")).exists())
                {
                    break paths;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        let mut record = attractor_runtime::read_run_record(&paths).unwrap().unwrap();
        attractor_runtime::mark_record_cancel_requested(&mut record);
        attractor_runtime::write_run_record(&paths, &record).unwrap();
    });
    let control_store = store.clone();
    let (runner, _calls) = scripted_runner(script(&[("synth", vec![completed("done")])]), false);
    let started = std::time::Instant::now();
    let result = PipelineExecutor::with_control(runner, move || {
        let paths = control_store.find_run_root("run-contract").ok().flatten()?;
        let record = control_store.read_run_record(&paths).ok().flatten()?;
        (record.status == "cancel_requested")
            .then_some(attractor_runtime::ExecutionControlAction::Cancel)
    })
    .execute(ExecuteRunRequest {
        store: store.clone(),
        record: run_record("run-contract", temp.path().to_string_lossy()),
        flow: tool_fork_flow(
            &nested_effect_command(&root, "a"),
            &nested_effect_command(&root, "b"),
        ),
        flow_definition_json: None,
        launch_context: LaunchContext::empty(),
        runtime_context: ContextMap::new(),
        max_steps: None,
        start: Default::default(),
    })
    .unwrap();
    assert_eq!(result.status, "canceled");
    assert!(started.elapsed() < SETTLE_WITHIN, "{:?}", started.elapsed());
    assert_descendant_stopped(&root, "a");
    assert_descendant_stopped(&root, "b");
}

#[test]
fn a_tool_timeout_stops_its_descendants() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    // Long enough for the descendant to start and record its pid under load.
    let mut flow = tool_flow(
        json!({"command": nested_effect_command(&root, "tool"), "exit_codes": {"0": "passed", "1": "rejected"}}),
        json!({"passed": route("after"), "rejected": route("repair")}),
    );
    flow.nodes.get_mut("check").unwrap().runtime = Some(attractor_core::NodeRuntimeConfig {
        timeout: Some("5s".to_string()),
        ..Default::default()
    });
    let (runner, _calls) = scripted_runner(script(&[]), false);
    let started = std::time::Instant::now();
    let run = execute_in(temp, flow, runner, None);
    assert_eq!(run.result.status, "failed");
    assert!(run.record().last_error.contains("timed out"));
    assert!(started.elapsed() < SETTLE_WITHIN, "{:?}", started.elapsed());
    assert_descendant_stopped(&root, "tool");
}

/// A run takes its execution lock after its launch record is built. The
/// terminal write must keep the lock's real state, not put back the launch
/// copy's queued one.
#[test]
fn a_finished_run_keeps_the_lock_state_taken_after_launch() {
    let temp = tempfile::tempdir().unwrap();
    let store = RunStore::for_runs_dir(temp.path().join("runs"));
    let lock = |state: &str| attractor_core::RunExecutionLock {
        identity: "project:p:integration".to_string(),
        scope: "project".to_string(),
        key: "integration".to_string(),
        conflict_policy: "queue".to_string(),
        state: state.to_string(),
        queue_position: None,
    };
    let mut record = run_record("run-contract", temp.path().to_string_lossy());
    record.execution_lock = Some(lock("queued"));
    let flow = tool_flow(
        json!({"command": "exit 0", "exit_codes": {"0": "passed", "1": "rejected"}}),
        json!({"passed": route("after"), "rejected": route("repair")}),
    );
    let context = LaunchContext::empty();
    let paths = attractor_runtime::prepare_fresh_run(
        &store,
        &record,
        &flow,
        None,
        None,
        &context,
        &ContextMap::new(),
    )
    .unwrap();
    store
        .update_run_record("run-contract", |disk| {
            disk.execution_lock = Some(lock("holding"));
        })
        .unwrap();
    let (runner, _calls) = scripted_runner(script(&[("after", vec![completed("done")])]), false);
    PipelineExecutor::new(runner)
        .execute(ExecuteRunRequest {
            store: store.clone(),
            record,
            flow,
            flow_definition_json: None,
            launch_context: context,
            runtime_context: ContextMap::new(),
            max_steps: None,
            start: ExecutionStart::Prepared {
                paths: paths.clone(),
            },
        })
        .unwrap();
    let saved = store.read_run_record(&paths).unwrap().unwrap();
    assert_eq!(saved.execution_lock.unwrap().state, "holding");
}

/// A child whose `work` agent loops onto itself past its single visit
/// (a real routing failure), or returns `work_error` as its result.
fn write_looping_child(root: &Path) {
    let flow = parse_flow(json!({
        "start": {"kind": "start", "routes": {"next": route("work")}},
        "work": {"kind": "agent_task", "contracts": {"response": "decision_envelope"},
            "runtime": {"max_visits": 1},
            "routes": {"again": route("work"), "done": route("done")}},
        "done": exit("completed", "success"),
    }));
    attractor_dsl::write_flow_dir(&root.join("flows/child"), &flow).unwrap();
}

/// A tolerant fork whose first branch runs the child as a subflow.
fn subflow_fork_flow(autostart: bool) -> FlowDefinition {
    parse_flow(json!({
        "start": {"kind": "start", "routes": {"next": route("fork")}},
        "fork": {"kind": "parallel", "config": {"kind": "parallel", "branches": ["sub", "b"],
            "join": "join", "tolerate_branch_execution_errors": true}},
        "sub": {"kind": "subflow",
            "manager": {"child_autostart": autostart, "poll_interval": "0s"},
            "config": {"kind": "subflow", "flow_ref": "child", "results": {"completed": "child_completed"}},
            "routes": {"child_completed": route("join")}},
        "b": agent(json!({"done": route("join")})),
        "join": {"kind": "fan_in", "routes": {"next": route("synth")}},
        "synth": agent(json!({"done": route("done")})),
        "done": exit("completed", "success"),
    }))
}

fn child_answers(work: Outcome) -> (RuntimeHandlerRunner, Arc<Mutex<Vec<String>>>) {
    scripted_runner(
        script(&[
            ("work", vec![work]),
            ("b", vec![completed("done")]),
            ("synth", vec![completed("done")]),
        ]),
        false,
    )
}

fn run_parent(
    temp: &Path,
    flow: FlowDefinition,
    runner: RuntimeHandlerRunner,
    context: ContextMap,
) -> PipelineExecutionResult {
    let mut runtime_context = ContextMap::from([(
        "internal.bundled_root".to_string(),
        json!(temp.to_string_lossy()),
    )]);
    runtime_context.extend(context);
    PipelineExecutor::new(runner)
        .execute(ExecuteRunRequest {
            store: RunStore::for_runs_dir(temp.join("runs")),
            record: run_record("run-parent", temp.to_string_lossy()),
            flow,
            flow_definition_json: None,
            launch_context: LaunchContext::empty(),
            runtime_context,
            max_steps: None,
            start: Default::default(),
        })
        .unwrap()
}

#[test]
fn a_child_routing_failure_stays_fatal_inside_a_tolerant_fork() {
    let temp = tempfile::tempdir().unwrap();
    write_looping_child(temp.path());
    let (runner, calls) = child_answers(completed("again"));
    let result = run_parent(
        temp.path(),
        subflow_fork_flow(true),
        runner,
        ContextMap::new(),
    );
    assert_eq!(result.status, "failed");
    assert_eq!(result.failure_kind, Some(FailureKind::Routing));
    assert!(
        result.failure_reason.contains("visit_limit_reached"),
        "{}",
        result.failure_reason
    );
    assert!(
        result.failure_reason.contains("child "),
        "{}",
        result.failure_reason
    );
    assert!(!result.route_trace.contains(&"join".to_string()));
    assert_eq!(count(&calls, "synth"), 0);

    // The child's durable record carries the classification.
    let store = RunStore::for_runs_dir(temp.path().join("runs"));
    let child = store
        .list_run_records()
        .unwrap()
        .into_iter()
        .find(|record| record.parent_run_id.as_deref() == Some("run-parent"))
        .expect("child run");
    assert_eq!(child.status, "failed");
    assert_eq!(child.failure_kind, Some(FailureKind::Routing));
}

#[test]
fn a_recovered_parent_keeps_its_failed_childs_routing_class() {
    let temp = tempfile::tempdir().unwrap();
    write_looping_child(temp.path());
    // The child failed on its own run before the parent observes it.
    let child_flow = attractor_dsl::read_flow_dir(&temp.path().join("flows/child")).unwrap();
    let (runner, _) = child_answers(completed("again"));
    let child = PipelineExecutor::new(runner)
        .execute(ExecuteRunRequest {
            store: RunStore::for_runs_dir(temp.path().join("runs")),
            record: run_record("child-1", temp.path().to_string_lossy()),
            flow: child_flow,
            flow_definition_json: None,
            launch_context: LaunchContext::empty(),
            runtime_context: ContextMap::new(),
            max_steps: None,
            start: Default::default(),
        })
        .unwrap();
    assert_eq!(child.status, "failed");
    // The parent re-observes that linked child from its durable record.
    let (runner, calls) = child_answers(completed("done"));
    let result = run_parent(
        temp.path(),
        subflow_fork_flow(false),
        runner,
        ContextMap::from([("stack.child.run_id".to_string(), json!("child-1"))]),
    );
    assert_eq!(result.status, "failed");
    assert_eq!(result.failure_kind, Some(FailureKind::Routing));
    assert!(
        result
            .failure_reason
            .contains("child child-1 failed: visit_limit_reached"),
        "{}",
        result.failure_reason
    );
    assert!(!result.route_trace.contains(&"join".to_string()));
    assert_eq!(count(&calls, "synth"), 0);
}

#[test]
fn a_child_execution_error_stays_tolerated_inside_a_tolerant_fork() {
    let temp = tempfile::tempdir().unwrap();
    write_looping_child(temp.path());
    let (runner, calls) = child_answers(Outcome::error(
        FailureKind::Runtime,
        "provider down",
        Some(false),
    ));
    let result = run_parent(
        temp.path(),
        subflow_fork_flow(true),
        runner,
        ContextMap::new(),
    );
    assert_eq!(result.status, "completed", "{}", result.failure_reason);
    assert_eq!(count(&calls, "synth"), 1);
    let results = result.context["parallel.results"].as_array().unwrap();
    assert_eq!(results[0]["status"], json!("error"));
    assert_eq!(results[0]["error"]["kind"], json!("runtime"));
    assert!(results[0]["error"]["reason"]
        .as_str()
        .unwrap()
        .contains("provider down"));
}

/// A child flow that waits on an unanswered human gate.
fn write_gate_child(root: &Path) {
    let flow = parse_flow(json!({
        "start": {"kind": "start", "routes": {"next": route("gate")}},
        "gate": {"kind": "human_gate", "config": {"kind": "human_gate", "prompt": "Approve?"},
            "routes": {"approve": route("done")}},
        "done": exit("completed", "success"),
    }));
    attractor_dsl::write_flow_dir(&root.join("flows/gated"), &flow).unwrap();
}

/// Branch `sub` runs the gated child by default launch; branch `b` answers
/// with `b_answer` once that child waits on its gate.
fn gated_child_fork(tolerate: bool) -> FlowDefinition {
    parse_flow(json!({
        "start": {"kind": "start", "routes": {"next": route("fork")}},
        "fork": {"kind": "parallel", "config": {"kind": "parallel", "branches": ["sub", "b"],
            "join": "join", "tolerate_branch_execution_errors": tolerate}},
        "sub": {"kind": "subflow", "manager": {"poll_interval": "0s"},
            "config": {"kind": "subflow", "flow_ref": "gated", "results": {"completed": "child_completed"}},
            "routes": {"child_completed": route("join")}},
        "b": agent(json!({"done": route("join"), "blocked": route("failed")})),
        "join": {"kind": "fan_in", "routes": {"next": route("synth")}},
        "synth": agent(json!({"done": route("done")})),
        "done": exit("completed", "success"),
        "failed": exit("blocked", "failure"),
    }))
}

/// Runs a parent whose child waits on a human gate only a cancellation ends:
/// a fork that never cancels its child fails here instead of waiting forever.
fn settled<T: Send + 'static>(run: impl FnOnce() -> T + Send + 'static) -> T {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(run());
    });
    receiver
        .recv_timeout(std::time::Duration::from_secs(120))
        .expect("the fork settled its waiting child")
}

fn gated_runner(
    runs: PathBuf,
    b_answer: Outcome,
    exit_after_wait: bool,
) -> (RuntimeHandlerRunner, Arc<Mutex<Vec<String>>>) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let seen = calls.clone();
    let mut runner = RuntimeHandlerRunner::new().with_blocking_human_gates();
    runner.register_thread_safe_handler_fn(HANDLER_CODERGEN, move |runtime: HandlerRuntime| {
        seen.lock().unwrap().push(runtime.node_id.clone());
        if runtime.node_id == "b" {
            // Wait until the child run sits on its unanswered gate, or an
            // external cancel already moved it past that.
            let store = RunStore::for_runs_dir(runs.clone());
            while !store
                .list_run_records()
                .unwrap_or_default()
                .iter()
                .any(|record| {
                    record.parent_node_id.as_deref() == Some("sub")
                        && matches!(
                            record.status.as_str(),
                            "waiting" | "cancel_requested" | "canceled"
                        )
                })
            {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            if exit_after_wait {
                std::process::exit(7);
            }
            return Ok(b_answer.clone());
        }
        Ok(completed("done"))
    });
    (runner, calls)
}

fn gated_child_record(runs: &Path) -> RunRecord {
    RunStore::for_runs_dir(runs.to_path_buf())
        .list_run_records()
        .unwrap()
        .into_iter()
        .find(|record| record.parent_node_id.as_deref() == Some("sub"))
        .expect("child run")
}

#[test]
fn a_blocked_sibling_cancels_a_waiting_child_and_settles_it() {
    let temp = tempfile::tempdir().unwrap();
    write_gate_child(temp.path());
    let runs = temp.path().join("runs");
    let (runner, calls) = gated_runner(runs.clone(), completed("blocked"), false);
    let root = temp.path().to_path_buf();
    let result =
        settled(move || run_parent(&root, gated_child_fork(false), runner, ContextMap::new()));
    assert_eq!(result.status, "completed", "{}", result.failure_reason);
    assert_eq!(result.outcome.as_deref(), Some("failure"));
    assert_eq!(result.outcome_reason_code.as_deref(), Some("blocked"));
    assert!(!result.route_trace.contains(&"join".to_string()));
    assert_eq!(count(&calls, "synth"), 0);
    assert_eq!(gated_child_record(&runs).status, "canceled");
}

#[test]
fn a_fatal_sibling_cancels_a_waiting_child_and_fails_the_owner() {
    let temp = tempfile::tempdir().unwrap();
    write_gate_child(temp.path());
    let runs = temp.path().join("runs");
    let fatal = Outcome::error(FailureKind::Routing, "child result unmapped", Some(false));
    let (runner, calls) = gated_runner(runs.clone(), fatal, false);
    let root = temp.path().to_path_buf();
    let result =
        settled(move || run_parent(&root, gated_child_fork(true), runner, ContextMap::new()));
    assert_eq!(result.status, "failed");
    assert_eq!(result.failure_kind, Some(FailureKind::Routing));
    assert!(
        result.failure_reason.contains("child result unmapped"),
        "{}",
        result.failure_reason
    );
    assert!(!result.route_trace.contains(&"join".to_string()));
    assert_eq!(count(&calls, "synth"), 0);
    assert_eq!(gated_child_record(&runs).status, "canceled");
}

/// A parent canceled from outside while its child waits on a gate nothing
/// answers: the cancel reaches the child, which settles, and the parent ends
/// canceled instead of waiting on it.
fn assert_external_cancel_stops_child(flow: FlowDefinition) {
    let temp = tempfile::tempdir().unwrap();
    write_gate_child(temp.path());
    let root = temp.path().to_path_buf();
    let runs = root.join("runs");
    let store = RunStore::for_runs_dir(runs.clone());
    let canceler = store.clone();
    std::thread::spawn(move || {
        while !canceler
            .list_run_records()
            .unwrap_or_default()
            .iter()
            .any(|record| {
                record.parent_node_id.as_deref() == Some("sub") && record.status == "waiting"
            })
        {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        attractor_runtime::RuntimeControls::new(canceler)
            .request_cancel("run-parent")
            .unwrap();
    });
    let (runner, calls) = gated_runner(runs.clone(), completed("done"), false);
    let result = settled(move || {
        let control_store = store.clone();
        PipelineExecutor::with_control(runner, move || {
            let paths = control_store.find_run_root("run-parent").ok().flatten()?;
            let record = control_store.read_run_record(&paths).ok().flatten()?;
            (record.status == "cancel_requested")
                .then_some(attractor_runtime::ExecutionControlAction::Cancel)
        })
        .execute(ExecuteRunRequest {
            store: store.clone(),
            record: run_record("run-parent", root.to_string_lossy()),
            flow,
            flow_definition_json: None,
            launch_context: LaunchContext::empty(),
            runtime_context: ContextMap::from([(
                "internal.bundled_root".to_string(),
                json!(root.to_string_lossy()),
            )]),
            max_steps: None,
            start: Default::default(),
        })
        .unwrap()
    });
    assert_eq!(result.status, "canceled", "{}", result.failure_reason);
    assert_eq!(gated_child_record(&runs).status, "canceled");
    assert_eq!(count(&calls, "synth"), 0);
}

#[test]
fn external_cancellation_stops_a_subflow_child() {
    assert_external_cancel_stops_child(parse_flow(json!({
        "start": {"kind": "start", "routes": {"next": route("sub")}},
        "sub": {"kind": "subflow", "manager": {"poll_interval": "0s"},
            "config": {"kind": "subflow", "flow_ref": "gated", "results": {"completed": "child_completed"}},
            "routes": {"child_completed": route("done")}},
        "done": exit("completed", "success"),
    })));
}

#[test]
fn external_cancellation_stops_a_subflow_child_in_a_fork_branch() {
    assert_external_cancel_stops_child(gated_child_fork(false));
}

/// A custom launcher running a real child executor on the shared store: inline
/// before it returns, or detached with the child reported as still running.
fn with_custom_child_launcher(
    mut runner: RuntimeHandlerRunner,
    runs: PathBuf,
    root: PathBuf,
    detached: bool,
) -> RuntimeHandlerRunner {
    runner.set_child_run_launcher(move |request| {
        let store = RunStore::for_runs_dir(runs.clone());
        let child_id = request.child_run_id.clone();
        let mut record = run_record(&child_id, root.to_string_lossy());
        record.parent_run_id = Some(request.parent_run_id.clone());
        record.parent_node_id = Some(request.parent_node_id.clone());
        let flow = request.child_flow.clone();
        let context = LaunchContext::empty();
        let paths = attractor_runtime::prepare_fresh_run(
            &store,
            &record,
            &flow,
            None,
            None,
            &context,
            &ContextMap::new(),
        )
        .unwrap();
        let control_store = store.clone();
        let control_paths = paths.clone();
        let run = move || {
            PipelineExecutor::with_control(
                RuntimeHandlerRunner::new().with_blocking_human_gates(),
                move || {
                    let status = control_store.read_run_record(&control_paths).ok()??.status;
                    (status == "cancel_requested")
                        .then_some(attractor_runtime::ExecutionControlAction::Cancel)
                },
            )
            .execute(ExecuteRunRequest {
                store,
                record,
                flow,
                flow_definition_json: None,
                launch_context: context,
                runtime_context: ContextMap::new(),
                max_steps: None,
                start: ExecutionStart::Prepared { paths },
            })
            .unwrap()
            .status
        };
        let status = if detached {
            std::thread::spawn(run);
            "running".to_string()
        } else {
            run()
        };
        attractor_runtime::ChildRunResult {
            run_id: child_id,
            status,
            ..Default::default()
        }
    });
    runner
}

/// Cancels `run-parent` from outside once the custom child waits on its gate.
fn cancel_parent_when_child_waits(store: RunStore) {
    std::thread::spawn(move || {
        while !store
            .list_run_records()
            .unwrap_or_default()
            .iter()
            .any(|record| {
                record.parent_node_id.as_deref() == Some("sub") && record.status == "waiting"
            })
        {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        attractor_runtime::RuntimeControls::new(store)
            .request_cancel("run-parent")
            .unwrap();
    });
}

/// `run_parent` with its record polled for a cancel request, as a server does.
fn run_cancelable_parent(
    root: PathBuf,
    flow: FlowDefinition,
    runner: RuntimeHandlerRunner,
) -> PipelineExecutionResult {
    let store = RunStore::for_runs_dir(root.join("runs"));
    let control_store = store.clone();
    PipelineExecutor::with_control(runner, move || {
        let paths = control_store.find_run_root("run-parent").ok().flatten()?;
        let record = control_store.read_run_record(&paths).ok().flatten()?;
        (record.status == "cancel_requested")
            .then_some(attractor_runtime::ExecutionControlAction::Cancel)
    })
    .execute(ExecuteRunRequest {
        store,
        record: run_record("run-parent", root.to_string_lossy()),
        flow,
        flow_definition_json: None,
        launch_context: LaunchContext::empty(),
        runtime_context: ContextMap::from([(
            "internal.bundled_root".to_string(),
            json!(root.to_string_lossy()),
        )]),
        max_steps: None,
        start: Default::default(),
    })
    .unwrap()
}

fn plain_subflow() -> FlowDefinition {
    parse_flow(json!({
        "start": {"kind": "start", "routes": {"next": route("sub")}},
        "sub": {"kind": "subflow", "manager": {"poll_interval": "10ms"},
            "config": {"kind": "subflow", "flow_ref": "gated", "results": {"completed": "child_completed"}},
            "routes": {"child_completed": route("done")}},
        "done": exit("completed", "success"),
    }))
}

/// External cancellation reaches a custom-launched child, and the parent ends
/// only after the child settled: `gated_child_record` reads it right after.
#[test]
fn external_cancellation_stops_custom_launched_children() {
    for (flow, detached) in [
        (plain_subflow(), false),
        (plain_subflow(), true),
        (gated_child_fork(false), false),
        (gated_child_fork(false), true),
    ] {
        let temp = tempfile::tempdir().unwrap();
        write_gate_child(temp.path());
        let root = temp.path().to_path_buf();
        let runs = root.join("runs");
        cancel_parent_when_child_waits(RunStore::for_runs_dir(runs.clone()));
        let (runner, _) = gated_runner(runs.clone(), completed("done"), false);
        let runner = with_custom_child_launcher(runner, runs.clone(), root.clone(), detached);
        let result = settled(move || run_cancelable_parent(root, flow, runner));
        assert_eq!(result.status, "canceled", "{}", result.failure_reason);
        assert_eq!(
            gated_child_record(&runs).status,
            "canceled",
            "detached {detached}"
        );
    }
}

/// A sibling ending the fork reaches a custom-launched child the same way.
#[test]
fn sibling_cancellation_stops_custom_launched_children() {
    for detached in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        write_gate_child(temp.path());
        let root = temp.path().to_path_buf();
        let runs = root.join("runs");
        let (runner, calls) = gated_runner(runs.clone(), completed("blocked"), false);
        let runner = with_custom_child_launcher(runner, runs.clone(), root.clone(), detached);
        let result =
            settled(move || run_parent(&root, gated_child_fork(false), runner, ContextMap::new()));
        assert_eq!(result.status, "completed", "{}", result.failure_reason);
        assert_eq!(result.outcome_reason_code.as_deref(), Some("blocked"));
        assert_eq!(count(&calls, "synth"), 0);
        assert_eq!(
            gated_child_record(&runs).status,
            "canceled",
            "detached {detached}"
        );
    }
}

/// A custom launcher whose child fails on its own account once its fork has
/// asked it to cancel: blocking until then, or detached and reported running.
fn with_child_failing_after_cancel(
    mut runner: RuntimeHandlerRunner,
    runs: PathBuf,
    root: PathBuf,
    detached: bool,
    kind: FailureKind,
) -> RuntimeHandlerRunner {
    runner.set_child_run_launcher(move |request| {
        let store = RunStore::for_runs_dir(runs.clone());
        let child_id = request.child_run_id.clone();
        let mut record = run_record(&child_id, root.to_string_lossy());
        record.parent_run_id = Some(request.parent_run_id.clone());
        record.parent_node_id = Some(request.parent_node_id.clone());
        attractor_runtime::prepare_fresh_run(
            &store,
            &record,
            &request.child_flow,
            None,
            None,
            &LaunchContext::empty(),
            &ContextMap::new(),
        )
        .unwrap();
        store
            .update_run_record(&child_id, |record| record.status = "waiting".to_string())
            .unwrap();
        let id = child_id.clone();
        let fail = move || {
            while store
                .read_run_bundle(&id)
                .unwrap()
                .unwrap()
                .record
                .unwrap()
                .status
                != "cancel_requested"
            {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            store
                .update_run_record(&id, |record| {
                    record.status = "failed".to_string();
                    record.last_error = "child disk full".to_string();
                    record.failure_kind = Some(kind);
                })
                .unwrap();
        };
        let status = if detached {
            std::thread::spawn(fail);
            "running"
        } else {
            fail();
            "failed"
        };
        attractor_runtime::ChildRunResult {
            run_id: child_id,
            status: status.to_string(),
            failure_reason: if detached {
                String::new()
            } else {
                "child disk full".to_string()
            },
            failure_kind: (!detached).then_some(kind),
            ..Default::default()
        }
    });
    runner
}

/// A blocked sibling must not turn a child's independent failure into a
/// cancellation: the error survives, and a fatal one still fails the owner.
#[test]
fn an_independent_child_failure_after_sibling_cancellation_stays_an_error() {
    for detached in [false, true] {
        for (tolerate, kind, owner_fails) in [
            (false, FailureKind::Runtime, true),
            (true, FailureKind::Routing, true),
            (true, FailureKind::Runtime, false),
        ] {
            let case = format!("detached {detached} tolerate {tolerate} {kind:?}");
            let temp = tempfile::tempdir().unwrap();
            write_gate_child(temp.path());
            let root = temp.path().to_path_buf();
            let runs = root.join("runs");
            let (runner, calls) = gated_runner(runs.clone(), completed("blocked"), false);
            let runner =
                with_child_failing_after_cancel(runner, runs.clone(), root.clone(), detached, kind);
            let result = settled(move || {
                run_parent(&root, gated_child_fork(tolerate), runner, ContextMap::new())
            });
            assert_eq!(count(&calls, "synth"), 0, "{case}");
            assert_eq!(gated_child_record(&runs).status, "failed", "{case}");
            if owner_fails {
                assert_eq!(result.status, "failed", "{case}");
                assert_eq!(result.failure_kind, Some(kind), "{case}");
                assert!(
                    result.failure_reason.contains("child disk full"),
                    "{case}: {}",
                    result.failure_reason
                );
            } else {
                // Tolerated, so the sibling's failure exit ends the owner.
                assert_eq!(
                    result.status, "completed",
                    "{case}: {}",
                    result.failure_reason
                );
                assert_eq!(
                    result.outcome_reason_code.as_deref(),
                    Some("blocked"),
                    "{case}"
                );
                let branch = &result.context["parallel.results"][0];
                assert_eq!(branch["status"], json!("error"), "{case}: {branch}");
                assert!(
                    branch["error"]["reason"]
                        .as_str()
                        .unwrap()
                        .contains("child disk full"),
                    "{case}: {branch}"
                );
            }
        }
    }
}

const GATED_CHILD_ENV: &str = "SPARK_GATED_CHILD_INTERRUPT_DIR";
const GATED_CHILD_HOLD_SUB_ENV: &str = "SPARK_GATED_CHILD_HOLD_SUB";

/// On resume the sibling blocks at once: either `sub` adopts its waiting child
/// first, or, held back here until the sibling settled, it is canceled before
/// it can. Either way the child ends canceled.
#[test]
fn a_recovered_fork_cancels_its_waiting_child_when_a_sibling_blocks() {
    let fork_flow = |hold_sub: bool, serialize_resume: bool| {
        let mut flow = gated_child_fork(false);
        if hold_sub {
            if let Some(attractor_core::NodeConfig::Parallel {
                branches,
                max_parallel,
                ..
            }) = flow
                .nodes
                .get_mut("fork")
                .and_then(|node| node.config.as_mut())
            {
                *branches = vec!["b".to_string(), "sub".to_string()];
                if serialize_resume {
                    *max_parallel = Some(1);
                }
            }
        }
        flow
    };
    if let Ok(dir) = std::env::var(GATED_CHILD_ENV).map(PathBuf::from) {
        // The process dies while the child waits on its gate.
        let hold_sub = std::env::var(GATED_CHILD_HOLD_SUB_ENV).as_deref() == Ok("1");
        let (runner, _) = gated_runner(dir.join("runs"), completed("blocked"), true);
        run_parent(&dir, fork_flow(hold_sub, false), runner, ContextMap::new());
        panic!("the parent should have been interrupted");
    }
    for hold_sub in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let runs = dir.join("runs");
        write_gate_child(dir);
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "routing_model_contracts::a_recovered_fork_cancels_its_waiting_child_when_a_sibling_blocks",
                "--nocapture",
            ])
            .env(GATED_CHILD_ENV, dir)
            .env(GATED_CHILD_HOLD_SUB_ENV, if hold_sub { "1" } else { "0" })
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(!status.success());
        assert_eq!(gated_child_record(&runs).status, "waiting");

        let store = RunStore::for_runs_dir(runs.clone());
        let bundle = store.read_run_bundle("run-parent").unwrap().unwrap();
        let checkpoint = bundle.checkpoint.unwrap();
        assert_eq!(checkpoint.current_node, "fork");
        let (runner, calls) = gated_runner(runs.clone(), completed("blocked"), false);
        let result = PipelineExecutor::new(runner)
            .execute(ExecuteRunRequest {
                store,
                record: bundle.record.unwrap(),
                flow: fork_flow(hold_sub, true),
                flow_definition_json: None,
                launch_context: LaunchContext::empty(),
                runtime_context: ContextMap::new(),
                max_steps: None,
                start: ExecutionStart::Resume {
                    paths: bundle.paths,
                    checkpoint,
                },
            })
            .unwrap();
        assert_eq!(result.status, "completed", "{}", result.failure_reason);
        assert_eq!(result.outcome_reason_code.as_deref(), Some("blocked"));
        assert!(!result.route_trace.contains(&"join".to_string()));
        assert_eq!(count(&calls, "synth"), 0);
        let sub = result.context["parallel.results"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["id"] == json!("sub"))
            .expect("sub branch result");
        assert_eq!(
            sub["status"],
            json!("canceled"),
            "hold_sub={hold_sub}: {sub}"
        );
        if hold_sub {
            assert!(
                sub.get("interruption").is_none(),
                "held back, it must not run: {sub}"
            );
        }
        let children = RunStore::for_runs_dir(runs)
            .list_run_records()
            .unwrap()
            .into_iter()
            .filter(|record| record.parent_node_id.as_deref() == Some("sub"))
            .collect::<Vec<_>>();
        assert_eq!(children.len(), 1, "{children:?}");
        assert_eq!(children[0].status, "canceled", "hold_sub={hold_sub}");
    }
}

#[test]
fn route_clears_context_removes_declared_keys_in_executor_and_parallel_branches() {
    // 1. Main executor: taking a route with clears_context removes those keys
    //    before entering the target node and in the saved checkpoint; taking a
    //    sibling route leaves them intact.
    let flow = parse_flow(json!({
        "start": {"kind": "start", "routes": {"next": route("seed")}},
        "seed": {
            "kind": "agent_task",
            "contracts": {
                "response": "decision_envelope",
                "writes_context": ["context.stale", "context.keep"]
            },
            "routes": {
                "clear_it": {
                    "to": "after",
                    "description": "Clear stale key.",
                    "clears_context": ["context.stale", "context.absent"]
                },
                "keep_it": {
                    "to": "after",
                    "description": "Keep all keys."
                }
            }
        },
        "after": {
            "kind": "agent_task",
            "contracts": {
                "response": "decision_envelope",
                "reads_context": ["context.stale", "context.keep"]
            },
            "routes": {"done": route("done")}
        },
        "done": exit("completed", "success"),
    }));

    for (decision, expect_stale_present) in [("clear_it", false), ("keep_it", true)] {
        let seen_after = Arc::new(Mutex::new(None::<ContextMap>));
        let seen_after_c = Arc::clone(&seen_after);
        let decision = decision.to_string();
        let mut runner = RuntimeHandlerRunner::new();
        runner.register_thread_safe_handler_fn(HANDLER_CODERGEN, move |runtime| {
            if runtime.node_id == "seed" {
                return Ok(Outcome {
                    context_updates: ContextMap::from([
                        ("context.stale".to_string(), json!("old")),
                        ("context.keep".to_string(), json!("kept")),
                    ]),
                    ..Outcome::completed(decision.clone())
                });
            }
            if runtime.node_id == "after" {
                *seen_after_c.lock().unwrap() = Some(runtime.context.clone());
                return Ok(Outcome::completed("done"));
            }
            panic!("unexpected node {}", runtime.node_id);
        });
        let run = execute(flow.clone(), runner, None);
        assert_eq!(run.result.status, "completed");
        let after_ctx = seen_after.lock().unwrap().clone().expect("after ran");
        assert_eq!(
            after_ctx.contains_key("context.stale"),
            expect_stale_present
        );
        assert_eq!(after_ctx.get("context.keep"), Some(&json!("kept")));
        assert_eq!(
            run.result.context.contains_key("context.stale"),
            expect_stale_present
        );
        assert_eq!(run.result.context.get("context.keep"), Some(&json!("kept")));
    }

    // 2. Parallel branch: clears_context removes keys inside the branch before
    //    the next branch node and in parallel.results, without affecting siblings.
    let parallel_flow = parse_flow(json!({
        "start": {"kind": "start", "routes": {"next": route("fork")}},
        "fork": {
            "kind": "parallel",
            "config": {"kind": "parallel", "branches": ["b1_a", "b2_a"], "join": "join"}
        },
        "b1_a": {
            "kind": "agent_task",
            "contracts": {
                "response": "decision_envelope",
                "writes_context": ["context.branch_temp", "context.branch_keep"]
            },
            "routes": {
                "next": {
                    "to": "b1_b",
                    "description": "Clear temp key in branch 1.",
                    "clears_context": ["context.branch_temp"]
                }
            }
        },
        "b1_b": {
            "kind": "agent_task",
            "contracts": {
                "response": "decision_envelope",
                "reads_context": ["context.branch_temp", "context.branch_keep"]
            },
            "routes": {"done": route("join")}
        },
        "b2_a": {
            "kind": "agent_task",
            "contracts": {
                "response": "decision_envelope",
                "writes_context": ["context.branch_temp"]
            },
            "routes": {"done": route("join")}
        },
        "join": {"kind": "fan_in", "config": {"kind": "fan_in"}, "routes": {"next": route("done")}},
        "done": exit("completed", "success"),
    }));

    let seen_b1_b = Arc::new(Mutex::new(None::<ContextMap>));
    let seen_b1_b_c = Arc::clone(&seen_b1_b);
    let mut runner = RuntimeHandlerRunner::new();
    runner.register_thread_safe_handler_fn(HANDLER_CODERGEN, move |runtime| {
        match runtime.node_id.as_str() {
            "b1_a" => Ok(Outcome {
                context_updates: ContextMap::from([
                    ("context.branch_temp".to_string(), json!("ephemeral")),
                    ("context.branch_keep".to_string(), json!("durable")),
                ]),
                ..Outcome::completed("next")
            }),
            "b1_b" => {
                *seen_b1_b_c.lock().unwrap() = Some(runtime.context.clone());
                Ok(Outcome::completed("done"))
            }
            "b2_a" => Ok(Outcome {
                context_updates: ContextMap::from([(
                    "context.branch_temp".to_string(),
                    json!("sibling-intact"),
                )]),
                ..Outcome::completed("done")
            }),
            other => panic!("unexpected node {other}"),
        }
    });
    let run = execute(parallel_flow, runner, None);
    assert_eq!(
        run.result.status, "completed",
        "{}",
        run.result.failure_reason
    );
    let b1_b_ctx = seen_b1_b.lock().unwrap().clone().expect("b1_b ran");
    assert!(!b1_b_ctx.contains_key("context.branch_temp"));
    assert_eq!(b1_b_ctx.get("context.branch_keep"), Some(&json!("durable")));

    let parallel_results = run.result.context["parallel.results"]
        .as_array()
        .expect("parallel.results");
    assert!(parallel_results[0]["context"]
        .get("context.branch_temp")
        .is_none());
    assert_eq!(
        parallel_results[0]["context"]["context.branch_keep"],
        json!("durable")
    );
    assert_eq!(
        parallel_results[1]["context"]["context.branch_temp"],
        json!("sibling-intact")
    );
}
