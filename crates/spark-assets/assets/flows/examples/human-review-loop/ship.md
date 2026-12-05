---
type: agent_task
title: Finalize
contracts:
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: Finalization cannot complete without unavailable input or authority; record the blocker in notes.
  done:
    to: exit
    description: The approved change is finalized and summarized.
---

Finalize the approved change and summarize what is ready to land.
