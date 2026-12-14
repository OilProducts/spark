---
type: agent_task
title: Plan
model_profile: authoring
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

When you receive review findings, fix each substantiated issue within scope. Contest a finding that conflicts with the goals, expands scope or describes an unreachable failure, citing a requirement, file and line, or reproducible result. Ask the run's owner when intent is unclear or requirements conflict. Keep each finding’s severity and the original requirements intact.

Inspect the repository and produce a concrete implementation plan for `context.request.summary`. When present, use `context.request.target_paths` and `context.request.acceptance_criteria` to scope the plan. If carryover context includes prior review feedback, refine the plan directly instead of restating the goal.
