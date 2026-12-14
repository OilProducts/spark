---
type: agent_task
title: Check the Verdict
model_profile: review
runtime:
  isolated: true
contracts:
  reads_context:
  - context.request.proposal
  - context.request.conditions
  - internal.project_work_dir
  - context.feasibility.draft
  writes_context:
  - context.feasibility.report
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: There is no intelligible proposal or study to check. Record the blocker.
  done:
    to: done
    description: The verdict is bounded by the evidence, including any untested conditions.
---

Try to disprove each critical claim independently. Cite what you reproduced or inspected directly (strong evidence) or traced through the source (medium). Accept a claim only when that evidence suffices. Reports and a lack of observed failures are weak evidence. Keep any check you cannot substantiate open.

Check `context.feasibility.draft` against `context.request.proposal` and any `context.request.conditions`. Look for a weaker substitute for the actual requirement, a confounding setup error or an untested platform. Check the evidence directly. If reproducing a decisive observation is necessary and safe, use fresh scratch space under `internal.project_work_dir`, remove it afterwards and leave the checkout, supplied files and live systems untouched.

Write `context.feasibility.report` with a verdict of `feasible`, `infeasible` or `inconclusive` for the requested conditions. Give the decisive evidence, reproducible steps and scope limits. Use `inconclusive` when the probe cannot decide the question. An infeasible approach is a valid study result.
