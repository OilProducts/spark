---
type: agent_task
title: Verify Findings
model_profile: review
runtime:
  isolated: true
contracts:
  reads_context:
  - parallel.results
  writes_context:
  - context.findings.confirmed
  - context.findings.rejected
  - context.findings.coverage
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: No lens completed an audit or verification cannot be performed; record the blocker and its evidence in notes.
  done:
    to: report
    description: All lens findings are deduplicated and adversarially verified with coverage recorded.
---

Try to disprove each critical claim independently. Cite what you reproduced or inspected directly (strong evidence) or traced through the source (medium). Accept a claim only when that evidence suffices. Reports and a lack of observed failures are weak evidence. Keep any check you cannot substantiate open.

Under review: a codebase audit. `parallel.results` holds one entry per lens branch (`lens_correctness`, `lens_minimality`, `lens_safety`, `lens_test_gaps`) in declared order; for a `completed` entry whose decision was `done`, `entry.context["context.audit.lens_findings"]` holds that lens's complete findings. A lens whose status is not `completed` (`error`, `terminal_result` or `canceled`), whose decision was `blocked`, or that left `entry.context["context.audit.lens_findings"]` unset audited nothing: never count it as coverage or as a clean result — record its status, its blocker (from `entry.context["context.audit.lens_findings"]` or `entry.error`), and that its surface was not audited. Deduplicate findings that describe one underlying defect, then try to refute each against the repository without changing any files: re-derive the failure scenario, check for guards or callers the lens missed, and confirm the cited code behaves as claimed. Drop findings you refute and findings you cannot verify. Do not add new findings. Choose `done` when verification is complete, with `context_updates` setting `context.findings.confirmed` (surviving findings, most severe first, each with location, verified failure scenario, and final evidence grade), `context.findings.rejected` (refuted findings with the refutation, so misses stay auditable), and `context.findings.coverage` (each lens with its status, and for each lens that was blocked or did not complete, its recorded blocker or `error` and the statement that its surface was not audited). Choose `blocked` when no lens completed a `done` audit or you cannot perform the verification at all.
