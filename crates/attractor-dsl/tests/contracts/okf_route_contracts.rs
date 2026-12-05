use std::collections::BTreeMap;

use attractor_dsl::{
    assemble_flow_files, flow_preview_payload, read_flow_dir, render_flow_files, write_flow_dir,
};
use serde_json::json;

const FLOW_MD: &str = "\
---
type: Flow
id: optional_route_desc
title: Optional Route Descriptions
schema_version: '2'
inputs:
- key: context.items
  label: Items
---

Exercise optional route descriptions across non-agent node kinds.
";

const START_MD: &str = "\
---
type: start
title: Start
routes:
  next:
    to: check
---
";

const CHECK_MD: &str = "\
---
type: tool
title: Check
config:
  exit_codes:
    '0': passed
    '1': failed
  output_map:
    context.count: count
contracts:
  writes_context:
  - context.count
routes:
  passed:
    to: decide
  failed:
    to: failed
    description: ''
---

```sh
echo '{\"count\":0}'
```
";

const DECIDE_MD: &str = "\
---
type: switch
title: Decide
config:
  cases:
    '0': zero
  on: context.count
  otherwise: other
routes:
  zero:
    to: fan
  other:
    to: failed
---
";

const FAN_MD: &str = "\
---
type: map
title: Fan
config:
  flow_ref: workers/item
  items_from: context.items
  outputs_to: context.results
contracts:
  writes_context:
  - context.results
routes:
  done:
    to: work
  empty:
    to: done
---
";

const WORK_MD: &str = "\
---
type: agent_task
title: Work
contracts:
  response: decision_envelope
routes:
  done:
    to: done
    description: Work finished.
---

Complete the task.
";

const DONE_MD: &str = "\
---
type: exit
title: Done
config:
  result:
    name: completed
    outcome: success
---
";

const FAILED_MD: &str = "\
---
type: exit
title: Failed
config:
  result:
    name: blocked
    outcome: failure
---
";

#[test]
fn okf_routes_without_description_round_trip_without_emitting_empty_key() {
    let files = BTreeMap::from([
        ("flow.md".to_string(), FLOW_MD.to_string()),
        ("start.md".to_string(), START_MD.to_string()),
        ("check.md".to_string(), CHECK_MD.to_string()),
        ("decide.md".to_string(), DECIDE_MD.to_string()),
        ("fan.md".to_string(), FAN_MD.to_string()),
        ("work.md".to_string(), WORK_MD.to_string()),
        ("done.md".to_string(), DONE_MD.to_string()),
        ("failed.md".to_string(), FAILED_MD.to_string()),
    ]);

    let flow = assemble_flow_files(&files).expect("assemble OKF files with omitted descriptions");
    let rendered = render_flow_files(&flow).expect("render OKF files");

    for file_name in ["start.md", "check.md", "decide.md", "fan.md"] {
        assert!(
            !rendered[file_name].contains("description:"),
            "{file_name} should not emit an empty description key:\n{}",
            rendered[file_name]
        );
    }
    assert!(
        rendered["work.md"].contains("description: Work finished.\n"),
        "agent_task route description must be preserved:\n{}",
        rendered["work.md"]
    );
    assert_eq!(
        assemble_flow_files(&rendered).expect("re-assemble rendered OKF files"),
        flow
    );

    // Directory write-back preserves omitted descriptions and leaves files untouched on repeat save.
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("flow");
    write_flow_dir(&dir, &flow).expect("write flow dir");
    assert_eq!(read_flow_dir(&dir).expect("read flow dir"), flow);
    let rewritten = write_flow_dir(&dir, &flow).expect("rewrite unchanged flow dir");
    assert!(rewritten.is_empty(), "expected no rewrites: {rewritten:?}");

    // Preview payload validates cleanly and omits empty route descriptions from canonical flow JSON.
    let preview = flow_preview_payload(&flow, json!({}));
    assert_eq!(preview["status"], json!("ok"));
    assert!(preview["flow"]["nodes"]["start"]["routes"]["next"]
        .get("description")
        .is_none());
}

#[test]
fn okf_agent_task_and_human_gate_still_require_route_description() {
    for (file_name, content) in [
        (
            "work.md",
            "---\ntype: agent_task\ntitle: Work\ncontracts:\n  response: decision_envelope\nroutes:\n  done:\n    to: done\n---\n\nDo work.\n",
        ),
        (
            "work.md",
            "---\ntype: human_gate\ntitle: Gate\nroutes:\n  done:\n    to: done\n---\n\nApprove?\n",
        ),
    ] {
        let files = BTreeMap::from([
            ("flow.md".to_string(), FLOW_MD.to_string()),
            (
                "start.md".to_string(),
                "---\ntype: start\nroutes:\n  next:\n    to: work\n---\n".to_string(),
            ),
            (file_name.to_string(), content.to_string()),
            ("done.md".to_string(), DONE_MD.to_string()),
        ]);
        let err = assemble_flow_files(&files).expect_err("missing route description should fail");
        assert!(
            err.diagnostics()
                .iter()
                .any(|d| d.rule_id == "route_description"),
            "expected route_description diagnostic, got: {err:?}"
        );
    }
}

#[test]
fn okf_route_clears_context_and_tristate_exit_result_summary_round_trip() {
    let work_md = "\
---
type: agent_task
title: Work
contracts:
  response: decision_envelope
routes:
  retry:
    to: work
    description: Try again with cleared review state.
    clears_context:
    - context.review.summary
    - context.review.required_changes
  done:
    to: done
    description: Work finished.
  blocked:
    to: failed
    description: Cannot finish.
---

Complete the task.
";
    let done_md = "\
---
type: exit
title: Done
config:
  result:
    name: completed
    outcome: success
  result_summary: false
---
";
    let failed_md = "\
---
type: exit
title: Failed
config:
  result:
    name: blocked
    outcome: failure
  result_summary: true
---

Explain what blocked the run.
";
    let default_exit_md = "\
---
type: exit
title: Unmet
config:
  result:
    name: unmet
    outcome: failure
---
";
    let files = BTreeMap::from([
        ("flow.md".to_string(), FLOW_MD.to_string()),
        (
            "start.md".to_string(),
            "---\ntype: start\ntitle: Start\nroutes:\n  next:\n    to: work\n---\n".to_string(),
        ),
        ("work.md".to_string(), work_md.to_string()),
        ("done.md".to_string(), done_md.to_string()),
        ("failed.md".to_string(), failed_md.to_string()),
        ("unmet.md".to_string(), default_exit_md.to_string()),
    ]);
    let mut files = files;
    files.insert(
        "work.md".to_string(),
        work_md.replace(
            "  blocked:\n    to: failed\n    description: Cannot finish.\n",
            "  blocked:\n    to: failed\n    description: Cannot finish.\n  unmet:\n    to: unmet\n    description: Goal unmet.\n",
        ),
    );

    let flow = assemble_flow_files(&files).expect("assemble flow");
    assert_eq!(
        flow.nodes["work"].routes["retry"].clears_context,
        vec![
            "context.review.summary".to_string(),
            "context.review.required_changes".to_string()
        ]
    );
    assert!(flow.nodes["work"].routes["done"].clears_context.is_empty());

    let rendered = render_flow_files(&flow).expect("render flow");
    assert!(
        rendered["work.md"].contains("clears_context:\n"),
        "non-empty clears_context must serialize:\n{}",
        rendered["work.md"]
    );
    assert!(
        !rendered["start.md"].contains("clears_context"),
        "empty clears_context must be omitted:\n{}",
        rendered["start.md"]
    );
    assert!(
        rendered["done.md"].contains("result_summary: false\n"),
        "{}",
        rendered["done.md"]
    );
    assert!(
        rendered["failed.md"].contains("result_summary: true\n"),
        "{}",
        rendered["failed.md"]
    );
    assert!(
        !rendered["unmet.md"].contains("result_summary"),
        "omitted result_summary must stay omitted:\n{}",
        rendered["unmet.md"]
    );
    assert_eq!(
        assemble_flow_files(&rendered).expect("re-assemble rendered flow"),
        flow
    );
}
