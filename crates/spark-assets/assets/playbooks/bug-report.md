---
title: Bug report
description: Open a mission with this playbook to take a reported bug end to end from diagnosis to a verified, merged fix across multiple runs (use a single investigate-bug run for diagnosis only, or focused-change when the fix is already known). Orchestrates investigation, implementation, independent review, and merge, closing with root-cause and verification evidence.
---

Take a reported defect from diagnosis to a verified, delivered fix. The objective is the bug report and states any constraints and delivery authority.

1. Reproduce the defect and find its root cause: launch `software-development/investigate-bug` with the bug report as `context.request.objective`.
2. Propose a fix and have it reviewed adversarially before any code changes. `investigate-bug` does this too: it ends with a verified diagnosis and a verified repair plan (`context.plan.objective`, `context.plan.validation_command`).
3. Implement the fix with an adversarially reviewed, validated change: launch `software-development/implement-change` with the verified plan as `context.request.objective` and its validation command as `context.request.validation_command`.
4. Verify independently: launch `software-development/review-change` with the resulting branch as `context.request.source_ref`, and check the original reproduction against that branch yourself.
5. Deliver within the mission's authority: when merging is authorized, launch `software-development/merge-change` with the verified branch as `context.request.source_ref` and the verified validation command as `context.request.validation_command`; check the resulting commit and any conflict resolution or post-merge validation. Push only when explicitly authorized. If the objective ends at a reviewed branch or pull request, deliver that instead. This playbook grants no delivery authority beyond the user's request.
6. Close the mission with a summary of the cause, the fix, the delivery destination and commit, and the evidence that it works.

These are guidelines, not a script. Skip a step when the evidence already covers it; for example, when the objective states an agreed fix, go straight to implementing it. Repeat or reorder steps when results warrant: rerun an investigation that did not reproduce the defect, or return to planning when review finds the fix wrong. Before deciding each next step, read the run's result, and its logs when the result is not enough. Ask the user only when a decision is theirs to make.
