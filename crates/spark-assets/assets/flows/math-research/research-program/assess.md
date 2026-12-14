---
type: agent_task
title: Assess Mathematics
model_profile: review
runtime:
  isolated: true
  max_visits: 64
contracts:
  reads_context:
  - context.action.id
  - context.action.summary
  - context.action.repair
  writes_context:
  - context.assessment.summary
  - context.assessment.resolution_candidate
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: Assessment cannot complete without unavailable input or authority; record the blocker and its evidence in notes.
  done:
    to: record
    description: assessment.md, assessment.json, and any eligible resolution.json are written in the action's evidence directory.
---

Try to disprove each critical claim independently. Cite what you reproduced or inspected directly (strong evidence) or traced through the argument or source (medium). Accept a claim only when that evidence suffices. Reports and a lack of observed failures are weak evidence. Keep any check you cannot substantiate open.

Independently assess the current research action. Read `problem.md`, `state.md`, `.math-research/current-action`, and that action's evidence directory (`report.md`, `claim.json`, `verification.log`, `.verified`, and supporting artifacts).

## Mathematical correctness
- Check statement fidelity, missing hypotheses and cases, whether witnesses attack the exact claim, whether computational scope matches the programs, whether cited results have the needed hypotheses, and whether conclusions exceed the evidence.
- For a Lean proof, inspect the formal statement against `problem.md` and require a successful build with no `sorry`/`admit` or new axioms.
- For a counterexample, directly check it against the exact current problem statement.

## Substantive progress
- Assess mathematical correctness separately from substantive progress: a correct claim must not be downgraded merely because it has low research value.
- Judge substantive progress relative to the prior state by whether the result changes a ranked uncertainty, resolves a required case, crosses a meaningful threshold, validates or invalidates a proposed mechanism, removes a genuine obstruction, or enables a concrete next proof step.
- Do not reject finite-bound work categorically; find it non-substantive only when the changed bound has no demonstrated consequence for the research frontier.

## Deliverables
- Write `assessment.md` and `assessment.json` in the evidence directory. `assessment.json` must give each proposed claim a verdict of `accepted`, `downgraded`, or `rejected` with reasons, and must separately include substantive_progress as a boolean, `substantive_progress_reason`, and `frontier_change`.
- Write `resolution.json` (with `kind`, `claim_id`, and `problem_statement_version`) ONLY for a faithful certified proof or directly verified counterexample of the exact problem. A reviewed informal proof is not an automatic resolution.
- Do not update `state.md` or `history/`. Set `context.assessment.summary` and `context.assessment.resolution_candidate` in `context_updates`, then choose `done`.
