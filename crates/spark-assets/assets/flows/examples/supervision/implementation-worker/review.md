---
type: agent_task
title: Review
model_profile: review
runtime:
  isolated: true
  max_visits: 5
contracts:
  reads_context:
  - context.request.summary
  - context.request.target_paths
  - context.request.acceptance_criteria
  - context.implementation.summary
  writes_context:
  - context.review.summary
  - context.review.required_changes
  - context.review.blockers
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: Review cannot complete without unavailable input or authority; record the blocker and its evidence in notes.
  fix:
    to: implement
    description: Review found concrete defects requiring another implementation pass; record actionable findings.
  ready:
    to: done
    description: Review is complete with no blocking issues; record the verdict in context.review.summary.
    clears_context:
    - context.review.required_changes
    - context.review.blockers
---

Try to disprove each critical claim independently. Cite what you reproduced or inspected directly (strong evidence) or traced through the source (medium). Accept a claim only when that evidence suffices. Reports and a lack of observed failures are weak evidence. Keep any check you cannot substantiate open.

Review the implementation for correctness, validation coverage, and remaining issues against `context.request.summary`, `context.request.target_paths`, and `context.request.acceptance_criteria` when present.

- Choose `ready` only when the change is ready, setting `context.review.summary` to a concise approval verdict.
- Otherwise choose `fix`, setting `context.review.summary`, `context.review.required_changes`, and `context.review.blockers` with actionable findings.
- Choose `blocked` only when you cannot perform the review at all.
