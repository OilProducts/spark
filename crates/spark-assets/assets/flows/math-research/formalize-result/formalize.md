---
type: agent_task
title: Formalize
model_profile: authoring
runtime:
  session: formalizer
  max_visits: 8
contracts:
  reads_context:
  - context.request.statement
  - context.request.reference
  - context.review.required_changes
  writes_context:
  - context.formalization.summary
  - context.formalization.theorems
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: Formalization cannot complete without unavailable input or authority; record the blocker and its evidence in notes.
  done:
    to: lean_gate
    description: The Lean formalization builds cleanly, theorem names and any deviations are recorded, and DOSSIER.md is updated.
  unfinished:
    to: formalize
    description: Required formalization work remains and can be continued in the same session.
---

When you receive review findings, fix each substantiated issue within scope. Contest a finding that conflicts with the goals, expands scope or misstates the evidence. Cite the statement, derivation or reproducible result that settles it. Ask the run's owner when intent is unclear or requirements conflict. Keep each finding’s severity and the original requirements intact.

Formalize `context.request.statement` in Lean 4 inside `lean/` (Mathlib is prebuilt; never modify `/opt/mathlab/mathlib4`). Consult `context.request.reference` for the intended proof when present.

## Context and feedback
- Read `DOSSIER.md` first per `AGENTS.md` dossier discipline: prior sessions may already record proved lemmas, failed proof strategies, or statement caveats for this result.
- If `.mathlab/lean-gate.log` exists, it holds compiler output from a failed previous gate; if `context.review.required_changes` is present, it lists fidelity gaps a reviewer found. Close both before returning.

## Proof and deliverables
- Add the formal statement and proof under `lean/MathLab/`, imported from `lean/MathLab.lean`, and record every deliverable theorem's fully qualified name in `.mathlab/theorems.txt` (one per line).
- Follow `AGENTS.md` proof-integrity rules: no `sorry` or `admit`, no new `axiom` declarations. If you must weaken or adjust the statement to make it provable, declare the deviation explicitly in `.mathlab/notes.md`.
- Verify locally with `(cd lean && lake build)` before finishing.
- Append a session entry to `DOSSIER.md` per its structure — statement formalized, theorem names, any declared deviations, and failed proof strategies with what they taught. Dossier entries are append-only.
- Set `context.formalization.summary` and `context.formalization.theorems` (the recorded theorem names) in `context_updates`, then choose `done`.
