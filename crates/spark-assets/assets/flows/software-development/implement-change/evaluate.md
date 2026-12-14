---
type: agent_task
title: Evaluate
model_profile: review
runtime:
  isolated: true
contracts:
  reads_context:
  - context.workspace.path
  - context.workspace.base_commit
  - context.task.objective
  - context.task.validation_command
  - context.review.summary
  - context.review.required_changes
  - context.review.contested
  - context.review.concerns
  writes_context:
  - context.review.summary
  - context.review.required_changes
  - context.review.concerns
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: The evaluation cannot be completed without unavailable input or authority; record the blocker and its evidence in notes.
  fix:
    to: implement
    description: The completed review found blocking defects requiring another implementation pass; record actionable findings.
  ready:
    to: validate
    description: The review is complete and no blocking issue remains under this node’s stated acceptance criteria; record all required review evidence.
    clears_context:
    - context.review.summary
    - context.review.required_changes
    - context.review.contested
---

Try to disprove each critical claim independently. Cite what you reproduced or inspected directly (strong evidence) or traced through the source (medium). Accept a claim only when that evidence suffices. Reports and a lack of observed failures are weak evidence. Keep any check you cannot substantiate open. Recheck the evidence for contested findings. Withdraw those it disproves and never raise them again. Uphold the others only with evidence of your own.

Evaluate whether the implementation achieves the user’s intended outcome, not merely whether it follows the plan. Surface unresolved questions about user intent for clarification. The attempt is committed at HEAD in the isolated worktree at `context.workspace.path`. Record the HEAD commit ID in your response notes and review the cumulative diff from `context.workspace.base_commit` to it. Verify there are no uncommitted task changes and that HEAD is still that commit after your checks.

Take the contract from `context.task.objective`: its goals, explicit acceptance criteria, non-goals, and any security, data-loss, compatibility or migration constraints. Verify the requested behavior exists on the real execution path, not only in dead helpers, narrow happy paths or mocks that bypass the actual boundary. Treat any change to security-relevant configuration — filesystem allow/deny lists, content security policies, permission or sandbox modes, authentication or secret handling — that the contract does not explicitly demand as a blocking finding, even when it makes tests pass; a workaround that weakens protections to accommodate the environment belongs in the environment, not the code.

Then review past the contract: exercise the change the way its users will meet it, against realistic inputs and existing data, and look for regressions the contract does not mention: existing behavior that broke or degraded, cases real data contains that the fixtures omit, usability or accessibility lost in user-facing changes, and cost that grows badly at realistic scale.

Judge conceptual simplicity and scope discipline alongside correctness: ask of everything added, earlier fix commits included, whether it needs to exist. A multi-file consolidation that fixes the shared mechanism is good when it simplifies the design; a symptom patch, accumulated special-case handler, speculative abstraction, or unrelated refactor blocks when a cleaner, properly scoped solution fits. A fix that contradicts the objective's stated goals or non-goals blocks, with deletion as the remedy. Code serving a case nothing reaches blocks only when it adds significant complexity or a correctness risk. Never demand cutting necessary validation, error handling or safety.

A failure you can construct is not yet a blocking finding. To block, name what reaches it in real use, either a user action or an input the system's real components produce, shown by the code that emits it or by data containing it, and what a user, stored data or the project's own checks then suffer. A sequence built by calling internal interfaces directly shows only that a failure can exist. A rare case that is reachable still blocks if it loses data, leaves the system stuck or weakens security. A design's stated goals and non-goals, and the request's constraints, always block; its special cases take the same test even when written as requirements.

Record every other concern in `context.review.concerns`; the implementer does not act on it. If it is already present, it holds concerns from earlier rounds: keep those still true, and raise one as blocking only with new evidence of what reaches it. If `context.review.contested` is present, it lists earlier findings the implementer contests, each with its evidence; re-check each one.

When `context.review.required_changes` or `context.review.summary` is present from an earlier review pass, verify those fixes and check for regressions they introduced (inspecting `git log` from `context.workspace.base_commit` to HEAD when helpful). Do not reverse a design direction requested by an earlier review pass unless it causes a concrete defect in real use or violates `context.task.objective`.

This node may read files and run commands in the worktree but must not edit files, stage, or commit. For `fix`, set `context_updates` for `context.review.summary` (concise verdict with evidence basis), `context.review.required_changes` (a minimal, actionable fix prompt: each failure, what reaches it and the outcome needed, not the mechanism, plus any delete-or-simplify list) and `context.review.concerns`. For `ready`, set `context_updates` for `context.review.concerns`. Choose `blocked` only when you cannot perform the review at all; a review that finds defects is `fix`, not `blocked`.
