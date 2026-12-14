---
type: agent_task
title: Check the Answer
role: adversarial-reviewer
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

Read `context.request.question` and any `context.request.scope` alongside `context.investigation.draft`. Check the decisive sources yourself, including whether they apply to the version or environment in question. Look for a counterexample or a missed option that would change the answer. Stay read-only.

Write the checked answer in `context.investigation.report`. Correct or qualify unsupported conclusions, cite the evidence for the remaining facts, and make clear what is still unknown.
