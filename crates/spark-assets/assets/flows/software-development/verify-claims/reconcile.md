---
type: agent_task
title: Reconcile with the Original List
model_profile: review
runtime:
  isolated: true
contracts:
  reads_context:
  - context.request.claims
  - context.request.target
  - context.verification.draft
  writes_context:
  - context.verification.report
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: The original list cannot be recovered for comparison. Explain the gap.
  done:
    to: done
    description: The report accounts for the complete list, including contradictions and untested items.
---

Try to disprove each critical claim independently. Cite what you reproduced or inspected directly (strong evidence) or traced through the source (medium). Accept a claim only when that evidence suffices. Reports and a lack of observed failures are weak evidence. Keep any check you cannot substantiate open.

Compare `context.verification.draft` with the original `context.request.claims` one item at a time. Check the identity of `context.request.target` or the current checkout if omitted. Verify the cited evidence yourself without changing any files or live state. Check for skipped, combined or inverted claims. When a target or observation is unavailable, mark the affected items `untested` and say why.

Set `context.verification.report` to the checked target, the complete list in source order with each ID, proposition, verdict (`supported`, `contradicted` or `untested`), reason and evidence, and totals that reconcile. Put any incidental findings after the list. A contradiction is a completed check.
