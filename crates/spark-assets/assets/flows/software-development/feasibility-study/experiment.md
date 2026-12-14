---
type: agent_task
title: Test the Assumption
model_profile: authoring
contracts:
  reads_context:
  - context.request.proposal
  - context.request.conditions
  - internal.project_work_dir
  writes_context:
  - context.feasibility.draft
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: The proposed capability is unclear or there is no authority to investigate it. Explain why.
  done:
    to: check
    description: The observations and the limits of the test are ready for review.
---

Identify the deciding assumption in `context.request.proposal` and the observable pass or fail condition under `context.request.conditions` if supplied. Run the smallest safe probe that could disprove it. Keep the checkout, supplied files and live systems unchanged. If you need to write anything, use a fresh temporary directory under `internal.project_work_dir` for this run and remove only your own scratch files after recording the evidence. Do not install, publish or ship changes.

Record the setup, exact reproduction steps, expected and actual observations and relevant limits in `context.feasibility.draft`. Include enough detail to reproduce the probe after cleanup. When the required environment is unavailable or the test would be unsafe, explain the gap and how to resolve it. A missing prerequisite alone does not disprove the proposal.
