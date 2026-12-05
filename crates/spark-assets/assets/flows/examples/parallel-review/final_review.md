---
type: agent_task
title: Final Review
contracts:
  reads_context:
  - parallel.results
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: Final review cannot complete without unavailable input or authority; record the blocker in notes.
  done:
    to: exit
    description: All branch findings and any missing or failed branches have been summarized honestly.
---

Finalize and summarize outputs. `parallel.results` holds one entry per review branch (`branch_docs`, `branch_tests`) in declared order; read each entry's `status` and, for a completed branch, read `context.review.branch_findings` from that entry's `context`. Name every branch whose `status` is not `completed` (`error`, `terminal_result`, or `canceled`) with its recorded `error`, and never present a missing or failed review as approval of what it covered.
