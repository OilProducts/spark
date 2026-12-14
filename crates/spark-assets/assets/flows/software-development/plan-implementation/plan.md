---
type: agent_task
title: Trace the Implementation Path
model_profile: authoring
contracts:
  reads_context:
  - context.request.objective
  - context.request.constraints
  writes_context:
  - context.plan.draft
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: The agreed approach is missing or inaccessible. Identify the decision or source needed.
  done:
    to: check
    description: The sequence, dependencies and checks are ready for a handoff review.
---

Trace `context.request.objective` through the actual entry points, callers and tests, respecting any `context.request.constraints`. Look for mechanisms already in use. Preserve settled decisions. If the code contradicts one, identify the conflict and the affected step. Do not choose a replacement design, edit files, run implementation steps or change live state.

Put a short ordered plan in `context.plan.draft`. For each step identify the relevant files or symbols, what changes, any prerequisite and the smallest check that can show the intended behavior. Include how to check the combined result. Mark proposed additions clearly and separate true blockers from routine implementation choices.
