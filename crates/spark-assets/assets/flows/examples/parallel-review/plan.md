---
type: agent_task
title: Plan
contracts:
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: Planning cannot complete without unavailable input or authority; record the blocker in notes.
  done:
    to: implement
    description: The implementation plan is complete.
---

Plan the implementation.
