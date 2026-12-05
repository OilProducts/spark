---
type: agent_task
title: Review Docs
contracts:
  writes_context:
  - context.review.branch_findings
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: Documentation review cannot complete without unavailable input or authority; record the blocker in notes.
  done:
    to: fan_in
    description: Documentation review is complete and its findings are written to context.review.branch_findings.
---

Review documentation updates and write your findings to `context.review.branch_findings`.
