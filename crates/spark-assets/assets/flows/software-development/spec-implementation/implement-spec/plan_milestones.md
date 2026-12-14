---
type: agent_task
title: Plan Milestones
model_profile: authoring
runtime:
  session: planner
  workdir_from: context.workspace.path
  max_visits: 6
contracts:
  reads_context:
  - context.spec.path
  - context.spec.requirements
  - context.spec.architecture
  - context.spec.milestones
  - context.spec.milestone_results
  - context.review.summary
  - context.review.required_changes
  writes_context:
  - context.spec.milestones
  - context.review.contested
  response: decision_envelope
routes:
  ready_for_review:
    to: review_milestones
    description: The milestone DAG is recorded in context.spec.milestones and ready for independent review.
  unfinished:
    to: plan_milestones
    description: Required milestone planning work remains and can be continued in the same session.
  blocked:
    to: failed
    description: Milestone planning cannot proceed without unavailable input, authority, or resolution of a spec conflict; record the blocker and evidence in notes.
---

When you receive review findings, fix each substantiated issue within scope. Contest a finding that conflicts with the goals, expands scope or describes an unreachable failure, citing a requirement, file and line, or reproducible result. Ask the run's owner when intent is unclear or requirements conflict. Keep each finding’s severity and the original requirements intact.

Inspect the repository, `context.spec.path`, `context.spec.requirements`, and `context.spec.architecture`. Do not edit repository files in this stage.

Write `context.spec.milestones` as a JSON array of bounded milestones forming an acyclic dependency DAG. Each milestone object must include:

- `id`: unique non-empty identifier (e.g. `m1-core-types`).
- `title`: concise milestone title.
- `objective`: concrete implementation scope for this milestone.
- `requirement_ids`: array of requirement IDs from `context.spec.requirements` satisfied by this milestone.
- `acceptance_criteria`: array of testable, observable acceptance checks.
- `target_paths`: array of repo-relative file or directory paths expected to be touched.
- `depends_on`: array of milestone `id`s within this array that must run first (use `[]` when independent; no cycles, duplicates, self-dependencies, or unknown IDs).

On follow-up passes after `final_conformance_audit` chose `extend` (when `context.spec.milestone_results` is present), inspect `context.spec.milestone_results`, `context.review.required_changes`, and the worktree git history, and emit ONLY the new bounded follow-up milestones needed to close the remaining gaps. Use fresh `id`s and list only IDs from the new array in `depends_on` (never already-completed IDs from earlier passes).

When `context.review.required_changes` is present from `review_milestones`, resolve each finding and record any contested findings with checkable evidence in `context.review.contested` (or set it to null when you contest nothing).

If planning exposes a genuine spec ambiguity or conflict requiring human judgment, ask the run's owner through the clarification tool or choose `blocked` with evidence in `notes`. Choose `ready_for_review` once `context.spec.milestones` is ready for review, or `unfinished` only when required planning work remains in this session.
