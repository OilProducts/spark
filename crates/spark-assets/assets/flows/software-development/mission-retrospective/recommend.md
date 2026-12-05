---
type: agent_task
title: Recommend Improvements
contracts:
  reads_context:
  - context.retro.assessment
  - context.retro.evidence
  writes_context:
  - context.retro.recommendations
  - context.retro.actionable
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: Recommendations cannot be produced; record the blocker and its evidence in notes.
  done:
    to: done
    description: Prioritized improvement recommendations and actionability flag are recorded.
---

Turn the verified mission retrospective (`context.retro.assessment`, `context.retro.evidence`) into prioritized, concrete recommendations without changing any files. For each recommendation, name the smallest effective change — a playbook refinement, a flow prompt or graph adjustment, a validation or test improvement, a runtime/CLI defect fix, or a follow-up task for missed scope — where that change lives, and the exact failure mode or wasted work it prevents. Keep speculative or low-value suggestions out. Choose `done` when the recommendations are complete, with `context_updates` setting `context.retro.recommendations` (ordered by impact) and `context.retro.actionable` (the string `"true"` when concrete changes are recommended, otherwise `"false"`).
