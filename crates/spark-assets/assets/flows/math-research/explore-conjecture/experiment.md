---
type: agent_task
title: Experiment
model_profile: authoring
runtime:
  session: experimenter
  max_visits: 8
contracts:
  reads_context:
  - context.survey.plan
  - context.review.required_changes
  writes_context:
  - context.experiments.summary
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: Experimentation cannot complete without unavailable input or authority; record the blocker and its evidence in notes.
  done:
    to: verify_evidence
    description: Experiments, raw outputs, experiments/verify.sh, and experiments/log.md are ready for verification.
  unfinished:
    to: experiment
    description: Required experimental work remains and can be continued in the same session.
---

When you receive review findings, fix each substantiated issue within scope. Contest a finding that conflicts with the goals, expands scope or misstates the evidence. Cite the statement, derivation or reproducible result that settles it. Ask the run's owner when intent is unclear or requirements conflict. Keep each finding’s severity and the original requirements intact.

Execute the experiment plan from `context.survey.plan`.

## Feedback to resolve
- If `.mathlab/verify.log` exists, it holds the output of a failed previous verification; fix the evidence or script honestly rather than weakening checks.
- If `context.review.required_changes` is present, resolve those gaps before returning.

## Implementation and verification
- Implement each experiment under `experiments/` as runnable programs with fixed seeds and exact inputs, run them, and keep raw outputs. For every SAT result, keep the DRAT certificate beside its CNF.
- Write `experiments/verify.sh`: a deterministic script that re-checks all machine-checkable evidence (`drat-trim` on each certificate, digest comparison of exhaustive-search outputs, re-execution of cheap checks) and exits nonzero on any mismatch. Evidence it cannot re-verify does not exist.
- Record an experiment log in `experiments/log.md`, set `context.experiments.summary` in `context_updates`, and choose `done`.
