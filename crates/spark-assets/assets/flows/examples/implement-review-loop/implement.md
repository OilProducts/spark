---
type: agent_task
title: Implement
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
    description: Implementation cannot complete without unavailable input or authority; record the blocker and its evidence in notes.
  done:
    to: review
    description: The planned change is implemented and validated for review.
  replan:
    to: plan
    description: The current plan cannot honestly support the change; record the evidence in notes before replanning.
  unfinished:
    to: implement
    description: Required implementation work remains and can be continued in the same session.
---

When you receive review findings, fix each substantiated issue within scope. Contest a finding that conflicts with the goals, expands scope or describes an unreachable failure, citing a requirement, file and line, or reproducible result. Ask the run's owner when intent is unclear or requirements conflict. Keep each finding’s severity and the original requirements intact.

Make the planned change in the repository and validate that it satisfies `context.request.summary`, honoring `context.request.target_paths` and `context.request.acceptance_criteria` when present. If carryover context includes review feedback or required changes, resolve them directly in this pass. Choose `done` when the change is validated for review, or `replan` when the current plan cannot support the change.
