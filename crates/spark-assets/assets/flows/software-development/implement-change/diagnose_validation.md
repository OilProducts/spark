---
type: agent_task
title: Diagnose Validation
model_profile: review
runtime:
  isolated: true
  max_visits: 3
contracts:
  reads_context:
  - context.workspace.path
  - context.task.objective
  - context.task.validation_command
  - context.validation.command_exit_code
  - context.validation.command_output
  writes_context:
  - context.review.summary
  - context.review.required_changes
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: Validation diagnosis cannot be completed without unavailable input or authority; record the blocker and its evidence in notes.
  done:
    to: implement
    description: The validation failure is localized with actionable fix guidance for the implementer.
---

Try to disprove each critical claim independently. Cite what you reproduced or inspected directly (strong evidence) or traced through the source (medium). Accept a claim only when that evidence suffices. Reports and a lack of observed failures are weak evidence. Keep any check you cannot substantiate open.

The deterministic validation gate just failed for the implementation in the isolated worktree at `context.workspace.path`. `context.task.validation_command` is the gate command, `context.validation.command_output` holds the tail of its log, and `context.validation.command_exit_code` the validation command's own exit status. Your job is to translate that failure into the minimal fix guidance the implementer needs; you have no authority to judge the gate green — it reruns deterministically after the next implementation attempt. Diagnose with deterministic evidence: rerun the narrowest failing check inside the worktree to confirm the failure and localize it. Distinguish a failure caused by the implementation from an environmental or flaky failure: for implementation failures, name the concrete defect and the smallest change that fixes it; for failures you can show are environmental or nondeterministic (rerun the failing check in isolation to demonstrate it), say so explicitly and direct the implementer to verify and, when the cause is in the repository, stabilize it rather than change unrelated code. This node may read files and run commands in the worktree but must not edit files, stage, or commit. Set `context_updates` for `context.review.summary` (concise diagnosis with evidence basis) and `context.review.required_changes` (a minimal, actionable fix prompt). Choose `done` once the diagnosis is recorded.
