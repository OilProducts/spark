---
type: agent_task
title: Review
model_profile: review
runtime:
  isolated: true
contracts:
  reads_context:
  - context.workspace.path
  - context.workspace.base_commit
  - context.request.objective
  - context.request.constraints
  - context.request.validation_command
  - context.validation.command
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
    description: The review cannot be completed without unavailable input or authority; record the blocker and its evidence in notes.
  fix:
    to: implement
    description: The review found blocking defects in correctness, conceptual cleanliness, scope discipline, or local regressions requiring another pass.
    clears_context:
    - context.validation.command_exit_code
    - context.validation.command_output
  ready:
    to: validate
    description: The change is correct, conceptually clean, properly scoped, and ready for the validation gate.
    clears_context:
    - context.review.summary
    - context.review.required_changes
    - context.review.contested
---

Try to disprove each critical claim independently. Cite what you reproduced or inspected directly (strong evidence) or traced through the source (medium). Accept a claim only when that evidence suffices. Reports and a lack of observed failures are weak evidence. Keep any check you cannot substantiate open. Recheck the evidence for contested findings. Withdraw those it disproves and never raise them again. Uphold the others only with evidence of your own.

Review the committed change at HEAD in the isolated worktree at `context.workspace.path` across the cumulative diff from `context.workspace.base_commit` to HEAD. Record the HEAD commit ID in your notes, and verify there are no uncommitted task changes and HEAD is unchanged after your checks.

Evaluate the change against `context.request.objective` and any `context.request.constraints` on four axes:

1. **Correctness:** Verify the change solves the issue on the real execution path, not only in dead helpers or bypass mocks, and that `context.validation.command` honestly exercises the touched behavior (matching `context.request.validation_command` verbatim when one was supplied).
2. **Conceptual simplicity (anti-special-case):** Judge whether the result leaves the code cleaner and conceptually simpler. A multi-file consolidation that fixes the shared mechanism is good when it simplifies the design; a symptom patch or accumulated special-case handler blocks when a clean shared fix fits.
3. **Scope discipline (anti-sprawl):** Every touched file and behavior change must be earned by the request and that clean mechanism. Block unrelated refactors, speculative abstractions, or unapproved changes to public contracts, trust boundaries, or security-relevant configuration unless the request explicitly requires them or the run's owner approved them.
4. **Blast-radius regressions:** Check callers, invariants, error handling, and security along the paths this change touches. Do not expand scope into unrelated pre-existing defects outside the request and its blast radius.

To block on a defect, name what reaches it in real use and what breaks; record non-blocking observations and low-probability or synthetic edge cases in `context.review.concerns` (keeping still-true concerns from earlier passes and promoting one only with new evidence). Re-check any `context.review.contested` entries from the author.

When `context.review.required_changes` or `context.review.summary` is present from an earlier review pass, verify those fixes and check for regressions they introduced (inspecting `git log` from `context.workspace.base_commit` to HEAD when helpful). Do not reverse a design direction requested by an earlier review pass unless it causes a concrete defect in real use or violates `context.request.objective` or `context.request.constraints`.

This node may read files and run commands in the worktree, but must not edit files, stage, or commit. For `fix`, set `context.review.summary` (concise verdict with evidence), `context.review.required_changes` (actionable findings: each defect, what reaches it, and the outcome needed, plus any delete-or-simplify items), and `context.review.concerns`. For `ready`, set `context.review.concerns`. Choose `blocked` only when you cannot complete the review at all; finding defects is `fix`, not `blocked`.
