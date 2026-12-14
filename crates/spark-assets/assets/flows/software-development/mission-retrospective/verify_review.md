---
type: agent_task
title: Verify Review
model_profile: review
runtime:
  isolated: true
contracts:
  reads_context:
  - context.request.mission_id
  - internal.runs_dir
  - context.retro.assessment
  - context.retro.evidence
  - context.review.contested
  writes_context:
  - context.review.required_changes
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: Verification cannot be performed without unavailable records or authority; record the blocker and its evidence in notes.
  gaps:
    to: review_mission
    description: Verification found material factual errors, unsupported conclusions, or omitted failures; record each gap and the evidence needed to resolve it.
  verified:
    to: recommend
    description: The core chronology, counts, and findings survive refutation with verified evidence.
    clears_context:
    - context.review.required_changes
    - context.review.contested
---

Try to disprove each critical claim independently. Cite what you reproduced or inspected directly (strong evidence) or traced through the source (medium). Accept a claim only when that evidence suffices. Reports and a lack of observed failures are weak evidence. Keep any check you cannot substantiate open. Recheck the evidence for contested findings. Withdraw those it disproves and never raise them again. Uphold the others only with evidence of your own.

Under review: a mission retrospective for `context.request.mission_id`. Try to refute `context.retro.assessment` and `context.retro.evidence` against the mission record (`spark mission get`, with `--project` from `spark mission list --all-projects` when the mission is in another project), its full conversation (`spark conversation read`, following `older_cursor` with `--before` until no older turns remain), its child runs (`spark run get`, `spark run checkpoint`, `spark run journal`, `spark run artifacts`, and their on-disk `logs/` and `artifacts/` under `internal.runs_dir`), and the repository without changing any files. Treat the mission record's run roster and inbox cursors as summary data and check delivered events against conversation turns; a claim resting on event details neither the CLI nor the run records expose is a gap unless the assessment records it as one. Re-check cited run counts, statuses, and commit hashes; verify that claimed root causes actually precede downstream casualties; test whether any item claimed as covered was silently missed or weakened; and look for major failures, churn, or playbook/flow defects the review overlooked.

If `context.review.contested` is present, it lists earlier findings the author contests, each with its evidence; re-check each one. Apply a materiality bar when deciding between `verified` and `gaps`: choose `gaps` only for material factual errors, unsupported or contradicted conclusions, misattributed root causes, or major omitted failures or scope gaps that would change the takeaway or recommendations. Do not bounce for minor timing subdivisions, secondary wording polish, or low-impact caveats once the core chronology, counts, and findings hold up — record minor nuances in `notes` and choose `verified`. When choosing `gaps`, set `context.review.required_changes` describing precisely each material gap and what evidence resolves it. Choose `blocked` only when you cannot perform the verification at all.
