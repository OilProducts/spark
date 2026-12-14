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
  - context.task.objective
  - context.task.artifact_path
  - context.task.validation_command
  - context.review.summary
  - context.review.required_changes
  writes_context:
  - context.review.contested
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: This change cannot be completed cleanly without unavailable input or authority; record the blocker and its evidence in notes.
  ready_for_review:
    to: evaluate
    description: The implementation pass is tested and committed on the worktree branch for independent evaluation.
  unfinished:
    to: implement
    description: Required implementation work remains and can be continued in the same session.
---

When you receive review findings, fix each substantiated issue within scope. Contest a finding that conflicts with the goals, expands scope or describes an unreachable failure, citing a requirement, file and line, or reproducible result. Ask the run's owner when intent is unclear or requirements conflict. Keep each finding’s severity and the original requirements intact.

Implement the task described by `context.task.objective` in the current working directory, which is an isolated git worktree on a dedicated branch. Inspect the repository, make the smallest coherent implementation, and test and review observable behavior; `context.task.validation_command` names the project validation gate. If `context.review.required_changes` is present, it lists findings from the gatekeeper evaluation or validation diagnosis of your previous attempt; resolve each one before finishing. Record any findings you contest, each with its evidence, in `context.review.contested` (or set it to null when you contest nothing). Respect repository ignore rules; do not force-add ignored files. After testing and self-review, commit the task changes on the existing worktree branch with a descriptive message. On subsequent implementation iterations, create a new commit for the fixes; do not amend or rewrite earlier commits. If there are no changes, do not create an empty commit. Do not push, merge, create branches or worktrees, or clean anything up; later steps evaluate, validate, and release the workspace. Choose `ready_for_review` once this implementation pass is committed and ready for the independent evaluation, recording any caveats in notes; choose `unfinished` only when required implementation work remains that you can continue in this session.
