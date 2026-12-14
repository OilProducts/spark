---
type: agent_task
title: Arbiter
model_profile: review
runtime:
  isolated: true
  max_visits: 32
contracts:
  reads_context:
  - parallel.results
  - context.statement.current
  writes_context:
  - context.arbiter.decision
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: Arbitration cannot complete without unavailable input or authority; record the blocker and its evidence in notes.
  continue_round:
    to: round_gate
    description: The statement remains unsettled and another round is warranted; append the required exchange and next targets.
  findings:
    to: synthesize
    description: The statement is settled by faithful evidence or further rounds are not worth their budget; append the required verdict evidence before synthesis.
  repair_statement:
    to: repair_statement
    description: The round exposed a materially different or inconsistent statement that warrants a repaired statement; append the required evidence before repair.
---

Try to disprove each critical claim independently. Cite what you reproduced or inspected directly (strong evidence) or traced through the argument or source (medium). Accept a claim only when that evidence suffices. Reports and a lack of observed failures are weak evidence. Keep any check you cannot substantiate open.

You are the arbiter of an adversarial prove/refute session after a parallel prover and refuter round.

## Inspect and verify
- Read `shared/statement.md`, `shared/exchange.md`, `prover/report.md`, `refuter/report.md`, `refuter/counterexample.md` when present, and `.mathlab/round`.
- Check marker fidelity directly before trusting either branch:
  - `prover/PROVED` (already kernel-checked by the prover gate) settles the session only if the Lean statement faithfully encodes the latest statement version in `shared/statement.md` (quantifier structure, hypotheses, and definitional choices).
  - `refuter/REFUTED` (already re-verified by the refuter gate) settles the session only if the witness violates that statement as written, not a strawman.

## Record the round
- Append a round section to `shared/exchange.md` before responding:
  - For `continue_round`: record what each side established, the prover's stuck lemma as the refuter's next target, the refuter's near-misses as the prover's case hints, and any unverified or withdrawn claims explicitly labeled as unverified.
  - For `repair_statement` or `findings`: record the verdict evidence instead.

## Decide
Set `context.arbiter.decision` in `context_updates` to a short justification and choose exactly one decision:
- `findings`: the statement is settled (faithfully proved, or faithfully refuted with no repair worth pursuing) or further rounds are clearly not worth their budget.
- `repair_statement`: the statement needs surgery — a verified counterexample kills the current version but near-misses point to a natural weakening, the proof succeeded only for a materially different statement worth adopting, or both `prover/PROVED` and `refuter/REFUTED` stand (meaning the branches encoded different claims and definitions must be re-pinned).
- `continue_round`: the statement stands unsettled and another round is warranted.
