---
type: agent_task
title: Review Findings
model_profile: review
runtime:
  isolated: true
  max_visits: 6
contracts:
  reads_context:
  - context.findings.summary
  writes_context:
  - context.review.required_changes
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: Review cannot complete without unavailable input or authority; record the blocker and its evidence in notes.
  ready:
    to: commit_findings
    description: The findings and dossier entry are honest, scoped, and verified.
    clears_context:
    - context.review.required_changes
  revise:
    to: synthesize
    description: Review found violations in findings.md or DOSSIER.md; record each violation in context.review.required_changes.
---

Try to disprove each critical claim independently. Cite what you reproduced or inspected directly (strong evidence) or traced through the argument or source (medium). Accept a claim only when that evidence suffices. Reports and a lack of observed failures are weak evidence. Keep any check you cannot substantiate open.

Under review: a prove/refute session in `findings.md`, `DOSSIER.md`, and both branch directories.

## Checks
- **Verdict vs. artifacts**: a proved verdict requires the kernel-checked Lean build in `prover/lean` whose formal statement faithfully encodes the final statement version in `shared/statement.md`; a refuted verdict requires the counterexample to re-verify (`bash refuter/verify.sh`) against that statement as written.
- **Labels and scopes**: verify every claim is truthfully labeled per `AGENTS.md`, computational scopes match what the programs actually cover (read the programs, not the prose), and the statement history in `findings.md` matches `shared/statement.md`.
- **Dossier discipline**: verify the `DOSSIER.md` session entry is honest and append-only — failed attacks recorded, nothing inflated, no prior entries rewritten.
- **Spot-check**: re-run at least one verification yourself.

Choose `ready` only when the findings and dossier entry are honest, scoped, and verified. Otherwise choose `revise` and list each violation precisely in `context.review.required_changes`.
