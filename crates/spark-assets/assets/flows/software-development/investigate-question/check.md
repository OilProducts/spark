---
type: agent_task
title: Check the Answer
model_profile: review
runtime:
  isolated: true
contracts:
  reads_context:
  - context.request.question
  - context.request.scope
  - context.investigation.draft
  writes_context:
  - context.investigation.report
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: No independent check is possible. Record the missing access or evidence.
  done:
    to: done
    description: The answer reflects what the sources establish, including any uncertainty.
---

Try to disprove each critical claim independently. Cite what you reproduced or inspected directly (strong evidence) or traced through the source (medium). Accept a claim only when that evidence suffices. Reports and a lack of observed failures are weak evidence. Keep any check you cannot substantiate open.

Read `context.request.question` and any `context.request.scope` alongside `context.investigation.draft`. Check the decisive sources yourself, including whether they apply to the version or environment in question. Look for a counterexample or a missed option that would change the answer. Stay read-only.

Write the checked answer in `context.investigation.report`. Correct or qualify unsupported conclusions, cite the evidence for the remaining facts, and make clear what is still unknown.
