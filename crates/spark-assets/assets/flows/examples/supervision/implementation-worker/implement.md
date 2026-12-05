---
type: agent_task
title: Implement
role: author
runtime:
  session: implementer
  max_visits: 5
contracts:
  reads_context:
  - context.request.summary
  - context.request.target_paths
  - context.request.acceptance_criteria
  - context.review.summary
  - context.review.required_changes
  - context.review.blockers
  writes_context:
  - context.implementation.summary
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: Implementation cannot complete without unavailable input or authority; record the blocker and its evidence in notes.
  done:
    to: review
    description: The repository change is implemented, validated, and summarized in context.implementation.summary for review.
  unfinished:
    to: implement
    description: Required implementation work remains and can be continued in the same session.
---

Attempt the repository change needed to satisfy `context.request.summary`, honoring `context.request.target_paths` and `context.request.acceptance_criteria` when present. If carryover context includes review feedback or required changes, address them directly in this pass. Validate the result, write a concise summary of what changed and how it was verified to `context.implementation.summary`, and choose `done`.
