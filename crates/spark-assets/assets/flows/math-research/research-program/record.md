---
type: agent_task
title: Update Knowledge
model_profile: authoring
runtime:
  max_visits: 64
contracts:
  reads_context:
  - context.action.id
  - context.assessment.summary
  - context.assessment.resolution_candidate
  writes_context:
  - context.state.summary
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: Recording cannot complete without unavailable input or authority; record the blocker and its evidence in notes.
  done:
    to: commit
    description: state.md is updated and the immutable history/<ACTION>.md record is written.
---

Record the independently assessed research action. Read `problem.md`, `state.md`, the current evidence directory, and its assessment.

## Update `state.md`
- Keep `state.md` a concise current claim state rather than a diary: verdict, established claims with stable IDs and evidence pointers, dependencies, ranked open frontier, and approaches not to repeat unchanged.
- Accept no claim beyond its assessment verdict, and record the assessment of substantive progress separately from claim correctness.
- If `substantive_progress` is false, preserve the valid evidence without letting repeated certification or bookkeeping dominate `state.md`, and prohibit another action of the same kind unless it states a new resolution-relevant consequence.

## Write `history/<ACTION>.md`
- Write exactly one immutable `history/<ACTION>.md` describing why the action was selected, what was attempted, what was accepted/downgraded/rejected, whether and how the frontier changed, what changed in `state.md`, and what a future attempt must do differently.
- Preserve unsuccessful evidence and never rewrite older history records.
- Set `context.state.summary` in `context_updates` and choose `done`.
