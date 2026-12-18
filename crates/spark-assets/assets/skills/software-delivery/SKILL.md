---
name: software-delivery
description: Coordinate implementation, independent verification, and authorized delivery across conversations for an agreed approach. Use software-change when a consequential design choice remains open.
---

Deliver the agreed outcome within the authority in the user's request. Carry the user's decisions, constraints, prior attempts, and stopping point into every step and any delegated peer request.

1. Sequence only when needed: start with implementation when the order is clear. When dependencies make ordering uncertain, write the smallest sequence of changes and checks before editing. When one assumption needs testing first, run a small isolated experiment for that assumption. Reopen a settled decision only if evidence invalidates it.
2. Implement cleanly: for multi-part work, split into bounded, non-overlapping pieces with one writer per shared file or worktree (using the `delegate` skill when independent contributions help). Keep dependent changes on a verified base and validate the combined result.
3. Separate making from checking: for non-trivial changes, have an independent read-only conversation review the diff and check the claims against the request (using the `delegate` or `verify` skill). Read the diffs and validation evidence yourself. Exercise the outcome where the user will encounter it. Resolve material findings and re-check the affected behavior on the final revision. Report anything you could not exercise.
4. Stop at the authorized destination: local integration, commit, push, pull request, or release each requires its own authority; this skill grants no delivery authority beyond the user's request. Close with the delivered revision, verification evidence, and limitations.
