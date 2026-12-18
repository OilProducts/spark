---
name: bug-report
description: Take a reported defect from reproduction and root-cause diagnosis through repair, independent verification, and authorized delivery. Use a single investigate-bug run for diagnosis alone or focused-change for a known, localized fix.
---

Take a reported defect from diagnosis to a verified, delivered fix. Establish the bug report, constraints, and delivery authority from the user's request before starting.

1. Reproduce the defect and find its root cause: launch `software-development/investigate-bug` with the bug report as `context.request.objective`.
2. Propose a fix and have it reviewed adversarially before any code changes: `investigate-bug` covers this as well, ending with a verified diagnosis and repair plan (`context.plan.objective`, `context.plan.validation_command`).
3. Implement the fix with an adversarially reviewed, validated change: launch `software-development/implement-change` with the verified plan as `context.request.objective` and its validation command as `context.request.validation_command`.
4. Verify independently: launch `software-development/review-change` with the resulting branch or commit as `context.request.source_ref`, and check the original reproduction against that branch yourself.
5. Deliver within the user's authority: when merging is authorized, launch `software-development/merge-change` with the verified branch or commit as `context.request.source_ref` and the verified validation command as `context.request.validation_command`; check the resulting commit and any conflict resolution or post-merge validation. Push only when explicitly authorized. If the request ends at a reviewed branch or pull request, deliver that instead. This skill grants no delivery authority beyond the user's request.
6. Close with a summary of the cause, the fix, the delivery destination and commit, and the evidence that it works.

These are guidelines, not a script. Check the effective inputs of any flow before launching it. Skip a step when existing evidence already covers it; for example, when the request states an agreed fix, go straight to implementing it. Repeat or reorder steps when results warrant: rerun an investigation that did not reproduce the defect, or return to planning when review finds the fix wrong. Before deciding each next step, read the run's result, and its logs when the result is not enough. Ask the user only when a decision is theirs to make.
