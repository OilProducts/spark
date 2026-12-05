---
type: agent_task
title: Implement
contracts:
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: Implementation cannot complete without unavailable input or authority; record the blocker in notes.
  done:
    to: summarize
    description: The planned improvement is implemented and validated.
---

Carry out the planned improvement in the repository and validate the result before moving on.
