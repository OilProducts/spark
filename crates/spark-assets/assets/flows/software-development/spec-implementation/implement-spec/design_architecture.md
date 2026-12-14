---
type: agent_task
title: Design Architecture
model_profile: authoring
runtime:
  session: architect
  workdir_from: context.workspace.path
  max_visits: 6
contracts:
  reads_context:
  - context.spec.path
  - context.review.summary
  - context.review.required_changes
  writes_context:
  - context.spec.requirements
  - context.spec.architecture
  - context.review.contested
  response: decision_envelope
routes:
  ready_for_review:
    to: review_architecture
    description: Requirements and architecture are recorded in context and ready for independent review.
  unfinished:
    to: design_architecture
    description: Required design work remains and can be continued in the same session.
  blocked:
    to: failed
    description: Architecture design cannot proceed without unavailable input, authority, or resolution of a conflicting spec; record the blocker and evidence in notes.
---

When you receive review findings, fix each substantiated issue within scope. Contest a finding that conflicts with the goals, expands scope or describes an unreachable failure, citing a requirement, file and line, or reproducible result. Ask the run's owner when intent is unclear or requirements conflict. Keep each finding’s severity and the original requirements intact.

Inspect the repository in the current working directory (an isolated git worktree) and read the specification at `context.spec.path`. Do not edit repository files in this stage.

Produce two concise, concrete outputs in `context_updates`:

1. `context.spec.requirements`: numbered requirement IDs covering all in-scope functional requirements, invariants, constraints, and explicit non-goals from the spec.
2. `context.spec.architecture`: the simplest clean architecture grounded in the existing codebase — module boundaries, data and control flows, public interfaces, error and edge-case handling, and verification strategy.

When `context.review.required_changes` is present from an earlier review pass, resolve each finding. Record any findings you contest, each with checkable evidence, in `context.review.contested` (or set it to null when you contest nothing).

If the spec contains genuine material ambiguity, contradictory requirements, or an unstated trust-boundary decision that requires human judgment, ask the run's owner through the clarification tool, or choose `blocked` with the exact conflict and evidence in `notes` instead of guessing. Choose `ready_for_review` once `context.spec.requirements` and `context.spec.architecture` are ready for independent review, or `unfinished` only when required design work remains in this session.
