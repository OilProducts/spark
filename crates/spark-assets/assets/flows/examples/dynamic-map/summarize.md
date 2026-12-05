---
type: agent_task
title: Summarize Results
contracts:
  reads_context:
  - context.map.results
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: Summarization cannot complete without unavailable input or authority; record the blocker in notes.
  done:
    to: done
    description: All mapped item results, including any failed or skipped items, have been summarized honestly.
---

Read `context.map.results` and summarize the outcome for every item in order. For completed items, synthesize `outputs.summary`. Name any item whose `status` is not `completed` along with its `failure_reason`, and never count failed or skipped items as completed.
