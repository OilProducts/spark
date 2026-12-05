---
type: agent_task
title: Process Item
contracts:
  reads_context:
  - context.item.id
  - context.item.index
  - context.item.prompt
  writes_context:
  - context.item.summary
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: The item cannot be processed without unavailable input or authority; record the blocker in notes.
  done:
    to: done
    description: The item is processed and its concise summary is written to context.item.summary.
---

Carry out the work described in `context.item.prompt` for item `context.item.id` (index `context.item.index`). Write a concise summary of the result to `context.item.summary`, then choose `done`.
