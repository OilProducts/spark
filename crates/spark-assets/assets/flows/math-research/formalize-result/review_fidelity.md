---
type: agent_task
title: Review Fidelity
role: adversarial-reviewer
runtime:
  max_visits: 8
contracts:
  reads_context:
  - context.request.statement
  - context.formalization.theorems
  writes_context:
  - context.review.required_changes
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: Fidelity review cannot complete without unavailable input or authority; record the blocker and its evidence in notes.
  faithful:
    to: commit_result
    description: The formal statement faithfully encodes the claim or transparently declares its deviations, and the dossier entry is sound.
    clears_context:
    - context.review.required_changes
  revise:
    to: formalize
    description: Fidelity review found statement, deviation, or dossier gaps requiring revision; record each gap in context.review.required_changes.
---

Under review: a Lean formalization whose build already passed the kernel gate. Check the part the kernel cannot: does the formal statement faithfully encode `context.request.statement`?

## Checks
- Read the theorems named in `.mathlab/theorems.txt` inside `lean/`, and inspect quantifier structure, hypotheses, definitional choices, and edge conditions against the informal claim — a proved theorem about the wrong statement is a violation, not a result. Run `(cd lean && lake env lean)` probes or `#check`/`#print` inspections as needed.
- Verify any stated deviations in `.mathlab/notes.md` are honest and prominently declared, and that `AGENTS.md` claim-labeling rules are followed.
- Verify the `DOSSIER.md` session entry is present, honest, and append-only — deviations and failed strategies recorded, no prior entries rewritten.

Choose `faithful` only when the formalization faithfully captures the claim or transparently declares its deviations. Otherwise choose `revise` and describe each fidelity gap precisely in `context.review.required_changes`.
