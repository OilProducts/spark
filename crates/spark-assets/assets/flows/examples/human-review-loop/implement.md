---
type: agent_task
title: Prepare Change
contracts:
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: Preparation cannot complete without unavailable input or authority; record the blocker in notes.
  done:
    to: review_gate
    description: The proposed change is prepared and summarized for human review.
---

Inspect the repository, prepare the proposed change for the stated goal, and summarize what is ready for review.
