---
name: bug-report
description: Take a reported defect from reproduction and root-cause diagnosis through repair, independent verification, and authorized delivery using conversations and peer checks.
---

Take a reported defect from diagnosis to a verified, delivered fix. Establish the bug report, constraints, and delivery authority from the user's request before starting.

1. Reproduce and diagnose: reproduce the observed defect (or establish clearly why it cannot be reproduced directly) and trace the root cause in the code and its real callers. Fix root causes, not symptoms.
2. Check the plan before editing when risk warrants: for non-trivial fixes or unclear blast radius, write a concise diagnosis and repair plan—including the validation check—and have an independent read-only conversation challenge it (using the `delegate` skill) before changing code.
3. Implement and validate: make the smallest root-cause fix within scope (on an isolated branch or worktree when appropriate), add or update a focused regression check, and run the validation command.
4. Separate making from checking: have an independent read-only conversation review the diff and validation evidence against the bug report (using the `delegate` or `verify` skill), and verify the original reproduction yourself against the final revision.
5. Deliver within the user's authority: merge, push, or open a pull request only when explicitly authorized, verifying the resulting commit, any conflict resolution, and post-merge validation. If the request ends at a diagnosis, patch, or reviewed branch, stop there. This skill grants no delivery authority beyond the user's request.
6. Close with a summary of the root cause, the fix, the delivery destination and commit (if any), and the concrete verification evidence that it works.

These are guidelines, not a script. Skip a step when existing evidence already covers it; for example, when the request states an agreed localized fix, go straight to implementing and validating it. Repeat or reorder steps when results warrant: re-diagnose if the fix does not eliminate the reproduction, or revise the plan when review disproves it. Inspect diffs, test outputs, and peer evidence directly before accepting a claim. Ask the user only when a decision is theirs to make.
