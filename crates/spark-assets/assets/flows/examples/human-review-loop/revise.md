---
type: agent_task
title: Apply Fixes
contracts:
  reads_context:
  - human.gate.label
  - human.gate.note
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: Revision cannot complete without unavailable input or authority; record the blocker in notes.
  done:
    to: review_gate
    description: The requested fixes are applied and ready for another human review pass.
---

Address the human feedback (`human.gate.note`; when empty, re-inspect the proposed change for whatever a reviewer would most plausibly reject), update the proposed change, and return it for review.
