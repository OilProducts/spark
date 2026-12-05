---
type: agent_task
title: Verify Diagnosis
role: adversarial-reviewer
contracts:
  reads_context:
  - context.retro.run_dir
  - context.retro.diagnosis
  - context.retro.evidence
  - context.review.contested
  writes_context:
  - context.review.required_changes
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: Verification cannot be performed without unavailable artifacts or authority; record the blocker and its evidence in notes.
  gaps:
    to: diagnose
    description: Verification found unproven, contradicted, or missing diagnosis claims; record each gap and the evidence needed to resolve it.
  verified:
    to: recommend
    description: The diagnosis survives refutation with evidence anchored in the run artifacts.
    clears_context:
    - context.review.required_changes
    - context.review.contested
---

Under review: a run diagnosis. Try to refute `context.retro.diagnosis` and `context.retro.evidence` against the artifacts under `context.retro.run_dir` without changing any files: re-read the cited events and logs, check the claimed triggering node actually precedes the casualties, and look for an earlier cause the diagnosis skipped. Choose `verified` only when the diagnosis survives with evidence anchored in the artifacts. Otherwise choose `gaps` and set `context_updates` for `context.review.required_changes` describing precisely what is unproven, contradicted, or unexamined. If `context.review.contested` is present, it lists earlier findings the author contests, each with its evidence; re-check each one. Choose `blocked` only when you cannot perform the verification at all.
