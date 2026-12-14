---
type: agent_task
title: Implement
model_profile: authoring
runtime:
  session: implementer
  workdir_from: context.workspace.path
  max_visits: 10
contracts:
  reads_context:
  - context.request.objective
  - context.request.constraints
  - context.request.validation_command
  - context.review.summary
  - context.review.required_changes
  - context.validation.command_exit_code
  - context.validation.command_output
  writes_context:
  - context.validation.command
  - context.review.contested
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: This change cannot be completed cleanly without unavailable input or authority; record the blocker and its evidence in notes.
  ready_for_review:
    to: review
    description: The focused change is implemented, tested, and committed on the worktree branch for independent review.
  unfinished:
    to: implement
    description: Required implementation work remains and can be continued in the same session.
---

When you receive review findings, fix each substantiated issue within scope. Contest a finding that conflicts with the goals, expands scope or describes an unreachable failure, citing a requirement, file and line, or reproducible result. Ask the run's owner when intent is unclear or requirements conflict. Keep each finding’s severity and the original requirements intact.

Implement `context.request.objective` (respecting any `context.request.constraints`) in the current working directory, which is an isolated git worktree on a dedicated branch.

Trace the real execution path before editing. Aim for a correct, conceptually simple, clean result: fix the root cause or shared mechanism rather than accumulating special-case handlers, even if updating callers touches multiple files, while keeping every touched file earned by the request. If avoiding a workaround requires changing a public contract, trust boundary, or a broader subsystem than the request authorized, neither bolt on a special case nor make an unapproved broad refactor — ask the run's owner through the clarification tool with the concrete trade-off, or choose `blocked` if you cannot proceed cleanly.

If `context.review.required_changes` is present, resolve each finding from the previous review pass. Record any findings you contest, each with its evidence, in `context.review.contested` (or set it to null when you contest nothing). If `context.validation.command_exit_code` is nonzero, inspect `context.validation.command_output`, fix the root cause, and re-verify.

Add or update focused verification covering the observable behavior and any edge cases the change could plausibly break. Set `context.validation.command` in `context_updates`: use `context.request.validation_command` verbatim when provided and non-empty; otherwise set a focused, deterministic shell command that runs the relevant tests and formatting or type checks in this worktree. Verify it passes before finishing.

Commit the changes on the existing worktree branch with a descriptive message. On later passes, create a new commit rather than amending earlier commits; never create an empty commit or force-add ignored files. Do not push, merge, create branches or worktrees, or clean anything up. Choose `ready_for_review` once committed and ready for independent review, or `unfinished` only when required work remains in this session.
