---
type: agent_task
title: Discover Validation
runtime:
  workdir_from: context.integration.path
contracts:
  writes_context:
  - context.request.validation_command
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: No truthful project validation command can be determined; record the blocker and its evidence in notes.
  done:
    to: validate
    description: The project validation command is discovered and recorded in context.request.validation_command.
---

Discover the truthful project validation command for the merged repository in the current working directory from its build files, CI configuration, or contributor docs without running it or modifying any files. Choose `done` with `context_updates` setting `context.request.validation_command` to that shell command, or `blocked` if no validation command can be determined.
