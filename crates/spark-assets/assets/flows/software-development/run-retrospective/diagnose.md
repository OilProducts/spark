---
type: agent_task
title: Diagnose Run
model_profile: authoring
runtime:
  session: diagnostician
  max_visits: 4
contracts:
  reads_context:
  - context.request.run_id
  - context.retro.run_dir
  - context.review.required_changes
  writes_context:
  - context.review.contested
  - context.retro.diagnosis
  - context.retro.evidence
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: The run cannot be diagnosed without unavailable artifacts or authority; record the blocker and its evidence in notes.
  ready_for_review:
    to: verify_diagnosis
    description: The diagnosis and artifact evidence are complete enough for independent verification.
  unfinished:
    to: diagnose
    description: Required diagnosis work remains and can be continued in the same session.
---

When you receive review findings, fix each substantiated issue within scope. Contest a finding that conflicts with the goals, expands scope or describes an unreachable failure, citing a requirement, file and line, or reproducible result. Ask the run's owner when intent is unclear or requirements conflict. Keep each finding’s severity and the original requirements intact.

Diagnose run `context.request.run_id` (whose on-disk files live at `context.retro.run_dir`) without changing any files. Pass `<run_id>` explicitly to `spark run get <run_id>`, `spark run checkpoint <run_id>`, `spark run journal <run_id>`, and `spark run transcript <run_id>` (do not omit `<run_id>`, because `SPARK_RUN_ID` in this session is the retrospective run itself), and read on-disk files under `logs/` (per-execution `prompt.md`, `response.md`, `status.json` under `logs/<node>/executions/`, plus `logs/<node>/tool_output.txt`) and `artifacts/` inside `context.retro.run_dir` to reconstruct what the run was asked to do, what each node actually did, and where the outcome diverged from intent. Classify the failure honestly: prompt gap (the node was instructed badly), contract violation (the node answered outside its envelope or context contract), flow design (the graph routed or looped wrongly), environment or validation flakiness, or a runtime defect — and distinguish the triggering node from downstream casualties. If `context.review.required_changes` is present, it lists gaps a verifier found in your previous diagnosis; resolve each one. Record any findings you contest, each with its evidence, in `context.review.contested` (or set it to null when you contest nothing). Cite evidence by `spark run` command output or artifact file path and content, not by summary. Choose `ready_for_review` when the diagnosis is complete enough for independent verification, recording any caveats honestly, with `context_updates` setting `context.retro.diagnosis` (what went wrong and why, with the failure class), and `context.retro.evidence` (the evidence citations supporting it).
