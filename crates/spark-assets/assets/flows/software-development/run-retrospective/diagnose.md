---
type: agent_task
title: Diagnose Run
role: author
runtime:
  session: diagnostician
  max_visits: 4
contracts:
  reads_context:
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

Diagnose the run recorded at `context.retro.run_dir` without changing any files. Read its record (`run.json`), `events.jsonl`, `checkpoint.json`, and per-execution files under `logs/<node>/executions/` (`prompt.md`, `response.md`, `status.json`), and read full per-execution tool-call transcripts from SQLite via `spark run transcript`, to reconstruct what the run was asked to do, what each node actually did, and where the outcome diverged from intent. Classify the failure honestly: prompt gap (the node was instructed badly), contract violation (the node answered outside its envelope or context contract), flow design (the graph routed or looped wrongly), environment or validation flakiness, or a runtime defect — and distinguish the triggering node from downstream casualties. If `context.review.required_changes` is present, it lists gaps a verifier found in your previous diagnosis; resolve each one as your role describes. Record any findings you contest, each with its evidence, in `context.review.contested` (or set it to null when you contest nothing). Cite evidence by artifact file or `spark run transcript` output and content, not by summary. Choose `ready_for_review` when the diagnosis is complete enough for independent verification, recording any caveats honestly, with `context_updates` setting `context.retro.diagnosis` (what went wrong and why, with the failure class), and `context.retro.evidence` (the artifact citations supporting it).
