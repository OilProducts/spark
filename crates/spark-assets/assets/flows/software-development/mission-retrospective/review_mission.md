---
type: agent_task
title: Review Mission
model_profile: authoring
runtime:
  session: retrospective_author
  max_visits: 4
contracts:
  reads_context:
  - context.request.mission_id
  - context.request.focus
  - internal.runs_dir
  - context.review.required_changes
  writes_context:
  - context.review.contested
  - context.retro.assessment
  - context.retro.evidence
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: The mission cannot be reviewed without unavailable records or authority; record the blocker and its evidence in notes.
  ready_for_review:
    to: verify_review
    description: The mission assessment and supporting evidence are complete enough for independent verification.
  unfinished:
    to: review_mission
    description: Required mission review work remains and can be continued in the same session.
---

When you receive review findings, fix each substantiated issue within scope. Contest a finding that conflicts with the goals, expands scope or describes an unreachable failure, citing a requirement, file and line, or reproducible result. Ask the run's owner when intent is unclear or requirements conflict. Keep each finding’s severity and the original requirements intact.

Review how mission `context.request.mission_id` went without changing any files. Read its record with `spark mission get <mission_id>`; when the mission is not in this run's project, find it with `spark mission list --all-projects` and pass that entry's `--project <project_path>`. The record's run roster and inbox cursors are a summary: take delivered events and the chronology from its conversation, read with `spark conversation read <conversation_handle>` and then `--before <older_cursor>` until no older turns remain. Inspect each child run with `spark run get`, `spark run checkpoint`, `spark run journal` and `spark run artifacts`, and its on-disk `logs/` and `artifacts/` (per-node logs, review reports, and merge outcomes) under `internal.runs_dir`, in `<project_id>/runs/<run-id>/` or, for an external runs root, `<project_id>/<run-id>/`. Also read any source reports, playbooks, or merged commits the mission references. Where an event's details are unavailable through these commands or the run records, record that evidence gap instead of inferring it. Choose `blocked` when the mission does not exist. Weight `context.request.focus` when present.

Assess the mission honestly across four areas:
1. **Goal and scope coverage:** Did the mission deliver everything its description and source artifacts asked for? Flag any requirement or finding silently dropped, deferred without justification, or merged without independent verification.
2. **Orchestration and efficiency:** Evaluate batching, review/merge sequencing, budget usage, and failure recovery. Quantify churn and wasted work (failed or canceled runs, visit-limit hits, repeated review loops, stale-branch merge conflicts, or duplicate fixes).
3. **Systemic friction and defects:** Classify concrete problems honestly — playbook or mission-decision mistakes, flow/prompt gaps, validation or environment flakiness, or runtime/CLI defects — distinguishing root causes from downstream casualties.
4. **What worked well:** Briefly note practices or checks that caught real defects or prevented bad merges.

If `context.review.required_changes` is present, it lists gaps an adversarial verifier found in your previous assessment; resolve each one. Record any findings you contest, each with its evidence, in `context.review.contested` (or set it to null when you contest nothing). Cite evidence directly by mission turn or segment ID, run ID, artifact file path, commit hash, and exact counts — never rely on summaries alone. Choose `ready_for_review` when the assessment is complete enough for independent verification, recording any caveats honestly, with `context_updates` setting `context.retro.assessment` (structured findings covering all four areas) and `context.retro.evidence` (the concrete citations supporting each claim).
