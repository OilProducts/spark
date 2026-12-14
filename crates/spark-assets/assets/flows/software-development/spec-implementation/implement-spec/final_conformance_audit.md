---
type: agent_task
title: Final Conformance Audit
model_profile: review
runtime:
  isolated: true
  workdir_from: context.workspace.path
  max_visits: 4
contracts:
  reads_context:
  - context.workspace.base_commit
  - context.spec.path
  - context.spec.requirements
  - context.spec.architecture
  - context.spec.milestone_results
  - context.request.validation_command
  writes_context:
  - context.review.summary
  - context.review.required_changes
  response: decision_envelope
routes:
  complete:
    to: cleanup_workspace
    description: The cumulative implementation conforms to the spec and architecture, passes verification, and is clean and ready for workspace cleanup.
    clears_context:
    - context.review.summary
    - context.review.required_changes
    - context.review.contested
  extend:
    to: plan_milestones
    description: Concrete conformance gaps or cross-milestone defects remain and require bounded follow-up milestones.
  blocked:
    to: failed
    description: Conformance cannot be verified or a genuine spec contradiction requires human judgment; record the blocker and evidence in notes.
---

Try to disprove each critical claim independently. Cite what you reproduced or inspected directly (strong evidence) or traced through the source (medium). Accept a claim only when that evidence suffices. Reports and a lack of observed failures are weak evidence. Keep any check you cannot substantiate open. Recheck the evidence for contested findings. Withdraw those it disproves and never raise them again. Uphold the others only with evidence of your own.

Audit the full cumulative implementation in the isolated worktree (`git diff context.workspace.base_commit..HEAD` and `git log context.workspace.base_commit..HEAD`) against `context.spec.path`, `context.spec.requirements`, `context.spec.architecture`, and `context.spec.milestone_results`. Do not edit files, stage, or commit.

Verify directly in the repository rather than trusting milestone summaries:

1. **End-to-end spec conformance:** Every in-scope requirement and constraint is satisfied on the real execution path, with no missing behaviors, placeholder stubs, or broken cross-milestone wiring.
2. **Verification and hygiene:** `git status --porcelain` is clean, the cumulative verification suite passes (including `context.request.validation_command` when provided and non-empty), and no unintended edits or temporary artifacts were committed.
3. **Conceptual coherence:** Cross-milestone boundaries are clean, without accumulated workarounds or dead scaffolding.

Choose `complete` only when all requirements are verified against the cumulative diff and checks pass. Choose `extend` when concrete conformance gaps or integration defects remain; write `context.review.summary` and actionable `context.review.required_changes` naming each gap, its evidence, and the outcome needed for follow-up milestone planning. Choose `blocked` only when you cannot verify conformance or human judgment is required; finding implementation gaps is `extend`, not `blocked`.
