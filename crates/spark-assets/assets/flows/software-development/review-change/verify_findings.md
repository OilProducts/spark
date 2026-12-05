---
type: agent_task
title: Verify Findings
role: adversarial-reviewer
contracts:
  reads_context:
  - context.findings.list
  - context.findings.scope
  writes_context:
  - context.findings.confirmed
  - context.findings.rejected
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: Finding verification cannot be performed; record the blocker and its evidence in notes.
  done:
    to: report
    description: All candidate findings have been verified or refuted and recorded.
---

Under review: a code review. Try to refute every finding in `context.findings.list` against the repository without modifying any files: re-derive the failure scenario, check whether guards or callers the reviewer missed make it unreachable, and confirm the cited code actually behaves as claimed. Drop findings you refute and findings you cannot verify. Do not add new findings. Choose `done` when verification is complete, with `context_updates` setting `context.findings.confirmed` (the surviving findings, most severe first, each with its verified failure scenario and final evidence grade) and `context.findings.rejected` (refuted findings with the refutation, so the reviewer's misses are auditable).
