---
type: agent_task
title: Verify Investigation
role: adversarial-reviewer
contracts:
  reads_context:
  - context.request.objective
  - context.investigation.summary
  - context.investigation.root_cause
  - context.investigation.evidence
  - context.review.contested
  writes_context:
  - context.review.required_changes
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: Verification cannot be performed without unavailable input or authority; record the blocker and its evidence in notes.
  gaps:
    to: investigate
    description: Verification found unproven, contradicted, or missing claims; record each gap and the evidence needed to resolve it.
  verified:
    to: propose_plan
    description: The diagnosis survives refutation and the root cause is established.
    clears_context:
    - context.review.required_changes
    - context.review.contested
---

Under review: a bug investigation. Try to refute `context.investigation.summary`, `context.investigation.root_cause`, and `context.investigation.evidence` against the repository without changing any files. Re-run or independently reproduce the cited evidence where practical; check that the claimed root cause is on the real execution path of the reported defect and not merely nearby suspicious code; look for alternative causes the investigation did not rule out. Refute a diagnosis that stops at a missing piece or difference in a separate implementation of something the codebase already does elsewhere: the root cause is the duplication, and the diagnosis must name it. Choose `verified` only when the diagnosis survives refutation and the root cause is established. Otherwise choose `gaps` and set `context_updates` for `context.review.required_changes` describing precisely what is unproven, contradicted, or unexamined so the investigator can close the gaps. If `context.review.contested` is present, it lists earlier findings the author contests, each with its evidence; re-check each one. Choose `blocked` only when you cannot perform the verification at all.
