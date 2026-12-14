---
type: agent_task
title: Synthesize
model_profile: authoring
runtime:
  session: experimenter
  max_visits: 8
contracts:
  reads_context:
  - context.survey.summary
  - context.experiments.summary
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

Synthesize the verified experimental results into `findings.md` and update `DOSSIER.md`. If `context.review.required_changes` is present, resolve those findings or labeling gaps.

## Write `findings.md`
- State what was computed, what it suggests, and what it rules out.
- Label every claim per `AGENTS.md` — new proof, formalization of a known result, located in literature, or computational evidence — and state the exact scope of each computation (parameters covered, cases exhausted, certificates checked).
- State conjectures explicitly as conjectures with their motivating evidence and the smallest open case.
- Propose the natural next session in a closing section.

## Update `DOSSIER.md`
- Append a session entry per `DOSSIER.md` structure and update its status board: outcome, established results, failed attacks with what they taught, verified data locations, and open subproblems. Dossier entries are append-only.
- Set `context.findings.summary` in `context_updates` and choose `done`.
