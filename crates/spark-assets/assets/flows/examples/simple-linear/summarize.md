---
type: agent_task
title: Summarize
contracts:
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: Summarization cannot complete without unavailable input or authority; record the blocker in notes.
  done:
    to: done
    description: The change, validation, and any remaining follow-up are summarized.
---

Summarize what changed, what was validated, and any remaining follow-up for the stated goal.
