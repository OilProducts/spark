---
type: agent_task
title: Verify Diagnosis
model_profile: review
runtime:
  isolated: true
contracts:
  reads_context:
  - context.request.run_id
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

Try to disprove each critical claim independently. Cite what you reproduced or inspected directly (strong evidence) or traced through the source (medium). Accept a claim only when that evidence suffices. Reports and a lack of observed failures are weak evidence. Keep any check you cannot substantiate open. Recheck the evidence for contested findings. Withdraw those it disproves and never raise them again. Uphold the others only with evidence of your own.

Under review: a run diagnosis for `context.request.run_id`. Try to refute `context.retro.diagnosis` and `context.retro.evidence` without changing any files by checking the target run via `spark run get <run_id>`, `spark run checkpoint <run_id>`, `spark run journal <run_id>`, and `spark run transcript <run_id>` (pass `context.request.run_id` explicitly, since `SPARK_RUN_ID` is this retrospective run) alongside the on-disk `logs/` and `artifacts/` under `context.retro.run_dir`: re-read the cited events, transcripts, and logs, check the claimed triggering node actually precedes the casualties, and look for an earlier cause the diagnosis skipped. Choose `verified` only when the diagnosis survives with evidence anchored in the run's recorded state and artifacts. Otherwise choose `gaps` and set `context_updates` for `context.review.required_changes` describing precisely what is unproven, contradicted, or unexamined. If `context.review.contested` is present, it lists earlier findings the author contests, each with its evidence; re-check each one. Choose `blocked` only when you cannot perform the verification at all.
