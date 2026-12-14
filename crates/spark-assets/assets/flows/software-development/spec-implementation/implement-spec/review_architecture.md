---
type: agent_task
title: Review Architecture
model_profile: review
runtime:
  isolated: true
  workdir_from: context.workspace.path
contracts:
  reads_context:
  - context.spec.path
  - context.spec.requirements
  - context.spec.architecture
  - context.review.summary
  - context.review.required_changes
  - context.review.contested
  writes_context:
  - context.review.summary
  - context.review.required_changes
  response: decision_envelope
routes:
  approved:
    to: plan_milestones
    description: Requirements and architecture accurately cover the spec, fit the codebase cleanly, and are ready for milestone planning.
    clears_context:
    - context.review.summary
    - context.review.required_changes
    - context.review.contested
  revise:
    to: design_architecture
    description: The review found concrete gaps, contradictions, or unnecessary complexity in requirements or architecture requiring revision.
  blocked:
    to: failed
    description: The review cannot be completed due to missing input, authority, or an unresolvable spec contradiction; record the blocker and evidence in notes.
---

Try to disprove each critical claim independently. Cite what you reproduced or inspected directly (strong evidence) or traced through the source (medium). Accept a claim only when that evidence suffices. Reports and a lack of observed failures are weak evidence. Keep any check you cannot substantiate open. Recheck the evidence for contested findings. Withdraw those it disproves and never raise them again. Uphold the others only with evidence of your own.

Read `context.spec.path` and inspect the repository in the current working directory directly to verify `context.spec.requirements` and `context.spec.architecture`. Do not edit repository files.

Verify the design on three axes:

1. **Spec fidelity:** Every requirement, invariant, and constraint in `context.spec.path` is accurately captured in `context.spec.requirements` and addressed in `context.spec.architecture`, with no quiet scope cuts, invented requirements, or unresolved contradictions.
2. **Codebase grounding and simplicity:** Referenced paths, APIs, and integration points match the actual repository, and the design prefers the simplest clean mechanism over speculative abstractions or workarounds.
3. **Risk and verification coverage:** Trust boundaries, failure modes, edge cases, and the verification strategy are concrete and testable.

Re-check any `context.review.contested` entries from the author against the spec and codebase. When prior `context.review.summary` or `context.review.required_changes` is present, verify those fixes and do not reverse an earlier review direction unless it causes a concrete defect or violates the spec.

For `revise`, set `context.review.summary` (concise verdict with evidence) and `context.review.required_changes` (actionable defects citing spec sections or codebase paths and the outcome needed). Choose `approved` when no blocking issues remain. Choose `blocked` only when you cannot complete the review or a genuine spec contradiction requires human judgment; finding design defects is `revise`, not `blocked`.
