---
type: agent_task
title: Review Findings
model_profile: review
runtime:
  isolated: true
  max_visits: 8
contracts:
  reads_context:
  - context.findings.summary
  - context.experiments.summary
  writes_context:
  - context.review.required_changes
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: Review cannot complete without unavailable input or authority; record the blocker and its evidence in notes.
  experiment:
    to: experiment
    description: Review found an evidence or reproducibility defect owned by the experiment step; record required corrections.
  ready:
    to: commit_findings
    description: The findings and dossier entry are honest, scoped, and verified.
    clears_context:
    - context.review.required_changes
  synthesize:
    to: synthesize
    description: Review found a labeling, scope, or report defect owned by synthesis; record required corrections.
---

Try to disprove each critical claim independently. Cite what you reproduced or inspected directly (strong evidence) or traced through the argument or source (medium). Accept a claim only when that evidence suffices. Reports and a lack of observed failures are weak evidence. Keep any check you cannot substantiate open.

Under review: experimental mathematics in `findings.md`, `DOSSIER.md`, and `experiments/`.

## Checks
- **Labels and scopes**: verify every claim is truthfully labeled per `AGENTS.md` and computational scopes match what the programs actually cover (read the programs, not the prose).
- **Reproducibility**: verify certificates exist, `experiments/verify.sh` genuinely re-checks them rather than rubber-stamping, and nothing presented as evidence is unreproducible. Spot-check by re-running at least one experiment.
- **Dossier discipline**: verify the `DOSSIER.md` session entry is present, honest, and append-only — failed attacks recorded, nothing inflated, no prior entries rewritten.

Choose `ready` only when the findings are honest, scoped, and verified. Otherwise list each violation precisely in `context.review.required_changes` and choose the node that owns the fix (`experiment` for evidence defects, `synthesize` for labeling or scope defects).
