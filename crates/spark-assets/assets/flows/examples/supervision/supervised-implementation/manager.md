---
type: subflow
title: Run Child Worker
config:
  flow_ref: implementation-worker
  input_map:
    context.request.summary: context.request.summary
  output_map:
    context.implementation.summary: context.worker.summary
    context.review.summary: context.worker.review_summary
  results:
    blocked: child_blocked
    completed: child_completed
contracts:
  writes_context:
  - context.worker.summary
  - context.worker.review_summary
manager:
  poll_interval: 5s
  actions:
  - observe
  - wait
routes:
  child_blocked:
    to: summarize_failure
  child_completed:
    to: summarize_success
---
