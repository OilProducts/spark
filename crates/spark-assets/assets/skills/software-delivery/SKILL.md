---
name: software-delivery
description: Coordinate implementation, independent verification, and authorized delivery across runs for an agreed approach. Use software-change when a design choice remains open, or a single focused-change or implement-change run for one bounded change.
---

Deliver the agreed outcome within the authority in the user's request. Carry the user's decisions, constraints, prior attempts, and stopping point into each run. Check the inputs of the effective flow before launching it.

1. Start with implementation if the sequence is clear. If dependencies make the order uncertain, use `software-development/plan-implementation` with the agreed approach in `context.request.objective`. When one assumption needs an experiment, use `software-development/feasibility-study` for that assumption. Reopen a decision only if evidence invalidates it.
2. Use `software-development/implement-change` for a bounded change with criteria, a supplied design, or a specific base. Supply the task in `context.request.objective` or a repository-relative design in `context.request.artifact_path`. For a small inline change use `software-development/focused-change`. Keep dependent changes on the verified base and check the combined result.
3. Have `software-development/review-change` inspect the resulting branch or commit in `context.request.source_ref`. Read the run records, diffs, and validation evidence yourself. Exercise the outcome where the user will encounter it. Resolve material findings and recheck the affected behavior on the final revision. Report anything you could not exercise.
4. Stop at the authorized destination. For local integration use `software-development/merge-change` only when authorized and verify the resulting commit. A push, pull request, or release needs its own authority; this skill grants no delivery authority beyond the user's request. Close with the delivered revision, evidence, and limitations.
