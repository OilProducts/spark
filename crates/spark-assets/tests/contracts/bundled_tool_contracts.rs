//! Sandbox runs of the bundled JSON-mode tool scripts.

use std::path::Path;
use std::process::{Command, Output};

use serde_json::{json, Value};
use spark_assets::flows;

fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').expect("flow/node")
}

/// A bundled flow's canonical JSON form, assembled like the loader does.
fn bundled_flow(name: &str) -> Value {
    let files = flows::starter_flow_files(name).expect("bundled flow files");
    attractor_dsl::assemble_flow_files(&files)
        .unwrap_or_else(|error| panic!("{name} does not assemble: {}", error.detail()))
        .to_canonical_json_value()
}

/// The tool's command run with `sh -c` in `dir`, each env_map variable set
/// from `context` (an unmapped variable is a test bug).
fn run_tool(path: &str, dir: &Path, context: &[(&str, &str)]) -> Output {
    let (flow, node) = split(path);
    let config = &bundled_flow(flow)["nodes"][node]["config"];
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg(config["command"].as_str().expect("tool command"))
        .current_dir(dir);
    for (variable, key) in config["env_map"].as_object().into_iter().flatten() {
        let value = context
            .iter()
            .find(|(k, _)| *k == key.as_str().unwrap())
            .unwrap_or_else(|| panic!("{path}: no context value for {key}"))
            .1;
        command.env(variable, value);
    }
    command.output().expect("spawn tool")
}

/// The single JSON object a JSON-mode tool printed at exit 0; its decision
/// is one of the node's declared routes.
fn decision_output(path: &str, output: &Output) -> Value {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "{path}: {:?} {stderr}",
        output.status
    );
    let value: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("{path}: stdout is not one JSON value: {error}"));
    let (flow, node) = split(path);
    let routes = &bundled_flow(flow)["nodes"][node]["routes"];
    let decision = value["decision"].as_str().expect("decision field");
    assert!(
        routes.get(decision).is_some(),
        "{path}: undeclared {decision}"
    );
    value
}

/// A nonzero exit with no domain decision on stdout: an execution error.
fn assert_execution_error(path: &str, output: &Output) {
    assert!(!output.status.success(), "{path}: expected a nonzero exit");
    assert!(
        !String::from_utf8_lossy(&output.stdout).contains("decision"),
        "{path}: an execution error printed a decision"
    );
}

fn have(tools: &[&str], test: &str) -> bool {
    for tool in tools {
        let found = Command::new("sh")
            .arg("-c")
            .arg(format!("command -v {tool}"))
            .output()
            .is_ok_and(|output| output.status.success());
        if !found {
            eprintln!("skipping {test}: {tool} is not installed");
            return false;
        }
    }
    true
}

#[test]
fn repair_budget_allows_one_repair_then_exhausts() {
    const TOOL: &str = "math-research/research-program/repair_budget";
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    std::fs::create_dir(dir.join(".math-research")).unwrap();
    std::fs::write(dir.join(".math-research/current-action"), "A0001\n").unwrap();
    let first = decision_output(TOOL, &run_tool(TOOL, dir, &[]));
    assert_eq!(first, json!({"decision": "allowed"}));
    assert_eq!(
        std::fs::read_to_string(dir.join(".math-research/repair-used")).unwrap(),
        "A0001\n"
    );
    let second = decision_output(TOOL, &run_tool(TOOL, dir, &[]));
    assert_eq!(second, json!({"decision": "exhausted"}));

    // A marker that is not a readable file is an operating failure, not exhaustion.
    std::fs::remove_file(dir.join(".math-research/repair-used")).unwrap();
    std::fs::create_dir(dir.join(".math-research/repair-used")).unwrap();
    assert_execution_error(TOOL, &run_tool(TOOL, dir, &[]));

    for action in ["bogus\n", ""] {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir(temp.path().join(".math-research")).unwrap();
        std::fs::write(temp.path().join(".math-research/current-action"), action).unwrap();
        assert_execution_error(TOOL, &run_tool(TOOL, temp.path(), &[]));
        assert!(!temp.path().join(".math-research/repair-used").exists());
    }
}

#[test]
fn round_gate_records_rounds_until_the_budget_is_exhausted() {
    const TOOL: &str = "math-research/prove-refute/round_gate";
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    // Defaults: round 0 of 3.
    for (round, decision) in [(1, "more"), (2, "more"), (3, "exhausted")] {
        let output = decision_output(TOOL, &run_tool(TOOL, dir, &[]));
        assert_eq!(output, json!({"decision": decision}), "round {round}");
        assert_eq!(
            std::fs::read_to_string(dir.join(".mathlab/round")).unwrap(),
            format!("{round}\n")
        );
    }
    std::fs::write(dir.join(".mathlab/round"), "0\n").unwrap();
    std::fs::write(dir.join(".mathlab/max-rounds"), "1\n").unwrap();
    assert_eq!(
        decision_output(TOOL, &run_tool(TOOL, dir, &[]))["decision"],
        "exhausted"
    );

    for (round, max) in [("x\n", "3\n"), ("1\n", "0\n"), ("-1\n", "3\n")] {
        std::fs::write(dir.join(".mathlab/round"), round).unwrap();
        std::fs::write(dir.join(".mathlab/max-rounds"), max).unwrap();
        assert_execution_error(TOOL, &run_tool(TOOL, dir, &[]));
        assert_eq!(
            std::fs::read_to_string(dir.join(".mathlab/round")).unwrap(),
            round
        );
    }
}

#[test]
fn research_verify_rejects_missing_evidence_and_passes_unverifiable_claims() {
    const TOOL: &str = "math-research/research-program/verify";
    if !have(&["bash", "jq"], "research_verify") {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let evidence = dir.join("evidence/A0007");
    std::fs::create_dir_all(dir.join(".math-research")).unwrap();
    std::fs::create_dir_all(&evidence).unwrap();
    std::fs::write(dir.join(".math-research/current-action"), "A0007\n").unwrap();
    let verify = || decision_output(TOOL, &run_tool(TOOL, dir, &[]))["decision"].clone();

    assert_eq!(verify(), "rejected");
    assert!(std::fs::read_to_string(evidence.join("verification.log"))
        .unwrap()
        .contains("claim.json is missing"));
    std::fs::write(evidence.join("claim.json"), "[]").unwrap();
    assert_eq!(verify(), "rejected");

    std::fs::write(evidence.join("claim.json"), "{}").unwrap();
    assert_eq!(verify(), "passed");
    assert!(evidence.join(".not-machine-checkable").exists());

    std::fs::write(evidence.join("verify.sh"), "echo checking; exit 1\n").unwrap();
    assert_eq!(verify(), "rejected");
    assert!(!evidence.join(".not-machine-checkable").exists());
    assert!(std::fs::read_to_string(evidence.join("verification.log"))
        .unwrap()
        .contains("checking"));
    std::fs::write(evidence.join("verify.sh"), "exit 0\n").unwrap();
    assert_eq!(verify(), "passed");
    assert!(evidence.join(".verified").exists());

    std::fs::write(dir.join(".math-research/current-action"), "nope\n").unwrap();
    assert_execution_error(TOOL, &run_tool(TOOL, dir, &[]));
}

#[test]
fn implement_change_validate_reports_the_wrapped_command_status_as_data() {
    const TOOL: &str = "software-development/implement-change/validate";
    if !have(&["jq", "git"], "implement_change_validate") {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().to_str().unwrap();
    for args in [
        &["init"][..],
        &["config", "user.name", "Contracts"][..],
        &["config", "user.email", "contracts@example.com"][..],
    ] {
        assert!(Command::new("git")
            .args(args)
            .current_dir(temp.path())
            .status()
            .unwrap()
            .success());
    }
    std::fs::write(temp.path().join("seed.txt"), "seed\n").unwrap();
    for args in [&["add", "seed.txt"][..], &["commit", "-m", "initial"][..]] {
        assert!(Command::new("git")
            .args(args)
            .current_dir(temp.path())
            .status()
            .unwrap()
            .success());
    }
    let head = String::from_utf8(
        Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(temp.path())
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();

    let run = |command: &str| {
        run_tool(
            TOOL,
            temp.path(),
            &[
                ("context.task.artifact_path", ""),
                ("context.task.validation_command", command),
                ("context.workspace.path", workspace),
            ],
        )
    };
    let passed = decision_output(TOOL, &run("true"));
    assert_eq!(
        passed,
        json!({
            "decision": "passed",
            "command_exit_code": 0,
            "command_output": "",
            "commit": head,
        })
    );

    let rejected = decision_output(TOOL, &run("echo 'quote \" and\ttab'; exit 3"));
    assert_eq!(rejected["decision"], "rejected");
    assert_eq!(rejected["command_exit_code"], 3);
    assert_eq!(rejected["command_output"], "quote \" and\ttab\n");
    assert!(rejected["commit"].is_null());

    // Every output_map source is present in the decision object.
    let config =
        &bundled_flow("software-development/implement-change")["nodes"]["validate"]["config"];
    for source in config["output_map"].as_object().unwrap().values() {
        assert!(rejected.get(source.as_str().unwrap()).is_some(), "{source}");
    }

    // Uncommitted worktree changes after passing validation fail as an execution error.
    std::fs::write(temp.path().join("dirty.txt"), "uncommitted\n").unwrap();
    assert_execution_error(TOOL, &run("true"));
    std::fs::remove_file(temp.path().join("dirty.txt")).unwrap();

    // A missing workspace is the wrapper's own failure, not a rejection.
    let missing = temp.path().join("missing");
    let output = run_tool(
        TOOL,
        temp.path(),
        &[
            ("context.task.artifact_path", ""),
            ("context.task.validation_command", "true"),
            ("context.workspace.path", missing.to_str().unwrap()),
        ],
    );
    assert_execution_error(TOOL, &output);
}

#[test]
fn design_change_prepare_drafts_emits_default_or_multi_model_items() {
    const TOOL: &str = "software-development/design-change/prepare_drafts";
    if !have(&["jq"], "design_change_prepare_drafts") {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let run = |models: &str| run_tool(TOOL, temp.path(), &[("context.request.models", models)]);

    for empty in ["", "[]", "null", " [ ] "] {
        let output = run(empty);
        assert!(
            output.status.success(),
            "{empty:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let parsed: Value = serde_json::from_slice(&output.stdout).expect("json");
        assert_eq!(
            parsed,
            json!({
                "items": [
                    {"id": "smallest", "aim": "smallest"},
                    {"id": "cleanest", "aim": "cleanest"},
                ]
            }),
            "{empty:?}"
        );
    }

    let multi = run(r#"[
        {"label": "alpha", "llm_provider": "claude-code", "llm_model": "model-a", "reasoning_effort": "high"},
        {"label": "beta", "llm_provider": "codex", "llm_model": "model-b"}
    ]"#);
    assert!(
        multi.status.success(),
        "{}",
        String::from_utf8_lossy(&multi.stderr)
    );
    let parsed: Value = serde_json::from_slice(&multi.stdout).expect("json");
    assert_eq!(
        parsed,
        json!({
            "items": [
                {
                    "id": "smallest_alpha",
                    "aim": "smallest",
                    "execution": {"llm_provider": "claude-code", "llm_model": "model-a", "reasoning_effort": "high"}
                },
                {
                    "id": "cleanest_alpha",
                    "aim": "cleanest",
                    "execution": {"llm_provider": "claude-code", "llm_model": "model-a", "reasoning_effort": "high"}
                },
                {
                    "id": "smallest_beta",
                    "aim": "smallest",
                    "execution": {"llm_provider": "codex", "llm_model": "model-b"}
                },
                {
                    "id": "cleanest_beta",
                    "aim": "cleanest",
                    "execution": {"llm_provider": "codex", "llm_model": "model-b"}
                }
            ]
        })
    );

    // Duplicate models without labels still get unique IDs.
    let dup = run(r#"[
        {"llm_provider": "codex", "llm_model": "m1", "reasoning_effort": "medium"},
        {"llm_provider": "codex", "llm_model": "m1", "reasoning_effort": "high"}
    ]"#);
    assert!(
        dup.status.success(),
        "{}",
        String::from_utf8_lossy(&dup.stderr)
    );
    let parsed: Value = serde_json::from_slice(&dup.stdout).expect("json");
    let ids = parsed["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        ids,
        vec![
            "smallest_m1_1",
            "cleanest_m1_1",
            "smallest_m1_2",
            "cleanest_m1_2"
        ]
    );

    for invalid in [r#""not-an-array""#, r#"["bad"]"#, "{"] {
        assert!(!run(invalid).status.success(), "{invalid}");
    }
}

fn run_tool_with_env(
    path: &str,
    dir: &Path,
    context: &[(&str, &str)],
    extra_env: &[(&str, &str)],
) -> Output {
    let (flow, node) = split(path);
    let config = &bundled_flow(flow)["nodes"][node]["config"];
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg(config["command"].as_str().expect("tool command"))
        .current_dir(dir);
    for (variable, key) in config["env_map"].as_object().into_iter().flatten() {
        let value = context
            .iter()
            .find(|(k, _)| *k == key.as_str().unwrap())
            .unwrap_or_else(|| panic!("{path}: no context value for {key}"))
            .1;
        command.env(variable, value);
    }
    for (variable, value) in extra_env {
        command.env(variable, value);
    }
    command.output().expect("spawn tool")
}

fn init_git_repo(repo: &Path) {
    for args in [
        &["init"][..],
        &["config", "user.name", "Contracts"][..],
        &["config", "user.email", "contracts@example.com"][..],
    ] {
        assert!(Command::new("git")
            .args(args)
            .current_dir(repo)
            .status()
            .unwrap()
            .success());
    }
    std::fs::write(repo.join("seed.txt"), "seed\n").unwrap();
    for args in [&["add", "seed.txt"][..], &["commit", "-m", "initial"][..]] {
        assert!(Command::new("git")
            .args(args)
            .current_dir(repo)
            .status()
            .unwrap()
            .success());
    }
}

#[test]
fn hill_climb_tools_handle_default_and_multi_model_judge_panels() {
    const PREPARE: &str = "software-development/hill-climb/prepare";
    const SYNC: &str = "software-development/hill-climb/sync";
    const TALLY: &str = "software-development/hill-climb/tally";
    const CLEANUP: &str = "software-development/hill-climb/cleanup";
    if !have(&["jq", "git"], "hill_climb_tools") {
        return;
    }

    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("project");
    std::fs::create_dir(&repo).unwrap();
    init_git_repo(&repo);
    // Include a space in SPARK_PROJECT_WORK_DIR to exercise quoting & JSON escaping.
    let work_dir = temp.path().join("work area");
    std::fs::create_dir(&work_dir).unwrap();
    let work_str = work_dir.to_str().unwrap();

    // 1. Default single-judge panel for empty / null models.
    for (idx, empty) in ["", "[]", "null", " [ ] "].iter().enumerate() {
        let run_id = format!("hc-default-{idx}");
        let prep_out = run_tool_with_env(
            PREPARE,
            &repo,
            &[
                ("internal.run_id", &run_id),
                ("context.request.models", empty),
            ],
            &[("SPARK_PROJECT_WORK_DIR", work_str)],
        );
        assert!(
            prep_out.status.success(),
            "{empty:?}: {}",
            String::from_utf8_lossy(&prep_out.stderr)
        );
        let prepared: Value = serde_json::from_slice(&prep_out.stdout).expect("prepare json");
        let root = work_dir.join(format!("checkouts/{run_id}"));
        let judge_workdir = work_dir.join(format!("checkouts/{run_id}-judge"));
        assert_eq!(
            prepared,
            json!({
                "path": root.to_str().unwrap(),
                "branch": format!("spark/hill-climb/{run_id}"),
                "judges": [{
                    "id": "judge",
                    "workdir": judge_workdir.to_str().unwrap(),
                }],
                "round": 0,
                "history": [],
            }),
            "{empty:?}"
        );
        assert!(root.exists());
        assert!(judge_workdir.exists());

        if idx == 0 {
            // Re-running prepare is idempotent.
            let retry_out = run_tool_with_env(
                PREPARE,
                &repo,
                &[
                    ("internal.run_id", &run_id),
                    ("context.request.models", empty),
                ],
                &[("SPARK_PROJECT_WORK_DIR", work_str)],
            );
            assert!(
                retry_out.status.success(),
                "{}",
                String::from_utf8_lossy(&retry_out.stderr)
            );

            // Commit a change on the climber branch and sync the judge worktree.
            std::fs::write(root.join("seed.txt"), "climbed-1\n").unwrap();
            for args in [&["add", "seed.txt"][..], &["commit", "-m", "climb 1"][..]] {
                assert!(Command::new("git")
                    .args(args)
                    .current_dir(&root)
                    .status()
                    .unwrap()
                    .success());
            }
            let head = String::from_utf8(
                Command::new("git")
                    .args(["rev-parse", "HEAD"])
                    .current_dir(&root)
                    .output()
                    .unwrap()
                    .stdout,
            )
            .unwrap()
            .trim()
            .to_string();

            let judges_json = prepared["judges"].to_string();
            let branch = prepared["branch"].as_str().unwrap();
            let sync_out = run_tool_with_env(
                SYNC,
                &repo,
                &[
                    ("context.workspace.branch", branch),
                    ("context.climb.judges", &judges_json),
                    ("context.climb.round", "0"),
                    ("internal.run_id", &run_id),
                ],
                &[("SPARK_PROJECT_WORK_DIR", work_str)],
            );
            assert!(
                sync_out.status.success(),
                "{}",
                String::from_utf8_lossy(&sync_out.stderr)
            );
            let synced: Value = serde_json::from_slice(&sync_out.stdout).expect("sync json");
            let expected_evidence = work_dir.join(format!("hill-climb/{run_id}/round-1"));
            assert_eq!(
                synced,
                json!({"evidence_dir": expected_evidence.to_str().unwrap()})
            );
            assert!(expected_evidence.join("judge").is_dir());
            assert_eq!(
                std::fs::read_to_string(judge_workdir.join("seed.txt")).unwrap(),
                "climbed-1\n"
            );

            // Tally: score below target with rounds left -> climb.
            let below = json!([{
                "index": 0,
                "id": "judge",
                "status": "completed",
                "outcome": "success",
                "outputs": {"score": 7, "findings": "needs polish"}
            }])
            .to_string();
            let tally_climb = decision_output(
                TALLY,
                &run_tool_with_env(
                    TALLY,
                    &repo,
                    &[
                        ("context.climb.history", "[]"),
                        ("context.request.max_rounds", "2"),
                        ("context.climb.judge_results", &below),
                        ("context.climb.round", "0"),
                        ("context.request.target_score", "9"),
                        ("context.workspace.path", root.to_str().unwrap()),
                    ],
                    &[],
                ),
            );
            assert_eq!(tally_climb["decision"], "climb");
            assert_eq!(tally_climb["round"], 1);
            assert_eq!(
                tally_climb["history"],
                json!([{
                    "round": 1,
                    "commit": head,
                    "scores": [{"judge": "judge", "status": "completed", "score": 7}]
                }])
            );
            assert_eq!(
                tally_climb["findings"],
                json!([{
                    "judge": "judge",
                    "status": "completed",
                    "score": 7,
                    "findings": "needs polish",
                    "error": null
                }])
            );

            // Tally: score at target -> passed.
            let passing = json!([{
                "index": 0,
                "id": "judge",
                "status": "completed",
                "outcome": "success",
                "outputs": {"score": 9.5, "findings": "great"}
            }])
            .to_string();
            let tally_pass = decision_output(
                TALLY,
                &run_tool_with_env(
                    TALLY,
                    &repo,
                    &[
                        ("context.climb.history", &tally_climb["history"].to_string()),
                        ("context.request.max_rounds", "2"),
                        ("context.climb.judge_results", &passing),
                        ("context.climb.round", "1"),
                        ("context.request.target_score", "9"),
                        ("context.workspace.path", root.to_str().unwrap()),
                    ],
                    &[],
                ),
            );
            assert_eq!(tally_pass["decision"], "passed");
            assert_eq!(tally_pass["round"], 2);

            // Cleanup removes judge worktree and keeps climber worktree intact.
            let clean_out = decision_output(
                CLEANUP,
                &run_tool_with_env(
                    CLEANUP,
                    &repo,
                    &[
                        ("context.climb.judges", &judges_json),
                        ("context.climb.outcome", "passed"),
                    ],
                    &[],
                ),
            );
            assert_eq!(clean_out, json!({"decision": "passed"}));
            assert!(!judge_workdir.exists());
            assert!(root.exists());
        } else {
            let clean_out = decision_output(
                CLEANUP,
                &run_tool_with_env(
                    CLEANUP,
                    &repo,
                    &[
                        ("context.climb.judges", &prepared["judges"].to_string()),
                        ("context.climb.outcome", "exhausted"),
                    ],
                    &[],
                ),
            );
            assert_eq!(clean_out, json!({"decision": "exhausted"}));
            assert!(!judge_workdir.exists());
        }
    }

    // 2. Multi-model panel with labels, duplicate model names, and label-only entry.
    let multi_models = r#"[
        {"label": "alpha", "llm_provider": "claude-code", "llm_model": "model-a", "reasoning_effort": "high"},
        {"llm_provider": "codex", "llm_model": "m1", "reasoning_effort": "medium"},
        {"llm_provider": "codex", "llm_model": "m1", "reasoning_effort": "high"},
        {"label": "default judge"}
    ]"#;
    let run_id = "hc-multi";
    let prep_out = run_tool_with_env(
        PREPARE,
        &repo,
        &[
            ("internal.run_id", run_id),
            ("context.request.models", multi_models),
        ],
        &[("SPARK_PROJECT_WORK_DIR", work_str)],
    );
    assert!(
        prep_out.status.success(),
        "{}",
        String::from_utf8_lossy(&prep_out.stderr)
    );
    let prepared: Value = serde_json::from_slice(&prep_out.stdout).expect("multi prepare json");
    let root = work_dir.join(format!("checkouts/{run_id}"));
    let root_str = root.to_str().unwrap();
    assert_eq!(
        prepared["judges"],
        json!([
            {
                "id": "alpha",
                "workdir": format!("{root_str}-judge-alpha"),
                "execution": {"llm_provider": "claude-code", "llm_model": "model-a", "reasoning_effort": "high"}
            },
            {
                "id": "m1_2",
                "workdir": format!("{root_str}-judge-m1_2"),
                "execution": {"llm_provider": "codex", "llm_model": "m1", "reasoning_effort": "medium"}
            },
            {
                "id": "m1_3",
                "workdir": format!("{root_str}-judge-m1_3"),
                "execution": {"llm_provider": "codex", "llm_model": "m1", "reasoning_effort": "high"}
            },
            {
                "id": "default-judge",
                "workdir": format!("{root_str}-judge-default-judge")
            }
        ])
    );
    for judge in prepared["judges"].as_array().unwrap() {
        assert!(judge["execution"].get("node_overrides").is_none());
        assert!(Path::new(judge["workdir"].as_str().unwrap()).exists());
    }

    // Advance climber branch and sync all multi-model judge worktrees.
    std::fs::write(root.join("seed.txt"), "multi-commit\n").unwrap();
    for args in [&["add", "seed.txt"][..], &["commit", "-m", "multi"][..]] {
        assert!(Command::new("git")
            .args(args)
            .current_dir(&root)
            .status()
            .unwrap()
            .success());
    }
    let judges_json = prepared["judges"].to_string();
    let branch = prepared["branch"].as_str().unwrap();
    let sync_out = run_tool_with_env(
        SYNC,
        &repo,
        &[
            ("context.workspace.branch", branch),
            ("context.climb.judges", &judges_json),
            ("context.climb.round", "2"),
            ("internal.run_id", run_id),
        ],
        &[("SPARK_PROJECT_WORK_DIR", work_str)],
    );
    assert!(
        sync_out.status.success(),
        "{}",
        String::from_utf8_lossy(&sync_out.stderr)
    );
    let synced: Value = serde_json::from_slice(&sync_out.stdout).expect("multi sync json");
    let evidence_dir = Path::new(synced["evidence_dir"].as_str().unwrap());
    assert_eq!(evidence_dir, work_dir.join("hill-climb/hc-multi/round-3"));
    for judge in prepared["judges"].as_array().unwrap() {
        let id = judge["id"].as_str().unwrap();
        let dir = Path::new(judge["workdir"].as_str().unwrap());
        assert_eq!(
            std::fs::read_to_string(dir.join("seed.txt")).unwrap(),
            "multi-commit\n"
        );
        assert!(evidence_dir.join(id).is_dir(), "{id}");
    }

    // Tally: one judge passes and another fails -> exhausted on final round, with failure_reason mapped to error.
    let mixed_results = json!([
        {
            "index": 0,
            "id": "alpha",
            "status": "completed",
            "outcome": "success",
            "outputs": {"score": 9, "findings": "solid"}
        },
        {
            "index": 1,
            "id": "m1_2",
            "status": "failed",
            "outcome": "failure",
            "failure_reason": "judge blocked on missing fixtures",
            "outputs": {}
        }
    ])
    .to_string();
    let tally_exhausted = decision_output(
        TALLY,
        &run_tool_with_env(
            TALLY,
            &repo,
            &[
                ("context.climb.history", "[]"),
                ("context.request.max_rounds", "3"),
                ("context.climb.judge_results", &mixed_results),
                ("context.climb.round", "2"),
                ("context.request.target_score", "9"),
                ("context.workspace.path", root_str),
            ],
            &[],
        ),
    );
    assert_eq!(tally_exhausted["decision"], "exhausted");
    assert_eq!(tally_exhausted["round"], 3);
    assert_eq!(
        tally_exhausted["findings"][1],
        json!({
            "judge": "m1_2",
            "status": "failed",
            "score": null,
            "findings": null,
            "error": "judge blocked on missing fixtures"
        })
    );

    // Cleanup removes every judge worktree and keeps climber worktree intact.
    let clean_out = decision_output(
        CLEANUP,
        &run_tool_with_env(
            CLEANUP,
            &repo,
            &[
                ("context.climb.judges", &judges_json),
                ("context.climb.outcome", "exhausted"),
            ],
            &[],
        ),
    );
    assert_eq!(clean_out, json!({"decision": "exhausted"}));
    for judge in prepared["judges"].as_array().unwrap() {
        assert!(!Path::new(judge["workdir"].as_str().unwrap()).exists());
    }
    assert!(root.exists());

    // Invalid models fail prepare cleanly.
    for invalid in [r#""not-an-array""#, r#"["bad"]"#, "{"] {
        let out = run_tool_with_env(
            PREPARE,
            &repo,
            &[
                ("internal.run_id", "hc-invalid"),
                ("context.request.models", invalid),
            ],
            &[("SPARK_PROJECT_WORK_DIR", work_str)],
        );
        assert!(!out.status.success(), "{invalid}");
    }
}
