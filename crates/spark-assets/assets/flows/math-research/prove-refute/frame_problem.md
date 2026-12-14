---
type: agent_task
title: Frame Problem
model_profile: authoring
contracts:
  reads_context:
  - context.request.conjecture
  - context.request.notes
  writes_context:
  - context.statement.current
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: Framing cannot complete without unavailable input or authority; record the blocker and its evidence in notes.
  done:
    to: fan_out
    description: Statement v1 and Round 0 exchange notes are written and context.statement.current is set.
---

Read `DOSSIER.md` first per `AGENTS.md` dossier discipline: it records prior sessions' results, failed attacks, and the current statement version. Frame this session without attempting proofs or experiments yet.

- Write `shared/statement.md` containing **Statement v1**: restate `context.request.conjecture` precisely, with every definition, quantifier, and range pinned so the prover and refuter attack the exact same claim. Fold in `context.request.notes` when present; if the dossier already carries a repaired statement version for this problem, adopt that as the starting statement and say so.
- Initialize `shared/exchange.md` with a **Round 0** section covering what is known, the most promising proof avenues, the most promising counterexample families, and any dossier-recorded failed attacks that must not be repeated blind.
- Set `context.statement.current` in `context_updates` and choose `done` once both files are written.
