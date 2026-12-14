---
type: agent_task
title: Synthesize
model_profile: authoring
runtime:
  session: synthesizer
  max_visits: 6
contracts:
  reads_context:
  - context.arbiter.decision
  - context.review.required_changes
  writes_context:
  - context.findings.summary
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: Synthesis cannot complete without unavailable input or authority; record the blocker and its evidence in notes.
  done:
    to: review_findings
    description: findings.md and the append-only DOSSIER.md session entry are written and ready for review.
  unfinished:
    to: synthesize
    description: Required synthesis work remains and can be continued in the same session.
---

When you receive review findings, fix each substantiated issue within scope. Contest a finding that conflicts with the goals, expands scope or misstates the evidence. Cite the statement, derivation or reproducible result that settles it. Ask the run's owner when intent is unclear or requirements conflict. Keep each finding’s severity and the original requirements intact.

Synthesize the session into `findings.md` and update `DOSSIER.md`. If `context.review.required_changes` is present, resolve every required change before returning for review.

## Write `findings.md`
- **Statement history**: every version in `shared/statement.md` and what forced each revision.
- **Verdict**: proved, refuted, or open, backed only by verified evidence. Read `.mathlab/round` and `.mathlab/max-rounds` and state plainly when the session ended on budget rather than resolution.
- **Prover progress**: lemmas proved with their Lean names and the final stuck point.
- **Refuter coverage**: verified counterexamples, or exact exhausted scopes and near-misses, plus the smallest open case.
- **Claim labeling**: label every claim per `AGENTS.md` and state the exact scope of every computation (a proof counts only if it passed the kernel gate; a counterexample only if it re-verified).
- **Next session**: propose the natural next session in a closing section.

## Update `DOSSIER.md`
- Append a session entry per `DOSSIER.md` structure and update its status board: statement version attacked, verdict, established results, failed attacks with what they taught, verified data locations, and open subproblems with the stuck lemma first. Dossier entries are append-only.
- Set `context.findings.summary` in `context_updates` and choose `done`.
