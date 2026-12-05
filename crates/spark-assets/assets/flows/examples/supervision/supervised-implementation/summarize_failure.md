---
type: agent_task
title: Summarize Failure
contracts:
  reads_context:
  - context.worker.summary
  - context.worker.review_summary
  - stack.child.run_id
  - stack.child.status
  - stack.child.outcome
  - stack.child.failure_reason
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: Failure summarization cannot complete without unavailable input or authority; record the blocker in notes.
  done:
    to: failed
    description: The child failure, surfaced worker context, and recommended next inspection steps are summarized.
---

Summarize why child run `stack.child.run_id` failed (status `stack.child.status`, outcome `stack.child.outcome`, failure reason `stack.child.failure_reason`), what it attempted (`context.worker.summary`, `context.worker.review_summary`), and what a human should inspect next.
