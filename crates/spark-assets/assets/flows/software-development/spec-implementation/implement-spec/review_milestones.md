---
type: agent_task
title: Review Milestones
model_profile: review
runtime:
  isolated: true
  workdir_from: context.workspace.path
contracts:
  reads_context:
  - context.spec.path
  - context.spec.requirements
  - context.spec.architecture
  - context.spec.milestones
  - context.spec.milestone_results
  - context.review.summary
  - context.review.required_changes
  - context.review.contested
  writes_context:
  - context.review.summary
  - context.review.required_changes
  response: decision_envelope
routes:
  approved:
    to: run_milestones
    description: The milestone plan covers all in-scope requirements cleanly with a valid DAG and testable acceptance criteria.
    clears_context:
    - context.review.summary
    - context.review.required_changes
    - context.review.contested
  revise:
    to: plan_milestones
    description: The milestone plan has missing coverage, invalid dependencies, or weak acceptance criteria requiring revision.
  blocked:
    to: failed
    description: The review cannot be completed due to missing input, authority, or a spec contradiction; record the blocker and evidence in notes.
---

Try to disprove each critical claim independently. Cite what you reproduced or inspected directly (strong evidence) or traced through the source (medium). Accept a claim only when that evidence suffices. Reports and a lack of observed failures are weak evidence. Keep any check you cannot substantiate open. Recheck the evidence for contested findings. Withdraw those it disproves and never raise them again. Uphold the others only with evidence of your own.

Verify `context.spec.milestones` independently against `context.spec.path`, `context.spec.requirements`, `context.spec.architecture`, and the repository (plus `context.spec.milestone_results` and git history on follow-up passes). Do not edit repository files.

Check the milestone plan on three axes:

1. **Schema and DAG validity:** `context.spec.milestones` is a JSON array where every entry has non-empty unique `id`, `title`, `objective`, `requirement_ids`, `acceptance_criteria`, `target_paths`, and `depends_on`. Every ID in `depends_on` must exist in the same `context.spec.milestones` array with no duplicates, self-dependencies, or cycles.
2. **Complete, coherent coverage:** Every in-scope requirement (or every remaining conformance gap on a follow-up pass) is covered without quiet drops, overlapping ownership, or broken ordering between milestones.
3. **Boundedness and testability:** Each milestone is sized for one clean implementation-review-validation cycle and states concrete, observable acceptance criteria.

Re-check any `context.review.contested` entries from the planner with evidence. When prior `context.review.summary` or `context.review.required_changes` is present, verify those fixes and do not reverse an earlier review direction unless it causes a concrete defect or violates the spec.

For `revise`, set `context.review.summary` and actionable `context.review.required_changes`. Choose `approved` when the plan is ready to execute. Choose `blocked` only when you cannot complete the review or human judgment is needed; finding plan defects is `revise`, not `blocked`.
