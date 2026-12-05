---
type: agent_task
title: Summarize Success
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
    description: Success summarization cannot complete without unavailable input or authority; record the blocker in notes.
  done:
    to: done
    description: The child result and surfaced worker evidence are summarized.
---

Summarize what child run `stack.child.run_id` accomplished (status `stack.child.status`, outcome `stack.child.outcome`), using `context.worker.summary` and `context.worker.review_summary` to report what changed and what evidence supports the result.
