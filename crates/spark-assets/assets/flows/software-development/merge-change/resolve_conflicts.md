---
type: agent_task
title: Resolve Conflicts
model_profile: authoring
runtime:
  session: merger
  workdir_from: context.integration.path
contracts:
  reads_context:
  - context.integration.source_commit
  - context.integration.target_commit
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: One or more conflicts require human judgment or unavailable authority; record them in notes and leave the worktree inspectable.
  done:
    to: check_validation_command
    description: All merge conflicts are resolved and staged for validation.
  unfinished:
    to: resolve_conflicts
    description: Conflict resolution remains in progress and can be continued in the same session.
---

The current working directory is an integration worktree with an in-progress merge (`--no-ff --no-commit`). If git reports no conflicted paths, choose `done` without changing anything. Otherwise resolve only conflicts whose behavior-preserving resolution is unambiguous and stage the resolved files, then choose `done`; when any conflict requires judgment about intended behavior, choose `blocked`, name those conflicts in notes, and leave the worktree inspectable. Do not commit, validate, move branches, or clean up; later steps perform those operations.
