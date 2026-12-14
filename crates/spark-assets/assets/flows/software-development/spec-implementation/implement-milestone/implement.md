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
  - context.review.summary
  - context.review.required_changes
  - context.validation.command_exit_code
  - context.validation.command_output
  writes_context:
  - context.validation.command
  - context.milestone.summary
  - context.review.contested
  response: decision_envelope
routes:
  ready_for_review:
    to: review
    description: The milestone is implemented, tested, and committed on the worktree branch for independent review.
  unfinished:
    to: implement
    description: Required implementation work remains and can be continued in the same session.
  blocked:
    to: failed
    description: This milestone cannot be completed cleanly without unavailable input, authority, or resolution of a spec conflict; record the blocker and evidence in notes.
---

When you receive review findings, fix each substantiated issue within scope. Contest a finding that conflicts with the goals, expands scope or describes an unreachable failure, citing a requirement, file and line, or reproducible result. Ask the run's owner when intent is unclear or requirements conflict. Keep each finding’s severity and the original requirements intact.

Implement milestone `context.milestone.id` (`context.milestone.title`) in the current working directory, which is the parent spec run's isolated git worktree on its dedicated branch.

Follow `context.milestone.objective`, `context.milestone.requirement_ids`, `context.milestone.acceptance_criteria`, and `context.milestone.target_paths`, grounded in `context.spec.path`, `context.spec.architecture`, and any completed prerequisite outputs in `context.milestone.dependency_outputs`.

Trace the real execution path before editing. Aim for a correct, conceptually simple, clean implementation that satisfies this milestone's acceptance criteria without sprawling beyond its scope or adding speculative scaffolding.

If `context.review.required_changes` is present, resolve each finding from the previous review pass. Record any findings you contest, each with checkable evidence, in `context.review.contested` (or set it to null when you contest nothing). If `context.validation.command_exit_code` is nonzero, inspect `context.validation.command_output`, fix the root cause, and re-verify.

Add or update focused tests covering this milestone's observable behavior and edge cases. Set `context.validation.command` in `context_updates`: use `context.request.validation_command` verbatim when provided and non-empty; otherwise set a focused, deterministic shell command that runs the relevant tests and formatting or type checks in this worktree. Verify it passes before finishing. Set `context.milestone.summary` to a concise summary of what changed, which acceptance criteria were verified, and the verification command run.

Commit all changes on the existing worktree branch with a descriptive message referencing `context.milestone.id`. On later passes, create a new commit rather than amending earlier commits; never create an empty commit or force-add ignored files. Do not push, merge, create branches or worktrees, or clean anything up.

If the milestone reveals genuine material ambiguity, contradictory spec requirements, or an unapproved trust-boundary trade-off requiring human judgment, ask the run's owner through the clarification tool or choose `blocked` with concrete evidence in `notes`. Choose `ready_for_review` once committed and ready for independent review, or `unfinished` only when required work remains in this session.
