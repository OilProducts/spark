---
type: agent_task
title: Verify Repair Plan
model_profile: review
runtime:
  isolated: true
contracts:
  reads_context:
  - context.request.objective
  - context.investigation.summary
  - context.investigation.root_cause
  - context.investigation.evidence
  - context.plan.objective
  - context.plan.validation_command
  - context.review.contested
  writes_context:
  - context.review.required_changes
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: Verification cannot be performed without unavailable input or authority; record the blocker and its evidence in notes.
  gaps:
    to: propose_plan
    description: Verification found unproven, contradicted, or missing plan details; record each gap and the evidence needed to resolve it.
  verified:
    to: done
    description: The repair plan survives refutation and is ready for an implementer to execute.
    clears_context:
    - context.review.required_changes
    - context.review.contested
---

Try to disprove each critical claim independently. Cite what you reproduced or inspected directly (strong evidence) or traced through the source (medium). Accept a claim only when that evidence suffices. Reports and a lack of observed failures are weak evidence. Keep any check you cannot substantiate open. Recheck the evidence for contested findings. Withdraw those it disproves and never raise them again. Uphold the others only with evidence of your own.

Under review: a repair plan. Try to refute `context.plan.objective` and `context.plan.validation_command` against the verified diagnosis (`context.investigation.summary`, `context.investigation.root_cause`, `context.investigation.evidence`) and the repository without changing any files. Check that the plan fixes the root cause rather than a symptom, that its target paths cover every affected surface, that its acceptance criteria include a regression check reproducing the original defect, that it does not break compatibility or callers it does not mention, that it is the smallest coherent fix, and that the validation command exists and exercises the change. Choose `verified` only when the plan survives refutation and an implementer could execute it without reading this run. Otherwise choose `gaps` and set `context_updates` for `context.review.required_changes` describing precisely what is wrong, missing, or unproven so the planner can revise the plan. If `context.review.contested` is present, it lists earlier findings the author contests, each with its evidence; re-check each one. Choose `blocked` only when you cannot perform the verification at all.
