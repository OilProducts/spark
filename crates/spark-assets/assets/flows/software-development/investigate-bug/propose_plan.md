---
type: agent_task
title: Propose Repair Plan
model_profile: authoring
runtime:
  session: planner
  max_visits: 4
contracts:
  reads_context:
  - context.request.objective
  - context.investigation.summary
  - context.investigation.root_cause
  - context.investigation.evidence
  - context.request.validation_command
  - context.review.required_changes
  writes_context:
  - context.review.contested
  - context.plan.objective
  - context.plan.validation_command
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: A repair plan cannot be proposed without unavailable input or authority; record the blocker and its evidence in notes.
  ready_for_review:
    to: verify_plan
    description: The repair plan and validation command are complete enough for independent verification.
  unfinished:
    to: propose_plan
    description: Required planning work remains and can be continued in the same session.
---

When you receive review findings, fix each substantiated issue within scope. Contest a finding that conflicts with the goals, expands scope or describes an unreachable failure, citing a requirement, file and line, or reproducible result. Ask the run's owner when intent is unclear or requirements conflict. Keep each finding’s severity and the original requirements intact.

Turn the verified diagnosis (`context.investigation.summary`, `context.investigation.root_cause`, `context.investigation.evidence`) for `context.request.objective` into one decision-complete repair plan without changing any files. The plan must state: the bounded objective of the fix, the target paths, explicit acceptance criteria including a regression check that reproduces the original defect, compatibility constraints, and the truthful validation command (use `context.request.validation_command` when provided, otherwise discover it from the repository). Prefer the smallest coherent fix over redesign. If `context.review.required_changes` is present, it lists gaps a verifier found in your previous plan; resolve each one. Record any findings you contest, each with its evidence, in `context.review.contested` (or set it to null when you contest nothing). Choose `ready_for_review` when the plan is complete enough for independent verification, with `context_updates` setting `context.plan.objective` (a self-contained task statement an implementer can execute without reading this run) and `context.plan.validation_command`.
