---
type: agent_task
title: Plan
role: author
runtime:
  session: implementer
  max_visits: 5
contracts:
  reads_context:
  - context.request.summary
  - context.request.target_paths
  - context.request.acceptance_criteria
  - context.review.summary
  - context.review.required_changes
  - context.review.blockers
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: Planning cannot complete without unavailable input or authority; record the blocker and its evidence in notes.
  done:
    to: implement
    description: A concrete implementation plan is ready for execution.
  unfinished:
    to: plan
    description: Required planning work remains and can be continued in the same session.
---

Inspect the repository and produce a concrete implementation plan for `context.request.summary`. When present, use `context.request.target_paths` and `context.request.acceptance_criteria` to scope the plan. If carryover context includes prior review feedback, refine the plan directly instead of restating the goal.
