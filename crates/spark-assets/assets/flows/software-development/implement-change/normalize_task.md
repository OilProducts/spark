---
type: agent_task
title: Normalize Task
contracts:
  reads_context:
  - context.request.objective
  - context.request.artifact_path
  - context.request.target_paths
  - context.request.constraints
  - context.request.acceptance_criteria
  - context.request.validation_command
  - context.request.base_ref
  writes_context:
  - context.task.objective
  - context.task.artifact_path
  - context.task.validation_command
  - context.task.base_ref
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: The request is malformed, ambiguous, or missing a valid task source; record the blocker and its evidence in notes.
  done:
    to: prepare_workspace
    description: The request is normalized into task objective, artifact path, validation command, and base ref.
---

Normalize the launch request into one bounded task. Treat exactly one of `context.request.objective` or `context.request.artifact_path` as the task source; an artifact's requirements are the contract; choose `blocked` when both or neither are provided, and choose `blocked` on absolute or repository-escaping artifact paths. Set `context.task.artifact_path` to the exact repository-relative artifact path for artifact requests, or an empty string for inline objectives; workspace preparation carries that file into the isolated checkout. Fold optional `target_paths`, `constraints`, and `acceptance_criteria` into a single decision-complete task statement. Resolve the validation command: use `context.request.validation_command` verbatim when provided and non-empty; otherwise pick a focused, truthful verification command for the scope from the repository (build files, CI configuration, contributor docs) that exercises the touched behavior and relevant formatting or type checks without running it, rather than forcing the slowest full suite on every pass. Resolve the base ref: use `context.request.base_ref` when provided, otherwise `HEAD`. Do not modify any files. Choose `done` once `context_updates` set `context.task.objective`, `context.task.artifact_path`, `context.task.validation_command`, and `context.task.base_ref`.
