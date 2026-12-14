---
type: agent_task
title: Review
model_profile: review
runtime:
  isolated: true
  workdir_from: context.workspace.path
contracts:
  reads_context:
  - context.workspace.base_commit
  - context.spec.path
  - context.spec.architecture
  - context.request.validation_command
  - context.milestone.id
  - context.milestone.title
  - context.milestone.objective
  - context.milestone.requirement_ids
  - context.milestone.acceptance_criteria
  - context.milestone.target_paths
  - context.milestone.dependency_outputs
  - context.milestone.summary
  - context.validation.command
  - context.review.summary
  - context.review.required_changes
  - context.review.contested
  writes_context:
  - context.review.summary
  - context.review.required_changes
  response: decision_envelope
routes:
  ready:
    to: validate
    description: The milestone is correct, conceptually clean, properly scoped, and ready for the validation gate.
    clears_context:
    - context.review.summary
    - context.review.required_changes
    - context.review.contested
  fix:
    to: implement
    description: The review found blocking defects in correctness, acceptance criteria, architecture, simplicity, or scope requiring another implementation pass.
    clears_context:
    - context.validation.command_exit_code
    - context.validation.command_output
  blocked:
    to: failed
    description: The review cannot be completed without unavailable input, authority, or resolution of a spec contradiction; record the blocker and evidence in notes.
---

Try to disprove each critical claim independently. Cite what you reproduced or inspected directly (strong evidence) or traced through the source (medium). Accept a claim only when that evidence suffices. Reports and a lack of observed failures are weak evidence. Keep any check you cannot substantiate open. Recheck the evidence for contested findings. Withdraw those it disproves and never raise them again. Uphold the others only with evidence of your own.

Review the committed changes for milestone `context.milestone.id` (`context.milestone.title`) at HEAD in the current working directory (isolated worktree). Inspect `git log context.workspace.base_commit..HEAD`, the milestone's commits (accounting for prior milestone commits in `context.milestone.dependency_outputs`), and the actual modified files. Verify there are no uncommitted or untracked changes and HEAD is unchanged after your checks.

Evaluate the milestone against `context.spec.path`, `context.spec.architecture`, and its `objective`, `requirement_ids`, `acceptance_criteria`, and `target_paths` on four axes:

1. **Correctness and acceptance criteria:** Every milestone requirement and acceptance criterion works on the real execution path, not only through bypass mocks or dead helpers, and `context.validation.command` honestly exercises the touched behavior (matching `context.request.validation_command` verbatim when supplied).
2. **Architecture and conceptual simplicity:** Implementation aligns with `context.spec.architecture` and keeps the design clean rather than bolting on special-case workarounds.
3. **Scope discipline:** Every touched file and behavior change is earned by this milestone, with no unrelated refactors or premature work from later milestones.
4. **Regressions:** Check callers, invariants, error handling, and prior milestone behavior along touched paths.

To block on a defect, name what reaches it in real use and what breaks. Re-check any `context.review.contested` entries from the author with evidence.

When `context.review.required_changes` or `context.review.summary` is present from an earlier review pass, verify those fixes and check for regressions they introduced. Do not reverse a design direction requested by an earlier review pass unless it causes a concrete defect in real use or violates the spec or milestone requirements.

This node may read files and run commands in the worktree, but must not edit files, stage, or commit. For `fix`, set `context.review.summary` (concise verdict with evidence) and `context.review.required_changes` (actionable findings: each defect, what reaches it, and the outcome needed). Choose `ready` once no blocking issues remain. Choose `blocked` only when you cannot complete the review or human judgment is needed; finding defects is `fix`, not `blocked`.
