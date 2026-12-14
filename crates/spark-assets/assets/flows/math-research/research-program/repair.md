---
type: agent_task
title: Repair Evidence
model_profile: authoring
runtime:
  max_visits: 64
contracts:
  reads_context:
  - context.action.id
  - context.action.summary
  writes_context:
  - context.action.repair
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: Evidence repair cannot complete without unavailable input or authority; record the blocker and its evidence in notes.
  done:
    to: verify
    description: One focused repair or honest claim downgrade is applied and ready for re-verification.
---

The current action's evidence check was rejected (`claim.json` is missing or malformed, or `verify.sh` failed).

- Read `.math-research/current-action` and its evidence directory, especially `verification.log`.
- Make one focused repair to the evidence, program, formalization, or verifier. Never weaken a check, change the target claim silently, introduce axioms, or label unsupported output as evidence.
- If the claim cannot be repaired honestly, withdraw or downgrade it in `claim.json` and leave a verifier that accurately reflects the remaining machine-checkable claim.
- Set `context.action.repair` in `context_updates` and choose `done`.
