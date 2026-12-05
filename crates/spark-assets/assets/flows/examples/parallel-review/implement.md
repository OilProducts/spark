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
    to: approval
    description: The planned changes are implemented and ready for approval.
---

Implement the planned changes.
