---
type: agent_task
title: Check Each Claim
role: adversarial-reviewer
contracts:
  reads_context:
  - context.request.claims
  - context.request.target
  writes_context:
  - context.verification.draft
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: The list is absent or unreadable. Identify the missing source.
  done:
    to: reconcile
    description: Every original item has a verdict or an explicit reason it could not be tested.
---

Read the full list in `context.request.claims`, following any source reference. Identify the actual revision or environment for `context.request.target` (the current checkout if omitted). Check each item against that target directly. A previous report identifies what to test and cannot prove the result. Use read-only inspection or isolated checks that leave the checkout, supplied artifacts and live state untouched. Never substitute a different target silently.

Record the target and one entry per original ID or statement in `context.verification.draft`. State the proposition tested, especially whether the question is about a defect existing or its repair. Mark it `supported`, `contradicted` or `untested`, with the observation and citation or exact missing evidence. Keep incidental findings separate. Do not start repairs.
